//! The `infx` command: one prompt (`infx run`), or ACP for a client
//! (`infx acp`), on the same embedded engine as the SDK.

mod options;
mod output;
mod run;
mod serve;
mod stop;

use infx::{Error, Harness, Provider, Result, acp};
use options::{HELP, Options, Parsed, provider_name};
use output::{Ended, Exit, report, stop_message, warn};
use std::{io::Write, net::SocketAddr, path::PathBuf};
use stop::{STOP_GRACE, Stop, Stops};

#[tokio::main]
async fn main() {
    let exit = execute().await;
    // Exit here: a blocked stdin read would otherwise keep the runtime, and
    // the process, alive after the work is done.
    let _ = std::io::stdout().flush();
    std::process::exit(exit.code());
}

/// Does what the command line asks and returns the exit status.
async fn execute() -> Exit {
    let options = match options::parse(std::env::args().skip(1)) {
        Ok(Parsed::Run(options)) => *options,
        // A closed stdout, as under `| head`, is not worth a panic or an
        // error here.
        Ok(Parsed::Help) => {
            let _ = write!(std::io::stdout().lock(), "{HELP}");
            return Exit::Done;
        }
        Ok(Parsed::Version) => {
            let (version, revision) = (env!("CARGO_PKG_VERSION"), infx_sys::revision());
            let _ = writeln!(std::io::stdout().lock(), "infx {version} (fx {revision})");
            return Exit::Done;
        }
        Err(error) => {
            warn(&error.to_string());
            return Exit::Usage;
        }
    };
    match options.connect {
        Some(address) => match bridge(address, options.token_file).await {
            Ok(()) => Exit::Done,
            Err(error) => {
                warn(&error.to_string());
                Exit::Failed
            }
        },
        None => command(options).await,
    }
}

/// Bridges stdio to the listener at `address`.
async fn bridge(address: SocketAddr, token_file: Option<PathBuf>) -> Result<()> {
    let token = match token_file {
        Some(path) => acp::read_token_file(path)?,
        None => std::env::var("INFX_ACP_TOKEN").map_err(|_| {
            Error::Invalid("--connect requires --token-file or INFX_ACP_TOKEN".into())
        })?,
    };
    acp::bridge_stdio(address, token.trim()).await
}

/// Runs `infx run` or `infx acp`: the prompt, the engine, the turn or the
/// serving, and the shutdown. A run that fails or is stopped before its
/// prompt got a reply is reported here.
async fn command(options: Options) -> Exit {
    let output = options.output.unwrap_or_default();
    let timeout = options.timeout;
    let fail = |ended: Ended| report(&ended, output, timeout);
    // Listen before starting, so a signal during the start shuts the
    // harness down, and its temporary state directory is removed.
    let mut stops = match Stops::new(timeout) {
        Ok(stops) => stops,
        Err(error) => return fail(Ended::Failed(error.into())),
    };
    let prompt = match &options.prompt {
        Some(argument) => match run::prompt_text(argument, &mut stops).await {
            Ok(prompt) => Some(prompt),
            Err(ended) => return fail(ended),
        },
        None => None,
    };
    let harness = match start(&options, &mut stops).await {
        Ok(Start::Ready(harness)) => harness,
        Ok(Start::Stopped(stop, cleanup)) => {
            if let Err(error) = &cleanup {
                warn(&error.to_string());
            }
            return match (prompt, cleanup) {
                // A stop during the start ends `acp` as it would once
                // serving, and `run` as a stopped run.
                (Some(_), _) => fail(Ended::Stopped(stop)),
                (None, Ok(())) => Exit::Done,
                (None, Err(_)) => Exit::Failed,
            };
        }
        Err(error) => return fail(Ended::Failed(error)),
    };
    let mut listener = None;
    let outcome = match prompt {
        Some(prompt) => run::turn(&harness, prompt, output, timeout, &mut stops).await,
        None => serve::serve(&harness, &options, &mut listener, &mut stops)
            .await
            .map(|()| Exit::Done)
            .map_err(Ended::Failed),
    };
    let exit = outcome.unwrap_or_else(fail);
    finish(&harness, listener, &mut stops, exit).await
}

/// How [`start`] ended without an error.
enum Start {
    Ready(Harness),
    /// A stop came first. The start then had [`STOP_GRACE`], or until a
    /// second stop, to finish and shut the engine down, so its temporary
    /// state is removed; the result says whether it did.
    Stopped(Stop, Result<()>),
}

/// Builds the harness, unless a stop comes while it starts.
async fn start(options: &Options, stops: &mut Stops) -> Result<Start> {
    let building = build(options);
    tokio::pin!(building);
    let stop = tokio::select! {
        biased;
        harness = &mut building => return harness.map(Start::Ready),
        stop = stops.next() => stop,
    };
    let shutdown = async {
        let harness = building.await?;
        harness.shutdown().await
    };
    let cleanup = tokio::select! {
        biased;
        result = shutdown => result,
        _ = stops.next() => Err(Error::Invalid("interrupted during start".into())),
        () = tokio::time::sleep(STOP_GRACE) => Err(Error::Invalid(format!(
            "the start did not end within {} s of the stop",
            STOP_GRACE.as_secs()
        ))),
    };
    Ok(Start::Stopped(stop, cleanup))
}

/// Stops the listener, if any, and then the harness, and returns the exit
/// status. A stop meanwhile cuts the shutdown short, as Ctrl-C would
/// without a handler; after a stop taken earlier, the shutdown also has no
/// more than [`STOP_GRACE`]. A failed or cut-short shutdown is reported on
/// stderr and makes a run that had ended well end with a failure, or with
/// the stop's status.
async fn finish(
    harness: &Harness,
    listener: Option<(acp::Listener, PathBuf)>,
    stops: &mut Stops,
    exit: Exit,
) -> Exit {
    let earlier = stops.taken();
    let grace = async {
        match earlier {
            Some(stop) => {
                tokio::time::sleep(STOP_GRACE).await;
                stop
            }
            None => std::future::pending().await,
        }
    };
    let (message, unclean) = tokio::select! {
        // The shutdown first: its first poll removes the token file, even
        // when a signal is already waiting.
        biased;
        result = shutdown(harness, listener) => match result {
            Ok(()) => return exit,
            Err(error) => (error.to_string(), Exit::Failed),
        },
        stop = stops.next() => (
            format!("{} during shutdown", stop_message(stop, None)),
            Exit::stopped(stop),
        ),
        stop = grace => (
            format!("the shutdown did not end within {} s of the stop", STOP_GRACE.as_secs()),
            Exit::stopped(stop),
        ),
    };
    warn(&message);
    exit.after_unclean_shutdown(unclean)
}

/// Stops the listener, if any, and then the harness.
async fn shutdown(harness: &Harness, listener: Option<(acp::Listener, PathBuf)>) -> Result<()> {
    let stopped = match listener {
        Some((listener, path)) => {
            // The token is useless once the listener is gone. Leave a file
            // that another listener has since written in its place.
            let removed = listener.remove_token_file(&path);
            listener.shutdown().await.and(removed)
        }
        None => Ok(()),
    };
    stopped.and(harness.shutdown().await)
}

/// The provider to switch to once the engine runs. fx starts on Codex or
/// Grok only with a model, so without one the engine starts on the default
/// provider and then switches, which takes the subscription's own default
/// model.
fn switch_after_start(provider: Option<Provider>, model: Option<&str>) -> Option<Provider> {
    match (provider, model) {
        (Some(provider @ (Provider::Codex | Provider::Grok)), None) => Some(provider),
        _ => None,
    }
}

/// Builds the harness the options describe.
async fn build(options: &Options) -> Result<Harness> {
    let workspace = match &options.workspace {
        Some(path) => path.clone(),
        None => std::env::current_dir()?,
    };
    let switch = switch_after_start(options.provider, options.model.as_deref());
    let provider = match switch {
        Some(_) => Provider::default(),
        None => options.provider.unwrap_or_default(),
    };
    let mut builder = Harness::builder(workspace)
        .provider(provider)
        .native_tools(options.native_tools);
    if let Some(path) = &options.state {
        builder = builder.state_dir(path);
    }
    if let Some(enabled) = options.code_mode {
        builder = builder.code_mode(enabled);
    }
    if let Some(mode) = options.permission_mode {
        builder = builder.permission_mode(mode);
    }
    if let Some(model) = &options.model {
        builder = builder.model(model);
    }
    if let Some(url) = &options.url {
        builder = builder.base_url(url);
    }
    if let Some(name) = &options.api_key_env {
        let key = std::env::var(name).map_err(|_| {
            Error::Invalid(format!("environment variable {name} is unset or not UTF-8"))
        })?;
        // The variable stays in this process's environment, which the
        // agent's commands inherit: blank it for them. fx has the key.
        builder = builder.api_key(key).env(name, "");
    }
    for (name, value) in &options.env {
        builder = builder.env(name, value);
    }
    let harness = builder.build().await?;
    match switch {
        Some(provider) => activate(harness, provider).await,
        None => Ok(harness),
    }
}

/// Switches a started engine to a subscription provider. One it cannot
/// switch to is shut down, and the error says what the provider needs.
async fn activate(harness: Harness, provider: Provider) -> Result<Harness> {
    let Err(error) = harness.switch_provider(provider).await else {
        return Ok(harness);
    };
    // An fx that stopped answering may not close, so the wait is bounded.
    let _ = tokio::time::timeout(STOP_GRACE, harness.shutdown()).await;
    let reason = match error {
        Error::Rpc(error) => error.message,
        error => error.to_string(),
    };
    let (reason, name) = (reason.trim_end_matches('.'), provider_name(provider));
    Err(Error::Invalid(format!(
        "{reason}; --provider {name} without --model needs a saved sign-in in --state-dir"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_subscription_without_a_model_switches_after_the_start() {
        for provider in [Provider::Codex, Provider::Grok] {
            assert_eq!(switch_after_start(Some(provider), None), Some(provider));
            assert_eq!(switch_after_start(Some(provider), Some("m")), None);
        }
        assert_eq!(switch_after_start(Some(Provider::Gateway), None), None);
        assert_eq!(switch_after_start(None, None), None);
        assert_eq!(switch_after_start(None, Some("m")), None);
    }
}

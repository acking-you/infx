use infx::{Error, Harness, Provider, Result, acp};
use std::{net::SocketAddr, path::PathBuf};

const HELP: &str = "INFX: an embeddable agent harness\n\nUsage:\n  infx acp [OPTIONS]\n  infx run <PROMPT> [OPTIONS]\n  infx acp --connect <ADDRESS> [--token-file <PATH>]\n\nOptions:\n  --workspace <PATH>      Working directory (default: current directory)\n  --state-dir <PATH>      Persistent profile directory (default: temporary)\n  --model <MODEL>         Provider model ID\n  --provider <PROVIDER>   gateway, codex, or grok\n  --base-url <URL>        Responses-compatible provider base URL\n  --api-key-env <NAME>    Read API key from the named environment variable\n  --no-native-tools      Disable built-in tools\n  --no-code-mode         Commands get no fxtool to call the agent's tools\n  --stdio                Serve ACP on stdin/stdout (default without --listen)\n  --listen <ADDRESS>     Also serve ACP over loopback TCP\n  --connect <ADDRESS>    Bridge stdio to an existing listener\n  --token-file <PATH>    Listener token: written by --listen (default:\n                         <state-dir>/acp-<PORT>.token), read by --connect\n                         (default: the INFX_ACP_TOKEN variable)\n  --help                 Print this help\n  --version              Print version and native revision\n";

#[tokio::main]
async fn main() {
    let code = match run().await {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("infx: {error}");
            1
        }
    };
    // Exit here: a blocked stdin read would otherwise keep the runtime, and
    // the process, alive after the work is done.
    use std::io::Write;
    let _ = std::io::stdout().flush();
    std::process::exit(code);
}

async fn run() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let command = args.next().unwrap_or_else(|| "--help".into());
    if command == "--help" || command == "-h" {
        print!("{HELP}");
        return Ok(());
    }
    if command == "--version" {
        println!(
            "infx {} (fx {})",
            env!("CARGO_PKG_VERSION"),
            infx_sys::revision()
        );
        return Ok(());
    }
    if command != "acp" && command != "run" {
        return Err(Error::Invalid(format!(
            "unknown command {command}; use --help"
        )));
    }
    let prompt = if command == "run" {
        Some(
            args.next()
                .ok_or_else(|| Error::Invalid("run requires a prompt".into()))?,
        )
    } else {
        None
    };
    let mut workspace = std::env::current_dir()?;
    let mut state = None;
    let mut model = None;
    let mut provider = Provider::Gateway;
    let mut url = None;
    let mut api_key = None;
    let mut native_tools = true;
    let mut code_mode = None;
    let mut stdio = false;
    let mut listen: Option<SocketAddr> = None;
    let mut connect: Option<SocketAddr> = None;
    let mut token_file: Option<PathBuf> = None;
    while let Some(flag) = args.next() {
        if flag == "--help" {
            print!("{HELP}");
            return Ok(());
        }
        if flag == "--stdio" {
            stdio = true;
            continue;
        }
        if flag == "--no-native-tools" {
            native_tools = false;
            continue;
        }
        if flag == "--no-code-mode" {
            code_mode = Some(false);
            continue;
        }
        let value = args
            .next()
            .ok_or_else(|| Error::Invalid(format!("{flag} requires a value")))?;
        match flag.as_str() {
            "--workspace" => workspace = PathBuf::from(value),
            "--state-dir" => state = Some(PathBuf::from(value)),
            "--model" => model = Some(value),
            "--provider" => {
                provider = match value.as_str() {
                    "gateway" => Provider::Gateway,
                    "codex" => Provider::Codex,
                    "grok" => Provider::Grok,
                    _ => {
                        return Err(Error::Invalid(
                            "provider must be gateway, codex, or grok".into(),
                        ));
                    }
                }
            }
            "--base-url" => url = Some(value),
            "--api-key-env" => {
                api_key = Some(std::env::var(&value).map_err(|_| {
                    Error::Invalid(format!(
                        "environment variable {value} is unset or not UTF-8"
                    ))
                })?)
            }
            "--listen" => {
                listen = Some(
                    value
                        .parse()
                        .map_err(|_| Error::Invalid("invalid listener address".into()))?,
                )
            }
            "--token-file" => token_file = Some(PathBuf::from(value)),
            "--connect" => {
                connect = Some(
                    value
                        .parse()
                        .map_err(|_| Error::Invalid("invalid connection address".into()))?,
                )
            }
            _ => return Err(Error::Invalid(format!("unknown option {flag}"))),
        }
    }
    if let Some(address) = connect {
        if command != "acp" || listen.is_some() {
            return Err(Error::Invalid(
                "--connect requires acp without --listen".into(),
            ));
        }
        let token = match token_file {
            Some(path) => acp::read_token_file(path)?,
            None => std::env::var("INFX_ACP_TOKEN").map_err(|_| {
                Error::Invalid("--connect requires --token-file or INFX_ACP_TOKEN".into())
            })?,
        };
        return acp::bridge_stdio(address, token.trim()).await;
    }
    if token_file.is_some() && listen.is_none() {
        return Err(Error::Invalid(
            "--token-file requires --listen or --connect".into(),
        ));
    }
    if command == "run" && (stdio || listen.is_some()) {
        return Err(Error::Invalid("transport options require acp".into()));
    }
    let mut builder = Harness::builder(workspace)
        .provider(provider)
        .native_tools(native_tools);
    if let Some(path) = state {
        builder = builder.state_dir(path);
    }
    if let Some(enabled) = code_mode {
        builder = builder.code_mode(enabled);
    }
    if let Some(model) = model {
        builder = builder.model(model);
    }
    if let Some(url) = url {
        builder = builder.base_url(url);
    }
    if let Some(key) = api_key {
        builder = builder.api_key(key);
    }
    let harness = builder.build().await?;
    let result = if let Some(prompt) = prompt {
        prompt_once(&harness, prompt).await
    } else {
        serve(&harness, stdio, listen, token_file).await
    };
    let shutdown = harness.shutdown().await;
    result.and(shutdown)
}

/// Serves ACP on stdio, a loopback listener, or both, until interrupted.
async fn serve(
    harness: &Harness,
    stdio: bool,
    listen: Option<SocketAddr>,
    token_file: Option<PathBuf>,
) -> Result<()> {
    let listener = match listen {
        Some(address) => Some(start_listener(harness, address, token_file).await?),
        None => None,
    };
    let result = if stdio || listener.is_none() {
        tokio::select! {
            result = harness.serve_stdio() => match (result, &listener) {
                // Listener clients keep working after stdio detaches.
                (Err(error), Some(_)) => {
                    eprintln!("stdio attachment closed: {error}");
                    interrupt().await.map_err(Error::from)
                }
                (Ok(()), Some(_)) => interrupt().await.map_err(Error::from),
                (result, None) => result,
            },
            result = interrupt() => result.map_err(Error::from),
        }
    } else {
        interrupt().await.map_err(Error::from)
    };
    if let Some((listener, path)) = listener {
        // The token is useless once the listener is gone. Leave a file that
        // another listener has since written in its place.
        let removed = listener.remove_token_file(&path);
        result.and(listener.shutdown().await).and(removed)
    } else {
        result
    }
}

/// Binds the listener and hands its token over through a private file,
/// by default one per port in the state directory.
async fn start_listener(
    harness: &Harness,
    address: SocketAddr,
    token_file: Option<PathBuf>,
) -> Result<(acp::Listener, PathBuf)> {
    let listener = harness.listen(address).await?;
    let port = listener.local_addr().port();
    let path = token_file.unwrap_or_else(|| harness.state_dir().join(format!("acp-{port}.token")));
    if let Err(error) = listener.write_token_file(&path) {
        let _ = listener.shutdown().await;
        return Err(error);
    }
    eprintln!("ACP listening on {}", listener.local_addr());
    eprintln!("ACP token file: {}", path.display());
    Ok((listener, path))
}

async fn prompt_once(harness: &Harness, prompt: String) -> Result<()> {
    let session = harness.session().await?;
    let mut events = harness.subscribe();
    let turn = session.prompt(prompt);
    tokio::pin!(turn);
    loop {
        tokio::select! {
            result = &mut turn => {
                result?;
                while let Some(event) = events.try_recv()? { print_event(&event)?; }
                break;
            },
            result = interrupt() => { result?; session.cancel()?; return Err(Error::Invalid("interrupted".into())); },
            event = events.recv() => {
                let event = event?;
                print_event(&event)?;
            }
        }
    }
    println!();
    Ok(())
}

fn print_event(event: &infx::Event) -> Result<()> {
    if event.params["update"]["sessionUpdate"] == "agent_message_chunk" {
        if let Some(text) = event.params["update"]["content"]["text"].as_str() {
            use std::io::Write;
            print!("{text}");
            std::io::stdout().flush()?;
        }
    }
    Ok(())
}

async fn interrupt() -> std::io::Result<()> {
    #[cfg(windows)]
    {
        let mut ctrl_break = tokio::signal::windows::ctrl_break()?;
        tokio::select! {
            result = tokio::signal::ctrl_c() => result,
            _ = ctrl_break.recv() => Ok(()),
        }
    }
    #[cfg(not(windows))]
    tokio::signal::ctrl_c().await
}

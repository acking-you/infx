use infx::{Error, Harness, Provider, Result, acp};
use std::{net::SocketAddr, path::PathBuf};

const HELP: &str = "INFX: an embeddable agent harness\n\nUsage:\n  infx acp [OPTIONS]\n  infx run <PROMPT> [OPTIONS]\n  infx acp --connect <ADDRESS> [--token-file <PATH>]\n\nOptions:\n  --workspace <PATH>      Working directory (default: current directory)\n  --state-dir <PATH>      Persistent profile directory (default: temporary)\n  --model <MODEL>         Provider model ID\n  --provider <PROVIDER>   gateway, codex, or grok\n  --base-url <URL>        Responses-compatible provider base URL\n  --api-key-env <NAME>    Read API key from the named environment variable\n  --no-native-tools       Disable built-in tools\n  --no-code-mode          Commands get no fxtool to call the agent's tools\n  --stdio                 Serve ACP on stdin/stdout (default without --listen)\n  --listen <ADDRESS>      Also serve ACP over loopback TCP\n  --connect <ADDRESS>     Bridge stdio to an existing listener\n  --token-file <PATH>     Listener token: written by --listen (default:\n                          <state-dir>/acp-<PORT>.token), read by --connect\n                          (default: the INFX_ACP_TOKEN variable)\n  --help                  Print this help\n  --version               Print version and native revision\n";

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
    let options = match parse(std::env::args().skip(1))? {
        // A closed stdout, as under `| head`, is not worth a panic or an
        // error here.
        Parsed::Help => {
            use std::io::Write;
            let _ = write!(std::io::stdout().lock(), "{HELP}");
            return Ok(());
        }
        Parsed::Version => {
            use std::io::Write;
            let _ = writeln!(
                std::io::stdout().lock(),
                "infx {} (fx {})",
                env!("CARGO_PKG_VERSION"),
                infx_sys::revision()
            );
            return Ok(());
        }
        Parsed::Run(options) => *options,
    };
    if let Some(address) = options.connect {
        let token = match options.token_file {
            Some(path) => acp::read_token_file(path)?,
            None => std::env::var("INFX_ACP_TOKEN").map_err(|_| {
                Error::Invalid("--connect requires --token-file or INFX_ACP_TOKEN".into())
            })?,
        };
        return acp::bridge_stdio(address, token.trim()).await;
    }
    // Listen before starting, so a signal during the start shuts the
    // harness down, and its temporary state directory is removed.
    let mut interrupts = Interrupts::new()?;
    let Some(harness) = start(&options, &mut interrupts).await? else {
        // A signal during the start ends `acp` as it would once serving,
        // and `run` as an interrupted turn.
        return match options.prompt {
            Some(_) => Err(Error::Invalid("interrupted".into())),
            None => Ok(()),
        };
    };
    let mut listener = None;
    let result = match options.prompt {
        Some(prompt) => prompt_once(&harness, prompt, &mut interrupts).await,
        None => serve(&harness, &options, &mut listener, &mut interrupts).await,
    };
    // Shutting down can take a while; a signal meanwhile ends the CLI at
    // once, as Ctrl-C would without a handler.
    tokio::select! {
        // `finish` first: its first poll removes the token file, even when
        // a signal is already waiting.
        biased;
        result = finish(&harness, result, listener) => result,
        () = interrupts.next() => Err(Error::Invalid("interrupted during shutdown".into())),
    }
}

/// Builds the harness, or returns `None` when a signal came while it
/// started. The start then finishes and the harness is shut down, so its
/// temporary state is removed; a second signal ends the CLI at once, with
/// an error.
async fn start(options: &Options, interrupts: &mut Interrupts) -> Result<Option<Harness>> {
    let building = build(options);
    tokio::pin!(building);
    tokio::select! {
        biased;
        harness = &mut building => return harness.map(Some),
        () = interrupts.next() => {},
    }
    let shutdown = async {
        let harness = building.await?;
        harness.shutdown().await
    };
    tokio::select! {
        biased;
        result = shutdown => result?,
        () = interrupts.next() => return Err(Error::Invalid("interrupted during start".into())),
    }
    Ok(None)
}

/// Stops the listener, if any, and then the harness.
async fn finish(
    harness: &Harness,
    result: Result<()>,
    listener: Option<(acp::Listener, PathBuf)>,
) -> Result<()> {
    let result = match listener {
        Some((listener, path)) => {
            // The token is useless once the listener is gone. Leave a file
            // that another listener has since written in its place.
            let removed = listener.remove_token_file(&path);
            result.and(listener.shutdown().await).and(removed)
        }
        None => result,
    };
    result.and(harness.shutdown().await)
}

/// What the command line asks for.
#[derive(Debug)]
enum Parsed {
    Help,
    Version,
    Run(Box<Options>),
}

/// The options of `infx acp` and `infx run`.
#[derive(Debug)]
struct Options {
    /// The prompt of `infx run`; `None` for `infx acp`.
    prompt: Option<String>,
    workspace: Option<PathBuf>,
    state: Option<PathBuf>,
    model: Option<String>,
    provider: Option<Provider>,
    url: Option<String>,
    /// The variable that holds the API key.
    api_key_env: Option<String>,
    native_tools: bool,
    code_mode: Option<bool>,
    stdio: bool,
    listen: Option<SocketAddr>,
    connect: Option<SocketAddr>,
    token_file: Option<PathBuf>,
}

/// Reads the command line, without the program name. Reads no files and no
/// environment.
fn parse(mut args: impl Iterator<Item = String>) -> Result<Parsed> {
    let command = args.next().unwrap_or_else(|| "--help".into());
    let prompt = match command.as_str() {
        flag if is_help(flag) => return Ok(Parsed::Help),
        "--version" => return Ok(Parsed::Version),
        "acp" => None,
        "run" => match args.next() {
            None => return Err(Error::Invalid("run requires a prompt".into())),
            Some(flag) if is_help(&flag) => return Ok(Parsed::Help),
            Some(flag) if flag == "--version" => return Ok(Parsed::Version),
            Some(flag)
                if flag.starts_with("--")
                    || TAKES_VALUE.contains(&flag.as_str())
                    || SWITCHES.contains(&flag.as_str()) =>
            {
                return Err(Error::Invalid(
                    "run takes its prompt first: infx run <PROMPT> [OPTIONS]".into(),
                ));
            }
            Some(prompt) => Some(prompt),
        },
        _ => {
            return Err(Error::Invalid(format!(
                "unknown command {command}; use --help"
            )));
        }
    };
    let mut options = Options {
        prompt,
        workspace: None,
        state: None,
        model: None,
        provider: None,
        url: None,
        api_key_env: None,
        native_tools: true,
        code_mode: None,
        stdio: false,
        listen: None,
        connect: None,
        token_file: None,
    };
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--help" | "-h" => return Ok(Parsed::Help),
            "--version" => return Ok(Parsed::Version),
            "--stdio" => options.stdio = true,
            "--no-native-tools" => options.native_tools = false,
            "--no-code-mode" => options.code_mode = Some(false),
            _ if !TAKES_VALUE.contains(&flag.as_str()) => return Err(unexpected(&flag, &options)),
            _ => {
                let value = args
                    .next()
                    .ok_or_else(|| Error::Invalid(format!("{flag} requires a value")))?;
                set_option(&mut options, &flag, value)?;
            }
        }
    }
    check(&options)?;
    Ok(Parsed::Run(Box::new(options)))
}

/// The options that take no value.
const SWITCHES: &[&str] = &["--stdio", "--no-native-tools", "--no-code-mode"];

/// The options that take a value, as [`set_option`] reads them.
const TAKES_VALUE: &[&str] = &[
    "--workspace",
    "--state-dir",
    "--model",
    "--provider",
    "--base-url",
    "--api-key-env",
    "--listen",
    "--token-file",
    "--connect",
];

/// The error for an argument that names no option.
fn unexpected(argument: &str, options: &Options) -> Error {
    if argument.starts_with('-') {
        Error::Invalid(format!("unknown option {argument}"))
    } else if options.prompt.is_some() {
        Error::Invalid(format!(
            "unexpected argument {argument}: quote a prompt of several words"
        ))
    } else {
        Error::Invalid(format!("unexpected argument {argument}"))
    }
}

fn is_help(flag: &str) -> bool {
    matches!(flag, "--help" | "-h")
}

/// Sets the option `flag` takes a value for.
fn set_option(options: &mut Options, flag: &str, value: String) -> Result<()> {
    match flag {
        "--workspace" => options.workspace = Some(PathBuf::from(value)),
        "--state-dir" => options.state = Some(PathBuf::from(value)),
        "--model" => options.model = Some(value),
        "--provider" => options.provider = Some(parse_provider(&value)?),
        "--base-url" => options.url = Some(value),
        "--api-key-env" => options.api_key_env = Some(value),
        "--listen" => {
            options.listen = Some(
                value
                    .parse()
                    .map_err(|_| Error::Invalid("invalid listener address".into()))?,
            )
        }
        "--token-file" => options.token_file = Some(PathBuf::from(value)),
        "--connect" => {
            options.connect = Some(
                value
                    .parse()
                    .map_err(|_| Error::Invalid("invalid connection address".into()))?,
            )
        }
        _ => return Err(Error::Invalid(format!("unknown option {flag}"))),
    }
    Ok(())
}

fn parse_provider(value: &str) -> Result<Provider> {
    match value {
        "gateway" => Ok(Provider::Gateway),
        "codex" => Ok(Provider::Codex),
        "grok" => Ok(Provider::Grok),
        _ => Err(Error::Invalid(
            "provider must be gateway, codex, or grok".into(),
        )),
    }
}

/// Refuses options that do not go together.
fn check(options: &Options) -> Result<()> {
    if options.connect.is_some() && !bridges_only(options) {
        return Err(Error::Invalid(
            "--connect takes only --token-file: the listener's harness has its own options".into(),
        ));
    }
    if options.prompt.is_some()
        && (options.stdio || options.listen.is_some() || options.token_file.is_some())
    {
        return Err(Error::Invalid("transport options require acp".into()));
    }
    if options.connect.is_none() && options.token_file.is_some() && options.listen.is_none() {
        return Err(Error::Invalid(
            "--token-file requires --listen or --connect".into(),
        ));
    }
    Ok(())
}

/// Whether the options set nothing but what `--connect` uses.
fn bridges_only(options: &Options) -> bool {
    let Options {
        prompt,
        workspace,
        state,
        model,
        provider,
        url,
        api_key_env,
        native_tools,
        code_mode,
        stdio,
        listen,
        connect: _,
        token_file: _,
    } = options;
    prompt.is_none()
        && workspace.is_none()
        && state.is_none()
        && model.is_none()
        && provider.is_none()
        && url.is_none()
        && api_key_env.is_none()
        && *native_tools
        && code_mode.is_none()
        && !*stdio
        && listen.is_none()
}

/// Builds the harness the options describe.
async fn build(options: &Options) -> Result<Harness> {
    let workspace = match &options.workspace {
        Some(path) => path.clone(),
        None => std::env::current_dir()?,
    };
    let mut builder = Harness::builder(workspace)
        .provider(options.provider.unwrap_or_default())
        .native_tools(options.native_tools);
    if let Some(path) = &options.state {
        builder = builder.state_dir(path);
    }
    if let Some(enabled) = options.code_mode {
        builder = builder.code_mode(enabled);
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
        builder = builder.api_key(key);
    }
    builder.build().await
}

/// Serves ACP on stdio, a loopback listener, or both, until interrupted or
/// until the native engine stops. A started listener is left in `listener`
/// for [`finish`] to stop.
async fn serve(
    harness: &Harness,
    options: &Options,
    listener: &mut Option<(acp::Listener, PathBuf)>,
    interrupts: &mut Interrupts,
) -> Result<()> {
    if let Some(address) = options.listen {
        let token_file = options.token_file.clone();
        *listener = Some(start_listener(harness, address, token_file).await?);
    }
    // An engine that stops by itself ends the CLI; its exit status is
    // reported by the shutdown that follows.
    let stopped = async {
        tokio::select! {
            () = interrupts.next() => {},
            () = harness.wait_closed() => {},
        }
    };
    tokio::pin!(stopped);
    if !options.stdio && listener.is_some() {
        stopped.await;
        return Ok(());
    }
    tokio::select! {
        result = harness.serve_stdio() => match (result, listener.is_some()) {
            // Listener clients keep working after stdio detaches.
            (Err(error), true) => {
                eprintln!("stdio attachment closed: {error}");
                stopped.await;
                Ok(())
            }
            (Ok(()), true) => {
                stopped.await;
                Ok(())
            }
            (result, false) => result,
        },
        () = &mut stopped => Ok(()),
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

async fn prompt_once(harness: &Harness, prompt: String, interrupts: &mut Interrupts) -> Result<()> {
    let interrupted = interrupts.next();
    tokio::pin!(interrupted);
    let session = tokio::select! {
        session = harness.session() => session?,
        () = &mut interrupted => return Err(Error::Invalid("interrupted".into())),
    };
    let mut events = harness.subscribe();
    let turn = session.prompt(prompt);
    tokio::pin!(turn);
    loop {
        tokio::select! {
            result = &mut turn => {
                result?;
                // The turn is over; a harness that closes now ends the text.
                loop {
                    match events.try_recv() {
                        Ok(Some(event)) => print_event(&event)?,
                        Ok(None) | Err(Error::Closed) => break,
                        Err(error) => return Err(error),
                    }
                }
                break;
            },
            () = &mut interrupted => {
                // A cancel that cannot be queued still ends the CLI.
                let _ = session.cancel();
                return Err(Error::Invalid("interrupted".into()));
            },
            event = events.recv() => {
                let event = event?;
                print_event(&event)?;
            }
        }
    }
    use std::io::Write;
    writeln!(std::io::stdout().lock())?;
    Ok(())
}

/// Writes an answer's text. A closed stdout, as under `| head`, is an error
/// that ends the run and its cleanup, not a panic.
fn print_event(event: &infx::Event) -> Result<()> {
    if event.params["update"]["sessionUpdate"] == "agent_message_chunk" {
        if let Some(text) = event.params["update"]["content"]["text"].as_str() {
            use std::io::Write;
            let mut stdout = std::io::stdout().lock();
            stdout.write_all(text.as_bytes())?;
            stdout.flush()?;
        }
    }
    Ok(())
}

/// Ctrl-C and, on Unix, SIGTERM (on Windows, Ctrl-Break, a closed console
/// window, and system shutdown), listened for once for the whole run, so no
/// signal falls between two listeners. A service manager's stop or a closed
/// console window ends the CLI as Ctrl-C does, so the listener's token file
/// is removed then too. Logoff is not listened for: Windows sends it only
/// to services, for any user's logoff. Windows ends the process a
/// few seconds after a close event, so a slow shutdown can still be cut
/// short there. SIGHUP keeps its own handling, so `nohup` still keeps the
/// CLI running.
struct Interrupts {
    #[cfg(windows)]
    ctrl_c: tokio::signal::windows::CtrlC,
    #[cfg(windows)]
    ctrl_break: tokio::signal::windows::CtrlBreak,
    #[cfg(windows)]
    ctrl_close: tokio::signal::windows::CtrlClose,
    #[cfg(windows)]
    ctrl_shutdown: tokio::signal::windows::CtrlShutdown,
    #[cfg(not(windows))]
    interrupt: tokio::signal::unix::Signal,
    #[cfg(not(windows))]
    terminate: tokio::signal::unix::Signal,
}

impl Interrupts {
    #[cfg(windows)]
    fn new() -> std::io::Result<Self> {
        use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close, ctrl_shutdown};
        Ok(Self {
            ctrl_c: ctrl_c()?,
            ctrl_break: ctrl_break()?,
            ctrl_close: ctrl_close()?,
            ctrl_shutdown: ctrl_shutdown()?,
        })
    }

    #[cfg(not(windows))]
    fn new() -> std::io::Result<Self> {
        use tokio::signal::unix::{SignalKind, signal};
        Ok(Self {
            interrupt: signal(SignalKind::interrupt())?,
            terminate: signal(SignalKind::terminate())?,
        })
    }

    /// Waits for the next signal.
    async fn next(&mut self) {
        #[cfg(windows)]
        tokio::select! {
            _ = self.ctrl_c.recv() => {},
            _ = self.ctrl_break.recv() => {},
            _ = self.ctrl_close.recv() => {},
            _ = self.ctrl_shutdown.recv() => {},
        }
        #[cfg(not(windows))]
        tokio::select! {
            _ = self.interrupt.recv() => {},
            _ = self.terminate.recv() => {},
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_line(line: &str) -> Result<Parsed> {
        parse(line.split_whitespace().map(str::to_owned))
    }

    fn options(line: &str) -> Options {
        match parse_line(line).unwrap() {
            Parsed::Run(options) => *options,
            other => panic!("{line}: {other:?}"),
        }
    }

    #[test]
    fn help_and_version_need_no_options() {
        assert!(matches!(parse_line("").unwrap(), Parsed::Help));
        assert!(matches!(parse_line("-h").unwrap(), Parsed::Help));
        assert!(matches!(
            parse_line("acp --model x --help").unwrap(),
            Parsed::Help
        ));
        assert!(matches!(parse_line("--version").unwrap(), Parsed::Version));
        assert!(matches!(parse_line("run --help").unwrap(), Parsed::Help));
        assert!(matches!(parse_line("run -h").unwrap(), Parsed::Help));
        // An unknown flag is not taken as the prompt.
        assert!(parse_line("run --verbose").is_err());
        assert!(matches!(parse_line("run hi -h").unwrap(), Parsed::Help));
        assert!(matches!(parse_line("acp -h").unwrap(), Parsed::Help));
        assert!(matches!(
            parse_line("run --version").unwrap(),
            Parsed::Version
        ));
        assert!(matches!(
            parse_line("acp --stdio --version").unwrap(),
            Parsed::Version
        ));
    }

    #[test]
    fn options_take_their_values() {
        let acp = options(
            "acp --stdio --listen 127.0.0.1:0 --provider codex --no-code-mode --api-key-env KEY",
        );
        assert!(acp.prompt.is_none() && acp.stdio && acp.code_mode == Some(false));
        assert_eq!(acp.listen.unwrap().port(), 0);
        assert_eq!(acp.provider, Some(Provider::Codex));
        assert_eq!(acp.api_key_env.as_deref(), Some("KEY"));
        let run = options("run hello --no-native-tools --state-dir s");
        assert_eq!(run.prompt.as_deref(), Some("hello"));
        assert!(!run.native_tools);
        assert_eq!(run.state, Some(PathBuf::from("s")));
        assert!(
            options("acp --connect 127.0.0.1:9 --token-file t")
                .connect
                .is_some()
        );
    }

    #[test]
    fn options_that_do_not_go_together_are_refused() {
        for line in [
            "serve",
            "run",
            "acp --model",
            "acp --provider other",
            "acp --listen nowhere",
            "acp --frobnicate x",
            "acp --connect 127.0.0.1:9 --listen 127.0.0.1:0",
            "acp --connect 127.0.0.1:9 --model m",
            "acp --connect 127.0.0.1:9 --no-code-mode",
            "acp --connect 127.0.0.1:9 --stdio",
            "acp --connect 127.0.0.1:9 --provider gateway",
            "run hi --connect 127.0.0.1:9",
            "acp --token-file t",
            "run hi --stdio",
            "run hi --listen 127.0.0.1:0",
        ] {
            assert!(parse_line(line).is_err(), "{line}");
        }
    }

    #[test]
    fn errors_name_the_problem() {
        let message = |line: &str| parse_line(line).unwrap_err().to_string();
        assert!(message("acp --bogus").contains("unknown option --bogus"));
        assert!(message("acp --bogus x").contains("unknown option --bogus"));
        assert!(message("run Explain this").contains("quote a prompt"));
        assert!(message("acp stray").contains("unexpected argument stray"));
        assert!(message("acp --model").contains("--model requires a value"));
        assert!(message("run hi --token-file t").contains("require acp"));
        assert!(message("run --model m hi").contains("prompt first"));
        assert!(message("run --no-code-mode hi").contains("prompt first"));
    }
}

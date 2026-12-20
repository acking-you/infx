//! The command line: what it asks for, and which options go together.

use infx::{Error, PermissionMode, Provider, Result};
use std::{net::SocketAddr, path::PathBuf, time::Duration};

pub const HELP: &str = "\
INFX: an embeddable agent harness

Usage:
  infx acp [OPTIONS]
  infx run <PROMPT> [OPTIONS]
  infx acp --connect <ADDRESS> [--token-file <PATH>]

A <PROMPT> of - reads the prompt from standard input.

Options:
  --workspace <PATH>        Working directory (default: current directory)
  --state-dir <PATH>        Persistent profile directory (default: temporary)
  --model <MODEL>           Provider model ID
  --provider <PROVIDER>     gateway, codex, or grok
  --base-url <URL>          Responses-compatible provider base URL
  --api-key-env <NAME>      Read API key from the named environment variable
  --permission-mode <MODE>  ask, auto, or full-access (default: the mode saved
                            in the state directory); run declines every
                            approval that ask requests
  --env <NAME=VALUE>        Set a variable for the engine only; repeatable.
                            Not for secrets: other local users can read it
  --no-native-tools         Disable built-in tools
  --no-code-mode            Commands get no fxtool to call the agent's tools
  --output <FORMAT>         run only: text (default) or json (JSON Lines)
  --timeout <SECONDS>       run only: cancel the turn after this long
  --stdio                   Serve ACP on stdin/stdout (default without --listen)
  --listen <ADDRESS>        Also serve ACP over loopback TCP
  --connect <ADDRESS>       Bridge stdio to an existing listener
  --token-file <PATH>       Listener token: written by --listen (default:
                            <state-dir>/acp-<PORT>.token), read by --connect
                            (default: the INFX_ACP_TOKEN variable)
  --help                    Print this help
  --version                 Print version and native revision

Exit status:
  0    The turn ended normally, or acp ended normally
  1    A failure, or a turn that did not end normally
  2    The command line is wrong
  3    The turn reached a token or request limit
  124  --timeout passed before the turn ended normally
  130  A signal came before the turn ended normally
";

/// The longest `--timeout`, 365 days, in seconds.
pub const MAX_TIMEOUT_SECONDS: u64 = 365 * 24 * 60 * 60;

/// What the command line asks for.
#[derive(Debug)]
pub enum Parsed {
    Help,
    Version,
    Run(Box<Options>),
}

/// How `infx run` writes a turn.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Output {
    /// The answer's text.
    #[default]
    Text,
    /// JSON Lines: every event, then one closing line.
    Json,
}

/// The options of `infx acp` and `infx run`.
#[derive(Debug)]
pub struct Options {
    /// The prompt of `infx run`, where `-` stands for standard input;
    /// `None` for `infx acp`.
    pub prompt: Option<String>,
    pub workspace: Option<PathBuf>,
    pub state: Option<PathBuf>,
    pub model: Option<String>,
    pub provider: Option<Provider>,
    pub url: Option<String>,
    /// The variable that holds the API key.
    pub api_key_env: Option<String>,
    pub permission_mode: Option<PermissionMode>,
    /// The engine's variables, in the order given; a later one wins.
    pub env: Vec<(String, String)>,
    pub native_tools: bool,
    pub code_mode: Option<bool>,
    pub output: Option<Output>,
    pub timeout: Option<Duration>,
    pub stdio: bool,
    pub listen: Option<SocketAddr>,
    pub connect: Option<SocketAddr>,
    pub token_file: Option<PathBuf>,
}

impl Options {
    /// The options of a command line that sets none.
    pub fn new(prompt: Option<String>) -> Self {
        Self {
            prompt,
            workspace: None,
            state: None,
            model: None,
            provider: None,
            url: None,
            api_key_env: None,
            permission_mode: None,
            env: Vec::new(),
            native_tools: true,
            code_mode: None,
            output: None,
            timeout: None,
            stdio: false,
            listen: None,
            connect: None,
            token_file: None,
        }
    }
}

/// Reads the command line, without the program name. Reads no files and no
/// environment.
pub fn parse(mut args: impl Iterator<Item = String>) -> Result<Parsed> {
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
    let mut options = Options::new(prompt);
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
    "--permission-mode",
    "--env",
    "--output",
    "--timeout",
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
        "--permission-mode" => options.permission_mode = Some(parse_permission_mode(&value)?),
        "--env" => options.env.push(parse_env(&value)?),
        "--output" => options.output = Some(parse_output(&value)?),
        "--timeout" => options.timeout = Some(parse_timeout(&value)?),
        "--listen" => options.listen = Some(parse_address(&value, "listener")?),
        "--token-file" => options.token_file = Some(PathBuf::from(value)),
        "--connect" => options.connect = Some(parse_address(&value, "connection")?),
        _ => return Err(Error::Invalid(format!("unknown option {flag}"))),
    }
    Ok(())
}

fn parse_address(value: &str, what: &str) -> Result<SocketAddr> {
    value
        .parse()
        .map_err(|_| Error::Invalid(format!("invalid {what} address")))
}

/// The providers by the names `--provider` takes.
const PROVIDERS: &[(&str, Provider)] = &[
    ("gateway", Provider::Gateway),
    ("codex", Provider::Codex),
    ("grok", Provider::Grok),
];

fn parse_provider(value: &str) -> Result<Provider> {
    PROVIDERS
        .iter()
        .find(|(name, _)| *name == value)
        .map(|(_, provider)| *provider)
        .ok_or_else(|| Error::Invalid("provider must be gateway, codex, or grok".into()))
}

/// The name `--provider` takes for `provider`.
pub fn provider_name(provider: Provider) -> &'static str {
    PROVIDERS
        .iter()
        .find(|(_, listed)| *listed == provider)
        .map_or("gateway", |(name, _)| name)
}

/// The names are the ones `PermissionMode` serializes to.
fn parse_permission_mode(value: &str) -> Result<PermissionMode> {
    match value {
        "ask" => Ok(PermissionMode::Ask),
        "auto" => Ok(PermissionMode::Auto),
        "full-access" => Ok(PermissionMode::FullAccess),
        _ => Err(Error::Invalid(
            "permission mode must be ask, auto, or full-access".into(),
        )),
    }
}

fn parse_output(value: &str) -> Result<Output> {
    match value {
        "text" => Ok(Output::Text),
        "json" => Ok(Output::Json),
        _ => Err(Error::Invalid("output must be text or json".into())),
    }
}

/// A whole number of seconds from 1 to [`MAX_TIMEOUT_SECONDS`].
fn parse_timeout(value: &str) -> Result<Duration> {
    match value.parse::<u64>() {
        Ok(seconds) if (1..=MAX_TIMEOUT_SECONDS).contains(&seconds) => {
            Ok(Duration::from_secs(seconds))
        }
        _ => Err(Error::Invalid(format!(
            "timeout must be a whole number of seconds from 1 to {MAX_TIMEOUT_SECONDS}"
        ))),
    }
}

/// Splits `NAME=VALUE` at its first `=`. The value may be empty and may
/// hold more `=`; the name may not be empty.
fn parse_env(value: &str) -> Result<(String, String)> {
    match value.split_once('=') {
        Some((name, value)) if !name.is_empty() => Ok((name.to_owned(), value.to_owned())),
        _ => Err(Error::Invalid("--env takes NAME=VALUE".into())),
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
    if options.prompt.is_none() && (options.output.is_some() || options.timeout.is_some()) {
        return Err(Error::Invalid("--output and --timeout require run".into()));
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
        permission_mode,
        env,
        native_tools,
        code_mode,
        output,
        timeout,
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
        && permission_mode.is_none()
        && env.is_empty()
        && *native_tools
        && code_mode.is_none()
        && output.is_none()
        && timeout.is_none()
        && !*stdio
        && listen.is_none()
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

    #[test]
    fn run_and_harness_options_take_their_values() {
        let pair = |name: &str, value: &str| (name.to_owned(), value.to_owned());
        let run =
            options("run hi --permission-mode full-access --env A=1 --env B=x=y --timeout 90");
        assert_eq!(run.permission_mode, Some(PermissionMode::FullAccess));
        assert_eq!(run.env, [pair("A", "1"), pair("B", "x=y")]);
        assert_eq!(run.timeout, Some(Duration::from_secs(90)));
        assert!(run.output.is_none());
        // The harness options go with `acp` too.
        let acp = options("acp --permission-mode ask --env A=1");
        assert_eq!(acp.permission_mode, Some(PermissionMode::Ask));
        assert_eq!(acp.env, [pair("A", "1")]);
        // Reading standard input is the run's work, not the parser's.
        assert_eq!(options("run -").prompt.as_deref(), Some("-"));
        // Pairs keep their order, so a later one of the same name wins.
        let run = options("run hi --env A=1 --env A= --output text --output json");
        assert_eq!(run.env, [pair("A", "1"), pair("A", "")]);
        assert_eq!(run.output, Some(Output::Json));
        let longest = Duration::from_secs(MAX_TIMEOUT_SECONDS);
        let run = options(&format!("run hi --timeout {MAX_TIMEOUT_SECONDS}"));
        assert_eq!(run.timeout, Some(longest));
        assert!(run.permission_mode.is_none() && run.env.is_empty());
    }

    #[test]
    fn bad_values_and_misplaced_options_are_refused() {
        let message = |line: &str| parse_line(line).unwrap_err().to_string();
        let over = format!("run hi --timeout {}", MAX_TIMEOUT_SECONDS + 1);
        for (line, problem) in [
            ("run hi --permission-mode yolo", "permission mode must be"),
            ("run hi --output xml", "output must be text or json"),
            ("run hi --timeout 0", "timeout must be"),
            ("run hi --timeout soon", "timeout must be"),
            ("run hi --timeout -5", "timeout must be"),
            ("run hi --timeout 1.5", "timeout must be"),
            (over.as_str(), "timeout must be"),
            ("run hi --env NOVALUE", "--env takes NAME=VALUE"),
            ("run hi --env =v", "--env takes NAME=VALUE"),
            ("run hi --env", "--env requires a value"),
            ("acp --output json", "require run"),
            ("acp --timeout 5", "require run"),
            ("run --output json hi", "prompt first"),
        ] {
            assert!(message(line).contains(problem), "{line}");
        }
        for option in [
            "--permission-mode ask",
            "--env A=1",
            "--output json",
            "--timeout 5",
        ] {
            let line = format!("acp --connect 127.0.0.1:9 {option}");
            assert!(message(&line).contains("--connect takes only"), "{line}");
        }
    }

    #[test]
    fn names_are_the_ones_the_sdk_serializes() {
        for name in ["ask", "auto", "full-access"] {
            let mode = parse_permission_mode(name).unwrap();
            assert_eq!(serde_json::to_value(mode).unwrap(), name);
        }
        for (name, provider) in PROVIDERS {
            assert_eq!(serde_json::to_value(provider).unwrap(), *name);
            assert_eq!(provider_name(*provider), *name);
            assert_eq!(parse_provider(name).unwrap(), *provider);
        }
    }

    #[test]
    fn help_lists_every_option() {
        for option in SWITCHES.iter().chain(TAKES_VALUE) {
            assert!(HELP.contains(&format!("  {option} ")), "{option}");
        }
    }
}

//! Configures and starts a native engine.

use super::{
    Harness, Inner, Provider,
    transport::{read_loop, write_loop},
};
use crate::{
    Error, Result,
    tool::{ClientHandler, DefaultHandler, Tool, ToolSpec},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, Weak,
        atomic::{AtomicU64, AtomicUsize},
    },
    time::Duration,
};
use tokio::sync::{Notify, broadcast, watch};

/// How far fx asks before the agent acts. The names on the wire are `ask`,
/// `auto` and `full-access`. New variants may be added in a minor release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum PermissionMode {
    /// Every action that needs approval is sent to the
    /// [`ClientHandler`](crate::tool::ClientHandler) as
    /// `session/request_permission`. The default handler declines it.
    Ask,
    /// fx reviews an action itself, with a request to the model, and asks
    /// the handler only when that review does not settle it. fx's default.
    Auto,
    /// Actions run without a review and without a request to the handler.
    FullAccess,
}

pub struct Builder {
    workspace: PathBuf,
    state_dir: Option<PathBuf>,
    model: Option<String>,
    provider: Provider,
    api_key: Option<String>,
    base_url: Option<String>,
    instructions: Option<String>,
    native_tools: bool,
    code_mode: Option<bool>,
    permission_mode: Option<PermissionMode>,
    retry_budget: Option<Duration>,
    environment: HashMap<String, String>,
    tools: Vec<Arc<dyn Tool>>,
    handler: Arc<dyn ClientHandler>,
}

impl Builder {
    pub fn new(workspace: impl Into<PathBuf>) -> Self {
        Self {
            workspace: workspace.into(),
            state_dir: None,
            model: None,
            provider: Provider::Gateway,
            api_key: None,
            base_url: None,
            instructions: None,
            native_tools: true,
            code_mode: None,
            permission_mode: None,
            retry_budget: None,
            environment: HashMap::new(),
            tools: Vec::new(),
            handler: Arc::new(DefaultHandler),
        }
    }
    pub fn state_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.state_dir = Some(path.into());
        self
    }
    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }
    pub fn provider(mut self, provider: Provider) -> Self {
        self.provider = provider;
        self
    }
    /// The BYOK key for the `gateway` provider. A pair saved in this state
    /// directory by [`Harness::configure_provider`](crate::Harness::configure_provider)
    /// wins over this key and [`Builder::base_url`]; `logout(Provider::Gateway)`
    /// removes the saved pair.
    pub fn api_key(mut self, key: impl Into<String>) -> Self {
        self.api_key = Some(key.into());
        self
    }
    /// A Responses-compatible base URL; provider credentials remain instance-local.
    /// Like [`Builder::api_key`], it gives way to a pair saved by `configure_provider`.
    ///
    /// It must use `https`, or `http` for `localhost`, `127.0.0.1`, or
    /// `[::1]`. [`Builder::build`] refuses any other URL with an error that
    /// names the rule, so the key never goes to another endpoint.
    pub fn base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = Some(url.into());
        self
    }
    pub fn instructions(mut self, instructions: impl Into<String>) -> Self {
        self.instructions = Some(instructions.into());
        self
    }
    pub fn native_tools(mut self, enabled: bool) -> Self {
        self.native_tools = enabled;
        self
    }
    /// Lets commands the agent runs call its tools, built-in and application
    /// tools alike, with `fxtool` (on Linux, macOS, and Windows, where
    /// commands run in Git Bash). Each call passes the same permission checks
    /// as a direct call. Left unset, the `code_mode` setting of the state
    /// directory decides, and it is on by default.
    pub fn code_mode(mut self, enabled: bool) -> Self {
        self.code_mode = Some(enabled);
        self
    }
    /// The permission mode every session of this harness starts in, new or
    /// loaded. Left unset, a session starts in the mode saved in the state
    /// directory, which is [`PermissionMode::Auto`] until one is saved.
    ///
    /// The option is never saved, so it applies only to this harness.
    /// [`Session::set_mode`](crate::Session::set_mode) still changes one
    /// session, and that change is saved. With [`PermissionMode::Ask`],
    /// approvals go to the [`ClientHandler`], whose default declines them.
    pub fn permission_mode(mut self, mode: PermissionMode) -> Self {
        self.permission_mode = Some(mode);
        self
    }
    /// How long fx may go on resending a model request after a failure that
    /// is not the request's fault: no connection, a connection or stream
    /// that breaks, a rate limit (HTTP 429 that names no spent quota), or an
    /// HTTP 5xx other than 501 and 505. It counts from the request's first
    /// such failure, for every request of a turn and of its subagents, and
    /// fx starts no resend after it; the request then ends on its error.
    /// Failures that resending cannot fix end the turn at once either way.
    ///
    /// Left unset, the budget is five minutes. [`Duration::ZERO`] resends
    /// nothing. fx counts whole milliseconds, and [`Builder::build`] fails
    /// for a budget longer than a day.
    pub fn retry_budget(mut self, budget: Duration) -> Self {
        self.retry_budget = Some(budget);
        self
    }
    /// Sets a variable for this harness. Never changes the host environment.
    ///
    /// fx reads every entry. The commands the agent runs get the host's
    /// environment and the entries, both without the names that start with a
    /// provider prefix such as `FX_` or `OPENAI_`. An entry replaces the
    /// host's value, so an empty value blanks a host variable, such as the
    /// one the application keeps a key in.
    pub fn env(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.environment.insert(name.into(), value.into());
        self
    }
    pub fn tool(mut self, tool: impl Tool) -> Self {
        self.tools.push(Arc::new(tool));
        self
    }
    pub fn client_handler(mut self, handler: impl ClientHandler) -> Self {
        self.handler = Arc::new(handler);
        self
    }

    /// Starts a native engine inside this process. Requires a Tokio runtime.
    ///
    /// Tools and the client handler run on the runtime this is called on,
    /// so keep that runtime running for as long as the harness: once it
    /// stops, fx's calls to them are refused as cancelled. A tool or handler
    /// that holds the [`Harness`] keeps the engine alive until
    /// [`Harness::shutdown`].
    pub async fn build(self) -> Result<Harness> {
        let workspace = at("workspace", &self.workspace, self.workspace.canonicalize())?;
        if !workspace.is_dir() {
            return Err(Error::Invalid("workspace must be a directory".into()));
        }
        let temporary = if self.state_dir.is_none() {
            Some(tempfile::tempdir()?)
        } else {
            None
        };
        let home = self
            .state_dir
            .as_deref()
            .unwrap_or_else(|| temporary.as_ref().unwrap().path());
        at("state directory", home, std::fs::create_dir_all(home))?;
        let home = at("state directory", home, home.canonicalize())?;
        let specs: Vec<_> = self.tools.iter().map(|tool| tool.spec()).collect();
        let config = self.native_config(&home, &workspace, &specs)?;
        let native = Arc::new(infx_sys::Runtime::new(&config)?);
        let tools = specs
            .iter()
            .zip(self.tools)
            .map(|(spec, tool)| (spec.name.clone(), tool))
            .collect();
        let harness = start(native, tools, self.handler, workspace, home, temporary)?;
        if let Err(error) = harness.initialize().await {
            // Close fx now, so its temporary state directory is gone when
            // this returns rather than when its threads finish. An fx that
            // stopped answering may not close, so the wait is bounded.
            let _ =
                tokio::time::timeout(std::time::Duration::from_secs(10), harness.shutdown()).await;
            return Err(error);
        }
        Ok(harness)
    }

    /// The configuration fx starts with.
    fn native_config(&self, home: &Path, workspace: &Path, specs: &[ToolSpec]) -> Result<Vec<u8>> {
        let mut config = json!({
            "home": home, "workspace_root": workspace, "model": self.model,
            "provider": self.provider, "api_key": self.api_key, "responses_base_url": self.base_url,
            "instructions": self.instructions, "native_tools": self.native_tools, "tools": specs,
            // Null starts sessions in the state directory's saved mode.
            "permission": self.permission_mode,
            "environment": self.environment.iter().map(|(key,value)| json!({"key":key,"value":value})).collect::<Vec<_>>()
        });
        // Sent only when set: a native library without code mode rejects the key.
        if let Some(enabled) = self.code_mode {
            config["code_mode"] = json!(enabled);
        }
        // Sent only when set, as code mode is. fx refuses a budget over a day,
        // which a saturated one always is.
        if let Some(budget) = self.retry_budget {
            config["retry_budget_ms"] =
                json!(u64::try_from(budget.as_millis()).unwrap_or(u64::MAX));
        }
        Ok(serde_json::to_vec(&config)?)
    }
}

/// Names the directory an I/O error is about.
fn at<T>(what: &str, path: &Path, result: std::io::Result<T>) -> std::io::Result<T> {
    result.map_err(|error| {
        std::io::Error::new(error.kind(), format!("{what} {}: {error}", path.display()))
    })
}

/// Starts the writer and reader threads around a new native engine. The
/// reader owns `temporary` and removes it once fx has closed.
fn start(
    native: Arc<infx_sys::Runtime>,
    tools: HashMap<String, Arc<dyn Tool>>,
    handler: Arc<dyn ClientHandler>,
    workspace: PathBuf,
    home: PathBuf,
    temporary: Option<tempfile::TempDir>,
) -> Result<Harness> {
    let (events, _) = broadcast::channel(512);
    let (closed, _) = watch::channel(false);
    let (turn_changed, _) = watch::channel(0);
    // One thread writes every frame, in order. A write can wait while
    // fx's input queue is full, and that wait must never hold a lock,
    // stall a Tokio worker, or stop the reader that lets fx go on.
    let (writer, outgoing) = std::sync::mpsc::channel();
    let writer_native = native.clone();
    let writer_inner = Arc::new(std::sync::OnceLock::<Weak<Inner>>::new());
    let writer_link = writer_inner.clone();
    let queued = Arc::new(AtomicUsize::new(0));
    let writer_queued = queued.clone();
    std::thread::Builder::new()
        .name("infx-writer".into())
        .spawn(move || write_loop(writer_native, outgoing, writer_link, writer_queued))?;
    let inner = Arc::new(Inner {
        native: native.clone(),
        writer,
        pending: Mutex::new(HashMap::new()),
        next_id: AtomicU64::new(1),
        sequence: AtomicU64::new(1),
        events,
        closed,
        tools,
        handler,
        active: Mutex::new(None),
        turn_changed,
        waiting: Mutex::new(HashMap::new()),
        callbacks: Mutex::default(),
        cancelled: Notify::new(),
        queued,
        initialized: Mutex::new(Value::Null),
        workspace,
        home,
    });
    let weak = Arc::downgrade(&inner);
    let _ = writer_inner.set(weak.clone());
    let executor = tokio::runtime::Handle::current();
    std::thread::Builder::new()
        .name("infx-events".into())
        .spawn(move || read_loop(native, weak, executor, temporary))?;
    Ok(Harness(inner))
}

impl Harness {
    /// Initializes fx and keeps its capabilities, with INFX's own details.
    async fn initialize(&self) -> Result<()> {
        let mut initialized = self.request("initialize", json!({"protocolVersion":1,"clientCapabilities":{},"clientInfo":{"name":"infx","version":env!("CARGO_PKG_VERSION")}})).await?;
        initialized["agentInfo"] =
            json!({"name":"infx","title":"INFX","version":env!("CARGO_PKG_VERSION")});
        initialized["_meta"]["infx"] = json!({"nativeRevision":infx_sys::revision(),"sharedRuntime":true,"listener":"loopback-tcp"});
        *self.0.initialized.lock().unwrap() = initialized;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `permission` key of the configuration `builder` gives fx.
    fn permission(builder: Builder) -> Value {
        let root = Path::new("/");
        let config = builder.native_config(root, root, &[]).unwrap();
        serde_json::from_slice::<Value>(&config).unwrap()["permission"].clone()
    }

    #[test]
    fn the_configuration_carries_the_permission_mode() {
        for (mode, name) in [
            (PermissionMode::FullAccess, "full-access"),
            (PermissionMode::Ask, "ask"),
            (PermissionMode::Auto, "auto"),
        ] {
            assert_eq!(permission(Builder::new("/").permission_mode(mode)), name);
        }
        // Null leaves the choice to the mode saved in the state directory.
        assert!(permission(Builder::new("/")).is_null());
    }
}

use crate::{Error, Harness, Provider, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// A handle to a saved native session. A harness has one loaded session at a
/// time; loading or creating another session changes that shared selection.
#[derive(Clone)]
pub struct Session {
    harness: Harness,
    id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnResult {
    pub stop_reason: String,
    #[serde(flatten)]
    pub metadata: serde_json::Map<String, Value>,
}

#[derive(Debug, Clone)]
pub struct Answer {
    pub text: String,
    pub turn: TurnResult,
}

/// Device codes work without a browser or callback listener on the host.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LoginMethod {
    DeviceCode,
    Browser,
}

impl Harness {
    /// Starts a new session. fx runs one turn at a time, and a new session
    /// takes over from the active one, so a turn still running in another
    /// session ends as cancelled.
    pub async fn session(&self) -> Result<Session> {
        let result = self
            .request(
                "session/new",
                json!({"cwd":self.workspace(),"mcpServers":[]}),
            )
            .await?;
        let id = result["sessionId"]
            .as_str()
            .ok_or_else(|| Error::Invalid("native session response lacks sessionId".into()))?
            .to_owned();
        Ok(Session {
            harness: self.clone(),
            id,
        })
    }
    /// Loads a saved session. Like [`Harness::session`], it ends a turn
    /// still running in another session.
    pub async fn load_session(&self, id: impl Into<String>) -> Result<Session> {
        let id = id.into();
        self.request(
            "session/load",
            json!({"sessionId":id,"cwd":self.workspace(),"mcpServers":[]}),
        )
        .await?;
        Ok(Session {
            harness: self.clone(),
            id,
        })
    }
    /// Attach an SDK handle to the session already loaded by an ACP peer.
    pub fn session_handle(&self, id: impl Into<String>) -> Session {
        Session {
            harness: self.clone(),
            id: id.into(),
        }
    }
    pub async fn list_sessions(&self) -> Result<Value> {
        self.request("session/list", json!({})).await
    }
    pub async fn switch_provider(&self, provider: Provider) -> Result<Value> {
        self.request("fx/provider/switch", json!({"provider":provider}))
            .await
    }
    pub async fn provider_status(&self) -> Result<Value> {
        self.request("fx/provider/status", json!({})).await
    }
    pub async fn logout(&self, provider: Provider) -> Result<Value> {
        self.request("fx/provider/logout", json!({"provider":provider}))
            .await
    }
    pub async fn refresh_credentials(&self, provider: Provider) -> Result<Value> {
        self.request("fx/provider/refresh", json!({"provider":provider}))
            .await
    }
    pub async fn configure_provider(&self, base_url: &str, api_key: &str) -> Result<Value> {
        self.request(
            "fx/provider/configure",
            json!({"baseUrl":base_url,"apiKey":api_key}),
        )
        .await
    }
    pub async fn login(&self, provider: Provider) -> Result<Value> {
        self.login_with_method(provider, LoginMethod::DeviceCode)
            .await
    }
    /// Wait for the authorization URL/code to become available. Authorization
    /// itself remains observable through `login_status` from every attachment.
    pub async fn login_with_method(
        &self,
        provider: Provider,
        method: LoginMethod,
    ) -> Result<Value> {
        let mut status = self
            .request(
                "fx/provider/login/start",
                json!({"provider":provider,"method":method}),
            )
            .await?;
        tokio::time::timeout(std::time::Duration::from_secs(60), async {
            while status["state"] == "preparing" {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                status = self.login_status().await?;
            }
            Ok(status)
        })
        .await
        .map_err(|_| Error::Timeout)?
    }
    pub async fn login_status(&self) -> Result<Value> {
        self.request("fx/provider/login/status", json!({})).await
    }
    pub async fn submit_login_code(&self, code: &str) -> Result<Value> {
        self.request("fx/provider/login/submitCode", json!({"code":code}))
            .await
    }
    pub async fn cancel_login(&self) -> Result<Value> {
        let result = self.request("fx/provider/login/cancel", json!({})).await?;
        if result["cancelled"] == true {
            tokio::time::timeout(std::time::Duration::from_secs(60), async {
                loop {
                    let status = self.login_status().await?;
                    if status["state"] != "preparing" && status["state"] != "polling" {
                        return Ok::<(), Error>(());
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
            })
            .await
            .map_err(|_| Error::Timeout)??;
        }
        Ok(result)
    }
    pub async fn provider_usage(&self) -> Result<Value> {
        self.request("fx/provider/usage", json!({})).await
    }
    pub async fn bash_first(&self, enabled: bool) -> Result<Value> {
        self.request("fx/toolMode/set", json!({"bashFirst":enabled}))
            .await
    }
    /// Turns code mode on or off for this harness: whether commands the agent
    /// starts from now on can call its tools with `fxtool`.
    pub async fn code_mode(&self, enabled: bool) -> Result<Value> {
        self.request("fx/toolMode/set", json!({"codeMode":enabled}))
            .await
    }

    /// Import credentials from supported Codex/Grok CLI stores in this profile.
    /// Use explicit environment entries to point at an existing CLI profile.
    pub async fn import_cli_credentials(&self) -> Result<Value> {
        self.request("fx/provider/setup/start", json!({})).await
    }
    pub async fn credential_import_status(&self) -> Result<Value> {
        self.request("fx/provider/setup/status", json!({})).await
    }
}

/// The most text `Session::ask` collects.
const MAX_ANSWER: usize = 8 * 1024 * 1024;

fn push_text(text: &mut String, chunk: &str) -> Result<()> {
    if text.len() + chunk.len() > MAX_ANSWER {
        return Err(Error::Invalid(
            "collected answer exceeds 8 MiB; use streaming".into(),
        ));
    }
    text.push_str(chunk);
    Ok(())
}

impl Session {
    /// Convenience interface that collects assistant text. Use `prompt` and
    /// `Harness::subscribe` when the application needs streaming events.
    ///
    /// Text from an earlier turn on this session that is still ending is
    /// left out. If this subscriber misses events
    /// ([`Error::Lagged`](crate::Error::Lagged)) or the text passes 8 MiB,
    /// `ask` returns the error, and a turn still running is cancelled.
    pub async fn ask(&self, text: impl Into<String>) -> Result<Answer> {
        let mut events = self.harness.subscribe();
        let (queued, mut started) = tokio::sync::oneshot::channel();
        let (answered, mut ended) = tokio::sync::oneshot::channel();
        let params = json!({"sessionId":self.id,"prompt":[{"type":"text","text":text.into()}]});
        let turn =
            self.harness
                .request_from("session/prompt", params, None, Some(queued), Some(answered));
        tokio::pin!(turn);
        // Events numbered below `start` belong to an earlier turn. Until the
        // prompt is queued the number is unknown, so this session's text
        // waits in `early`, at most 8 MiB of it; the oldest goes first, as
        // it is the earlier turn's.
        let mut start = None;
        // Once fx has answered, events from here on are a later turn's.
        let mut end = u64::MAX;
        let mut early: std::collections::VecDeque<(u64, String)> =
            std::collections::VecDeque::new();
        let mut early_bytes = 0;
        let mut text = String::new();
        loop {
            tokio::select! {
                biased;
                queued = &mut started, if start.is_none() => {
                    // A prompt never queued has no events of its own.
                    let first = queued.map_or(u64::MAX, |queued| queued.sequence);
                    start = Some(first);
                    for (sequence, chunk) in early.drain(..) {
                        if sequence >= first {
                            push_text(&mut text, &chunk)?;
                        }
                    }
                },
                result = &mut turn => {
                    let turn: TurnResult = serde_json::from_value(result?)?;
                    let first = match start {
                        Some(first) => first,
                        None => started.try_recv().map_or(u64::MAX, |queued| queued.sequence),
                    };
                    // Events from `end` on came after fx's answer, so they
                    // belong to a later turn.
                    if let Ok(answered) = ended.try_recv() {
                        end = answered;
                    }
                    let turn_range = first..end;
                    for (sequence, chunk) in early.drain(..) {
                        if turn_range.contains(&sequence) {
                            push_text(&mut text, &chunk)?;
                        }
                    }
                    // A harness that closed right after answering has
                    // nothing more to give; the answer stands.
                    loop {
                        match events.try_recv() {
                            Ok(Some(event)) if event.sequence >= end => break,
                            Ok(Some(event)) => self.collect_from(first, &mut text, &event)?,
                            Ok(None) | Err(Error::Closed) => break,
                            Err(error) => return Err(error),
                        }
                    }
                    return Ok(Answer { text, turn });
                },
                event = events.recv() => {
                    let event = event?;
                    if let Ok(answered) = ended.try_recv() {
                        end = answered;
                    }
                    if event.sequence >= end {
                        continue;
                    }
                    match start {
                        Some(first) => self.collect_from(first, &mut text, &event)?,
                        None => if let Some(chunk) = self.chunk(&event).filter(|chunk| !chunk.is_empty()) {
                            early_bytes += chunk.len();
                            early.push_back((event.sequence, chunk.to_owned()));
                            while early_bytes > MAX_ANSWER {
                                let (_, dropped) = early.pop_front().unwrap();
                                early_bytes -= dropped.len();
                            }
                        },
                    }
                },
            }
        }
    }

    /// Collects `event`'s text if it is numbered `first` or later.
    fn collect_from(&self, first: u64, text: &mut String, event: &crate::Event) -> Result<()> {
        match self.chunk(event) {
            Some(chunk) if event.sequence >= first => push_text(text, chunk),
            _ => Ok(()),
        }
    }

    /// The answer text `event` carries for this session, if any.
    fn chunk<'a>(&self, event: &'a crate::Event) -> Option<&'a str> {
        if event.params["sessionId"] == self.id
            && event.params["update"]["sessionUpdate"] == "agent_message_chunk"
        {
            event.params["update"]["content"]["text"].as_str()
        } else {
            None
        }
    }
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn harness(&self) -> &Harness {
        &self.harness
    }
    /// Runs one turn and returns how it ended. A harness runs one turn at a
    /// time across all its sessions and ACP clients; a prompt sent while
    /// another turn runs fails with [`Error::TurnActive`](crate::Error::TurnActive).
    /// After a dropped turn, a prompt first waits up to 30 seconds for that
    /// turn to end in fx. Every prompt takes the turn, fx commands such as
    /// `/ps` included; use [`status`](Self::status) to look at a running
    /// turn and [`steer`](Self::steer) to redirect it. Dropping the future
    /// cancels the turn.
    ///
    /// A live `Session` keeps its harness's engine running, as a
    /// [`Harness`] clone does.
    pub async fn prompt(&self, text: impl Into<String>) -> Result<TurnResult> {
        self.prompt_content(vec![json!({"type":"text","text":text.into()})])
            .await
    }
    /// Like [`prompt`](Self::prompt), but accepts ACP content blocks,
    /// including text, images, and resources.
    pub async fn prompt_content(&self, content: Vec<Value>) -> Result<TurnResult> {
        Ok(serde_json::from_value(
            self.harness
                .request(
                    "session/prompt",
                    json!({"sessionId":self.id,"prompt":content}),
                )
                .await?,
        )?)
    }
    /// Queues `session/cancel` for this session; it reaches fx after any frame
    /// queued before it.
    pub fn cancel(&self) -> Result<()> {
        self.harness
            .notify("session/cancel", json!({"sessionId":self.id}))
    }
    /// Send input to the exact active turn reported by `status`.
    pub async fn steer(&self, expected_turn_id: &str, text: &str) -> Result<Value> {
        self.harness.request("fx/turn/steer", json!({"sessionId":self.id,"expectedTurnId":expected_turn_id,"input":[{"type":"text","text":text}]})).await
    }
    pub async fn status(&self) -> Result<Value> {
        self.harness
            .request("fx/turn/status", json!({"sessionId":self.id}))
            .await
    }
    pub async fn set_option(&self, key: &str, value: impl Into<Value>) -> Result<Value> {
        self.harness
            .request(
                "session/set_config_option",
                json!({"sessionId":self.id,"configId":key,"value":value.into()}),
            )
            .await
    }
    pub async fn set_mode(&self, mode: &str) -> Result<Value> {
        self.harness
            .request(
                "session/set_mode",
                json!({"sessionId":self.id,"modeId":mode}),
            )
            .await
    }
    pub async fn compact(&self) -> Result<TurnResult> {
        self.prompt("/compact").await
    }
    pub async fn close(&self) -> Result<Value> {
        self.harness
            .request("session/close", json!({"sessionId":self.id}))
            .await
    }
    pub async fn remove(&self) -> Result<Value> {
        self.harness
            .request("session/remove", json!({"sessionId":self.id}))
            .await
    }
    pub async fn write_stdin(&self, process_id: u64, chars: &str) -> Result<Value> {
        self.harness
            .request(
                "fx/unifiedExec/writeStdin",
                json!({"sessionId":self.id,"processId":process_id,"chars":chars}),
            )
            .await
    }
    pub async fn kill_process(&self, process_id: u64) -> Result<Value> {
        self.harness
            .request(
                "fx/unifiedExec/kill",
                json!({"sessionId":self.id,"processId":process_id}),
            )
            .await
    }
}

# Rust SDK guide

A `Harness` owns one embedded fx engine. Build it once, open a session, and
send prompts. Clones of a harness share its engine.

## Build a harness

```rust,no_run
use infx::{Harness, Result};

#[tokio::main]
async fn main() -> Result<()> {
    let harness = Harness::builder(std::env::current_dir()?)
        .model("openai/gpt-5")
        .base_url("https://your-provider.example/v1")
        .api_key(std::env::var("MY_MODEL_KEY").expect("set MY_MODEL_KEY"))
        .state_dir("./agent-state")
        .build().await?;

    let result = async {
        let session = harness.session().await?;
        let answer = session.ask("Explain this workspace").await?;
        println!("{}", answer.text);
        Ok(())
    }
    .await;
    let shutdown = harness.shutdown().await;
    result.and(shutdown)
}
```

The builder's first argument is the agent's workspace. Omit `state_dir` for a
temporary profile. A persistent profile stores fx state under
`<state_dir>/.fx/`, including credentials and saved sessions. Multiple
`Harness` instances have independent configuration; clones share their engine.
INFX does not change the application's environment or working directory.
Provider environment variables must be supplied explicitly through builder
methods or `Builder::env`.

A command the agent runs inherits the application's environment as it was
when the harness was built, `HOME` included, with two differences:

- Variables whose name starts with a provider prefix are left out: `FX_`,
  `OPENAI_`, `GROK_`, `CODEX_`, `AI_GATEWAY_`, `VERCEL_`, `GEMINI_`,
  `GOOGLE_`, `XAI_`, and `OPENROUTER_`.
- `Builder::env` entries are added, except those with such a prefix, which
  only fx reads. An entry replaces the application's value, so
  `.env("MY_MODEL_KEY", "")` blanks a variable the application keeps a key in.

The state directory, `api_key`, and `base_url` never reach a command. Paths
that start with `~` and the home directory the model is told are the
application's `HOME`, not the state directory.

Shut a harness down explicitly, as above, so it can cancel work and wait for
native cleanup.

## Answers and streaming

`ask` collects up to 8 MiB of assistant text: the text of the turn's agent
messages, with one blank line between two messages. A turn that calls a tool
usually has two, the text before the call and the text after it.

For streaming, subscribe before calling `session.prompt(...)` and consume
`Events::recv()` concurrently. Events include text, reasoning, tool progress,
permission-related updates, and session lifecycle notifications. fx sends a
message's text as `agent_message_chunk` updates and puts no line break between
two messages, so printing the chunks as they come glues the messages together.
Give every event to a `MessageText` instead and print what `push` returns; it
adds the blank line `ask` adds. Use a new `MessageText` for each turn.

```rust,no_run
use infx::{Events, MessageText, Result, Session};

async fn stream(session: &Session, mut events: Events) -> Result<()> {
    let mut text = MessageText::new(session.id());
    let turn = session.prompt("Explain this workspace");
    tokio::pin!(turn);
    loop {
        tokio::select! {
            result = &mut turn => {
                result?;
                // A ready reply can race with text that is still queued.
                while let Some(event) = events.try_recv()? {
                    if let Some(part) = text.push(&event) {
                        print!("{part}");
                    }
                }
                return Ok(());
            }
            event = events.recv() => {
                if let Some(part) = text.push(&event?) {
                    print!("{part}");
                }
            }
        }
    }
}
```

See the [streaming example](../crates/infx/examples/stream.rs).

## One session per harness

One harness has **one loaded session and one active root turn**. Creating or
loading a session changes that shared selection for every SDK handle and ACP
attachment. Use separate harnesses with separate state directories for
independent concurrent root sessions. Concurrent native subagents remain part
of the fx runtime. The [saved sessions example](../crates/infx/examples/sessions.rs)
resumes a conversation in another process.

## Control surface

| Capability | Rust interface |
| --- | --- |
| Create, load, list, close, delete sessions | `session`, `load_session`, `list_sessions`, `Session::close/remove` |
| Attach to an ACP-created session | `session_handle` |
| Text, images, resources | `Session::ask/prompt/prompt_content` |
| Turn observation, steering, cancellation | `Session::status/steer/cancel` |
| Compaction | `Session::compact` |
| Model, reasoning effort, mode and session options | `Session::set_option/set_mode` |
| Permission mode | `Builder::permission_mode` sets the mode every session of the harness starts in, and is not saved. `Session::set_mode` changes one session, and that mode is saved in the state directory |
| Provider, BYOK, OAuth, usage | [Provider methods](providers.md) |
| Tool projection | `bash_first`, `code_mode`, `Builder::native_tools/code_mode/tool` ([tools](tools-and-code-mode.md)) |
| Unified Exec input, output observation, termination | `Session::write_stdin/kill_process` |
| Native configuration overrides | `Builder::env/instructions` |
| Resending model requests that fail | `Builder::retry_budget` ([failing requests](#failing-model-requests)) |
| Remaining native ACP extensions | `Harness::request/notify` |

`request` retains fx's native JSON shape and errors. It does not make an
unsupported native method available. Core features such as skills, permission
review, compaction, and subagents remain owned by fx, with its existing behavior
and provider limitations. MCP is intentionally unsupported in this fork.

Ordinary Unified Exec tools run directly in the embedded process. Legacy
terminal features that re-execute fx require an explicitly supplied
`FX_EMBEDDED_HELPER`; they never re-execute the embedding application. Custom
storage engines, a stable Rust hook API, and listeners on non-loopback addresses are
not supported.

## Limits and lifecycle

Queues and frames are bounded. A slow event consumer receives `Error::Lagged`
with the number of events it missed, and can go on receiving: the events are
lost, not the turn. `ask` returns that error instead, since its text would be
incomplete. An ACP attachment that falls behind disconnects. Control calls
time out after 60 seconds, host callbacks after five minutes. Dropping a
prompt future cancels its turn; other submitted controls may already have
committed. Explicit `shutdown` cancels work and waits for native cleanup.
Final handle destruction joins native workers before freeing state.

### Failing model requests

When a model request fails for a reason that is not the request's fault, fx
waits and sends it again: no connection, a connection or stream that breaks,
a rate limit (HTTP 429 that names no spent quota), or an HTTP 5xx other than
501 and 505. It does so for five minutes from the request's first such
failure, or for the time `Builder::retry_budget` sets, and starts no resend
after that. The budget holds for every request of a turn and of its
subagents; a turn makes one request per step. `Duration::ZERO` resends
nothing, and `build` fails for a budget longer than a day.

When the budget runs out, the turn ends on the error:

- After an HTTP error, `prompt` returns stop reason `refusal`, and the
  agent's message names the error, such as `HTTP 503: ...`, which is the text
  `ask` returns.
- After a connection or stream failure, or a server error the provider
  reports inside the stream, `prompt` and `ask` return `Error::Rpc`.

Failures that resending cannot fix, such as HTTP 400 or a refused sign-in,
end the turn at once whatever the budget, and the safety review of a command
keeps its own bound of two minutes. To bound a whole prompt, drop its future
or call `Session::cancel` when the application's own time runs out.

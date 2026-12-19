# Rust SDK guide

A `Harness` owns one embedded fx engine. Build it once, open a session, and
send prompts. Clones of a harness share its engine; separate harnesses have independent
configuration and state.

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

Shut a harness down explicitly, as above, so it can cancel work and wait for
native cleanup.

## Answers and streaming

`ask` collects up to 8 MiB of assistant text. For streaming, subscribe before
calling `session.prompt(...)` and consume `Events::recv()` concurrently. Events
include text, reasoning, tool progress, permission-related updates, and session
lifecycle notifications. See the [streaming example](../crates/infx/examples/stream.rs).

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
| Provider, BYOK, OAuth, usage | [Provider methods](providers.md) |
| Tool projection | `bash_first`, `code_mode`, `Builder::native_tools/code_mode/tool` ([tools](tools-and-code-mode.md)) |
| Unified Exec input, output observation, termination | `Session::write_stdin/kill_process` |
| Native configuration overrides | `Builder::env/instructions` |
| Remaining native ACP extensions | `Harness::request/notify` |

`request` retains fx's native JSON shape and errors. It does not make an
unsupported native method available. Core features such as skills, permission
review, compaction, and subagents remain owned by fx, with its existing behavior
and provider limitations. MCP is intentionally unsupported in this fork.

Ordinary Unified Exec tools run directly in the embedded process. Legacy
terminal features that re-execute fx require an explicitly supplied
`FX_EMBEDDED_HELPER`; they never re-execute the embedding application. Custom
storage engines, a stable Rust hook API, and remote authenticated listeners are
outside this initial version.

## Limits and lifecycle

Queues and frames are bounded. A slow event consumer receives `Error::Lagged`;
an ACP attachment that falls behind disconnects. Control calls time out after
60 seconds, host callbacks after five minutes. Dropping a prompt future cancels
its turn; other submitted controls may already have committed. Explicit
`shutdown` cancels work and waits for native cleanup. Final handle destruction
joins native workers before freeing state.

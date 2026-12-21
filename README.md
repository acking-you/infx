<p align="center">
  <img src="https://raw.githubusercontent.com/acking-you/infx/main/docs/assets/infx-poster.svg" alt="INFX: embed an agent like a database. A native agent engine, powered by fx, linked into your Rust application." width="100%">
</p>

<p align="center">
  <a href="https://crates.io/crates/infx"><img alt="crates.io" src="https://img.shields.io/crates/v/infx.svg"></a>
  <a href="https://docs.rs/infx"><img alt="docs.rs" src="https://img.shields.io/docsrs/infx"></a>
  <a href="https://github.com/acking-you/infx/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/acking-you/infx/actions/workflows/ci.yml/badge.svg"></a>
  <a href="https://github.com/acking-you/infx/blob/main/LICENSE"><img alt="License: Apache-2.0" src="https://img.shields.io/badge/license-Apache--2.0-blue.svg"></a>
</p>

# INFX

**INFX** (pronounced *infix*) is an embeddable agent engine for Rust
applications, powered by [fx](https://github.com/acking-you/fx). Link it into a
program the way you would link an embedded database: there is no agent service
to operate, no Zig toolchain to install, and state lives where the application
puts it.

- **In-process engine.** fx's agent loop, tools, context compaction, and saved
  sessions run inside your process from a precompiled static library.
- **One shared runtime.** Rust SDK calls and ACP clients, over stdio or a
  token-protected loopback listener, drive the same live session.
- **Application tools.** Register Rust tools that execute inside the native
  agent loop and pass through fx's admission policy.
- **Code mode.** Commands the agent runs can call every tool, application
  tools included, through `fxtool`, and filter large results before the model
  reads them.
- **Bring your own key.** Use any OpenAI Responses-compatible endpoint, or sign
  in to Codex and Grok with device-code authorization.
- **Prebuilt targets.** Linux GNU and macOS on x86_64/aarch64, and Windows
  x86_64 MSVC.

INFX 0.3.0 links fx v0.0.24. The API is early and may change in future 0.x
releases.

## Quick start

Add the crate to your application. No repository preparation or Zig installation is needed:

```toml
[dependencies]
infx = "0.3.0"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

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

Omit `state_dir` for a temporary profile; a persistent one keeps credentials
and saved sessions under `<state_dir>/.fx/`. INFX does not change the
application's environment or working directory. For streaming, subscribe to
events before calling `session.prompt(...)` and join the text with
`MessageText`. The [Rust SDK guide](https://github.com/acking-you/infx/blob/main/docs/sdk.md)
covers sessions, events, and limits.

## Try it from a terminal

The `infx` command runs the same engine:

```sh
cargo install infx --locked

export MY_MODEL_KEY='your-key'
infx run "Explain this workspace" \
  --workspace . \
  --model openai/gpt-5 \
  --base-url https://your-provider.example/v1 \
  --api-key-env MY_MODEL_KEY
```

BYOK uses the OpenAI Responses protocol; an endpoint that implements only Chat
Completions is not sufficient. See [the `infx` command](https://github.com/acking-you/infx/blob/main/docs/cli.md) for every
option, and [providers](https://github.com/acking-you/infx/blob/main/docs/providers.md) for signing in to Codex or Grok,
which the CLI can then use with `--provider` and the same `--state-dir`.

In a script, read the prompt from standard input, bound the run, and take the
result as JSON Lines. The exit status tells a normal end (0) from a failure
(1), a token or request limit (3), a timeout (124), and a signal (130):

```sh
git diff | infx run - --output json --timeout 300 \
  --workspace . --model openai/gpt-5 \
  --base-url https://your-provider.example/v1 --api-key-env MY_MODEL_KEY \
  | jq -r 'select(.type == "result") | .text'
```

## Tools, in the loop and in bash

Register a Rust tool with `.tool(...)` on the builder. It runs inside the native
agent turn under fx's admission policy. Mutable tools default to requiring approval,
which your `ClientHandler` decides; the default handler declines.
`.permission_mode(...)` on the builder, or `infx --permission-mode`, selects
how far fx asks: `Ask` sends every approval to the handler, `Auto` (fx's
default) reviews actions itself, and `FullAccess` runs them unchecked.

Code mode is on by default: every command the agent runs finds `fxtool` on its
`PATH`, so it can call the agent's tools from bash and keep a large result out
of the model's context:

```sh
fxtool lookup_inventory '{"sku":"keyboard"}' | jq .quantity
```

Turn it off with `.code_mode(false)` or `infx --no-code-mode`. See
[application tools and code mode](https://github.com/acking-you/infx/blob/main/docs/tools-and-code-mode.md).

## Share a live session over ACP

```rust,no_run
async fn share_session(harness: infx::Harness) -> infx::Result<()> {
    let session = harness.session().await?;
    let listener = harness.listen("127.0.0.1:7788".parse().unwrap()).await?;
    // Clients prove access with the listener's token; hand it over privately.
    let token_file = harness.state_dir().join("acp-7788.token");
    listener.write_token_file(&token_file)?;

    // An ACP client can now control the session created by the SDK.
    let status = session.status().await?;
    println!("{status}");

    listener.remove_token_file(&token_file)?;
    listener.shutdown().await?; // Detach clients; keep the harness alive.
    harness.shutdown().await
}
```

```sh
# Serve ACP on a loopback listener; it runs until Ctrl-C.
infx acp --listen 127.0.0.1:7788 --workspace . --state-dir ./agent-state

# In another terminal, or as an ACP client's command: bridge stdio to it.
infx acp --connect 127.0.0.1:7788 --token-file ./agent-state/acp-7788.token
```

The listener accepts loopback addresses only, and every connection must first
send its token. One harness has one loaded session and one active root turn,
shared by every attachment. See [ACP](https://github.com/acking-you/infx/blob/main/docs/acp.md) for the handshake, limits,
and how replies and events are routed.

## Runnable examples

The [examples guide](https://github.com/acking-you/infx/blob/main/crates/infx/examples/README.md) includes setup, expected
behavior, lifecycle details, and PowerShell instructions for eight applications:

| Application | Demonstrates |
| --- | --- |
| [Basic embedding](https://github.com/acking-you/infx/blob/main/crates/infx/examples/embed.rs) | Collect an answer with a small SDK integration |
| [Streaming](https://github.com/acking-you/infx/blob/main/crates/infx/examples/stream.rs) | Incremental text joined with `MessageText`, final event draining, Ctrl-C cancellation |
| [Chat loop](https://github.com/acking-you/infx/blob/main/crates/infx/examples/chat.rs) | Turn-by-turn agent with built-in tools, terminal approvals, and per-turn cancellation |
| [Custom Rust tool](https://github.com/acking-you/infx/blob/main/crates/infx/examples/custom_tool.rs) | Validated application inventory lookup inside the native loop |
| [Saved sessions](https://github.com/acking-you/infx/blob/main/crates/infx/examples/sessions.rs) | Resume a conversation in another process |
| [Provider control](https://github.com/acking-you/infx/blob/main/crates/infx/examples/provider.rs) | Persist BYOK configuration and share it between SDK handles |
| [Device authorization](https://github.com/acking-you/infx/blob/main/crates/infx/examples/oauth.rs) | Codex/Grok login from another device, expiration and cancellation |
| [ACP service](https://github.com/acking-you/infx/blob/main/crates/infx/examples/acp.rs) | SDK-owned session shared over stdio and a listener |

For a complete application, try [INFX Notebook](https://github.com/acking-you/infx/blob/main/examples/notebook/README.md). It
resolves `infx = "0.3.0"` from crates.io, with no path dependency, reads real
Markdown notes through a Rust tool, streams cited answers, and restores
conversations after a process restart.

## Upgrading from 0.2

- A command the agent runs keeps the application's `HOME` and no longer gets
  the harness's API key, base URL, or any variable with a provider prefix
  such as `OPENAI_`.
- `build` and `configure_provider` refuse a base URL that is not `https`, or
  `http` on this machine, instead of sending the key elsewhere.
- A command has no input, and its result starts with the exit code and keeps
  both ends of a long output.
- `Session::ask` puts one blank line between two agent messages of a turn.
- `infx run` has new exit statuses, handles a signal by cancelling the turn,
  and reads the prompt from standard input for `-`.

[Upgrading](https://github.com/acking-you/infx/blob/main/docs/upgrading.md) lists every breaking and behavior change, the
changes from 0.1 to 0.2, and the rename from Harnel.

## Platforms

Default builds need Rust 1.85 or newer and the platform linker. Cargo selects a
precompiled fx v0.0.24 library for the target, checks its checksum and ABI, and
links it statically; no Zig compiler, fx executable, or build-time download is
involved.

| Target | Minimum |
| --- | --- |
| Linux GNU, x86_64 and aarch64 | glibc 2.28 |
| macOS, x86_64 and aarch64 | macOS 13 |
| Windows x86_64 MSVC | Windows 10 |

Building fx from source with Zig 0.17.1 is an explicit option. See
[platforms and native builds](https://github.com/acking-you/infx/blob/main/docs/native-builds.md).

## Documentation

| Guide | Covers |
| --- | --- |
| [Rust SDK guide](https://github.com/acking-you/infx/blob/main/docs/sdk.md) | Harnesses, sessions, streaming, control surface |
| [Application tools and code mode](https://github.com/acking-you/infx/blob/main/docs/tools-and-code-mode.md) | Rust tools and `fxtool` |
| [ACP](https://github.com/acking-you/infx/blob/main/docs/acp.md) | Stdio, the listener and its token, shared state |
| [Providers and authentication](https://github.com/acking-you/infx/blob/main/docs/providers.md) | BYOK, Codex and Grok sign-in |
| [The `infx` command](https://github.com/acking-you/infx/blob/main/docs/cli.md) | `infx run`, `infx acp`, options |
| [Platforms and native builds](https://github.com/acking-you/infx/blob/main/docs/native-builds.md) | Targets, prebuilt and source builds |
| [Upgrading](https://github.com/acking-you/infx/blob/main/docs/upgrading.md) | From 0.2, from 0.1, and from Harnel |
| [Design](https://github.com/acking-you/infx/blob/main/docs/design.md) | Why INFX exists, architecture, the name |
| [Development and releases](https://github.com/acking-you/infx/blob/main/docs/development.md) | Checks, CI, releases |
| [Logo and artwork](https://github.com/acking-you/infx/blob/main/docs/brand.md) | Mark, logos, banner, poster |

## Why INFX

Applications should be able to add an agent as easily as they add an embedded
database. INFX aims to bring the qualities that make SQLite useful to the
agent harness: a small native runtime, a direct library interface, explicit
ownership of state, and no mandatory service to operate. This is the product
direction, not a claim of SQLite's size or maturity; see [design](https://github.com/acking-you/infx/blob/main/docs/design.md). It reuses fx's Zig
implementation instead of maintaining a second agent loop; Rust ergonomics,
transport attachment, and distribution belong here.

The name reads three ways. **IN + FX**: the fx engine, inside your application.
**Infix**: in linguistics, an affix inserted inside a word, as INFX inserts an
agent inside a host program rather than running beside it. **X**: the open
end, any host and any boundary the agent needs to reach.

## Contributing

Read [AGENTS.md](https://github.com/acking-you/infx/blob/main/AGENTS.md) first. From a checkout:

```sh
python3 scripts/prepare-native.py
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --all-targets --locked
```

[Development and releases](https://github.com/acking-you/infx/blob/main/docs/development.md) lists the full checks and the
release procedure.

## License

Apache-2.0. The bundled fx source retains its own copyright and license notices.

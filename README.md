<p align="center">
  <img src="https://raw.githubusercontent.com/acking-you/infx/main/docs/assets/infx-poster.svg" alt="INFX: embed an agent like a database. A native agent engine, powered by fx, linked into any app." width="100%">
</p>

<p align="center">
  <a href="https://crates.io/crates/infx"><img alt="crates.io" src="https://img.shields.io/crates/v/infx.svg"></a>
  <a href="https://docs.rs/infx"><img alt="docs.rs" src="https://img.shields.io/docsrs/infx"></a>
  <a href="https://github.com/acking-you/infx/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/acking-you/infx/actions/workflows/ci.yml/badge.svg"></a>
  <a href="LICENSE"><img alt="License: Apache-2.0" src="https://img.shields.io/badge/license-Apache--2.0-blue.svg"></a>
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
  loopback listener, drive the same live session.
- **Bring your own key.** Use any OpenAI Responses-compatible endpoint, or sign
  in to Codex and Grok with device-code authorization.
- **Application tools.** Register Rust tools that execute inside the native
  agent loop and pass through fx's admission policy.
- **Prebuilt targets.** Linux GNU and macOS on x86_64/aarch64, and Windows
  x86_64 MSVC.

## Quick start

Add the crate to your application. No repository preparation or Zig installation is needed:

```toml
[dependencies]
infx = "0.2.0"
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

Omit `state_dir` for a temporary profile. A persistent profile stores fx state
under `<state_dir>/.fx/`, including credentials and saved sessions. Multiple
`Harness` instances have independent configuration; clones share their engine.
INFX does not change the application's environment or working directory.
Provider environment variables must be supplied explicitly through builder
methods or `Builder::env`.

`ask` collects up to 8 MiB of assistant text. For streaming, subscribe before
calling `session.prompt(...)` and consume `Events::recv()` concurrently. Events
include text, reasoning, tool progress, permission-related updates, and session
lifecycle notifications. See the [streaming example](crates/infx/examples/stream.rs).

## Why INFX exists

Applications should be able to add an agent as easily as they add an embedded
database. INFX aims to bring the qualities that make SQLite useful to the
agent harness: a small native runtime, a direct library interface, explicit
ownership of state, and no mandatory service to operate.

The application supplies its model credentials, tools, instructions, and user
interface. INFX supplies the execution loop, session state, streaming events,
context management, and provider controls. Rust code and ACP clients operate on
the same running harness through SDK, stdio, and listener interfaces.

INFX reuses fx's Zig implementation instead of maintaining a second agent
loop. The fx fork is a Git submodule pinned to an exact revision. Shared engine
changes belong in fx; Rust ergonomics, transport attachment, and distribution
belong here.

## The name

- **IN + FX**: the fx engine, inside your application. The name keeps fx in plain sight.
- **infix**: in linguistics, an affix inserted inside a word. INFX inserts an
  agent inside a host program rather than running beside it.
- **X**: the open end. Any application, any host, any boundary the agent needs
  to reach.

## Renamed from Harnel

INFX was first published as `harnel` 0.1.0. The API is unchanged; only names
moved:

| Before | After |
| --- | --- |
| `harnel`, `harnel-sys`, `harnel-native-*` crates | `infx`, `infx-sys`, `infx-native-*` |
| `use harnel::...` | `use infx::...` |
| `harnel` CLI | `infx` CLI |
| `HARNEL_OFFLINE`, `HARNEL_FX_SOURCE`, `HARNEL_FX_LIB_DIR` | `INFX_OFFLINE`, `INFX_FX_SOURCE`, `INFX_FX_LIB_DIR` |
| `_meta.harnel` in the ACP `initialize` result | `_meta.infx` |
| Example variables such as `HARNEL_MODEL` and `HARNEL_STATE_DIR` | `INFX_MODEL`, `INFX_STATE_DIR` |
| Notebook profile directory `.harnel-state` | `.infx-state` |

Profiles you pass with `state_dir` hold fx state under `<state_dir>/.fx/` and
need no migration. The notebook default changed to `.infx-state`: to resume
an existing notebook profile, set `INFX_STATE_DIR` to its previous
`.harnel-state` directory, or move that directory to `.infx-state`.

The engine uses `_infx/tool/call` for private host tool callbacks. The method
stays inside the embedding host and is rejected on external ACP connections;
applications do not need a protocol adapter.

## Status and requirements

INFX 0.2.0 links fx v0.0.23. It adds code mode and an ACP listener that
requires a token, alongside the native runtime integration, Rust SDK, ACP
transports, and runnable examples. The API is early and may change in future
0.x releases. Use `infx = "0.2.0"` in a Rust application, or install the CLI
with `cargo install infx --locked`.

Upgrading from 0.1 breaks four things. A client that connects to an ACP
listener must first send the listener's token (see
[ACP and SDK share live state](#acp-and-sdk-share-live-state)), and
`acp::bridge_stdio` takes that token as a second argument. `infx acp --connect`
sends it from `--token-file` or `INFX_ACP_TOKEN`, and now refuses the harness
options, such as `--stdio` or `--workspace`, which 0.1 ignored there; remove
them from a client's command line. `infx::Error` gains a variant and is now
`#[non_exhaustive]`, so a `match` on it needs a `_` arm.

Some behaviors change as well. Commands the agent runs now get `fxtool` by
default; turn code mode off with `Builder::code_mode(false)` or
`infx --no-code-mode`. fx v0.0.23 saves new sessions in its v2 store
(`.fx/sessions/v2/`); sessions saved by 0.1 are still listed and loaded. A
prompt sent while another turn runs fails with the new `Error::TurnActive`
rather than `Error::Busy`, which now means only that too many requests wait.
fx's `$/cancel_request` for one of its requests to the host now ends that
request's handler future instead of arriving as an `Event`.

Default builds require Rust 1.85 or newer and the platform linker. They use
precompiled static libraries from **fx v0.0.23**, selected by Cargo's target.
No Zig compiler, fx executable, or build-time download script is needed by a
packaged dependency. Cargo downloads and caches the platform crate along with
ordinary dependencies; after dependencies are prepared, builds can run offline.

Supported release targets are Linux GNU on x86_64/aarch64 (glibc 2.28 or newer),
macOS on x86_64/aarch64 (macOS 13 or newer), and Windows x86_64 MSVC (Windows 10
or newer, dynamic MSVC CRT). Windows requires the normal Rust MSVC linker and
Windows SDK. Libraries use baseline CPUs and stripped ReleaseSafe code.
Running an application requires neither Zig nor a separate agent service.

The native release lock records the fx revision, ABI, and archive/library
checksums. Platform crates contain the original release library, C header,
manifest, and license notices. Build scripts validate the target, ABI, revision,
and checksums before linking. The release library is embedded in the final
application; it is not loaded from a separately installed fx service.

Source builds are an explicit option. They compile the submodule in a checkout,
or the bundled source in a packaged crate. They use Zig **0.17.1**, automatically
obtaining the pinned, checksum-verified compiler when it is not already
available. Downloads and compiler files stay in Cargo's build output directory.
Set `ZIG` to use an existing compiler, or `INFX_OFFLINE` (to any value, even
`0`) to prohibit compiler downloads. Python 3 is used only for repository preparation and verification.

On Windows, use PowerShell or a developer terminal, and use `python` in place
of `python3` in the repository commands below. Git Bash is recommended for
the native shell tools; fx also discovers installed PowerShell and cmd shells.
The CLI accepts both Ctrl-C and Ctrl-Break for graceful shutdown; a second
one while it shuts down ends it at once.

The SQLite comparison describes the product direction: explicit ownership, an
embedded deployment model, and a small integration surface. It is not a claim
of SQLite-equivalent binary size, storage guarantees, or maturity. Further size
optimization remains part of the product direction.

## Build and try it

```sh
git clone https://github.com/acking-you/infx.git
cd infx
python3 scripts/prepare-native.py
cargo build --release
cargo run --bin infx -- --help
```

For an existing checkout, run `python3 scripts/prepare-native.py` after updating
to a different native release. Default builds do not need the fx submodule.

```sh
export MY_MODEL_KEY='your-key'
cargo run --bin infx -- run "Explain this workspace" \
  --workspace . \
  --model openai/gpt-5 \
  --base-url https://your-provider.example/v1 \
  --api-key-env MY_MODEL_KEY
```

BYOK currently uses the OpenAI Responses protocol. An endpoint that implements
only Chat Completions is not sufficient. Select a model actually offered by
your provider.

## Runnable examples

The [examples guide](crates/infx/examples/README.md) includes setup, expected
behavior, lifecycle details, and PowerShell instructions for seven applications:

| Application | Demonstrates |
| --- | --- |
| [Basic embedding](crates/infx/examples/embed.rs) | Collect an answer with a small SDK integration |
| [Streaming](crates/infx/examples/stream.rs) | Incremental text, final event draining, Ctrl-C cancellation |
| [Custom Rust tool](crates/infx/examples/custom_tool.rs) | Validated application inventory lookup inside the native loop |
| [Saved sessions](crates/infx/examples/sessions.rs) | Resume a conversation in another process |
| [Provider control](crates/infx/examples/provider.rs) | Persist BYOK configuration and share it between SDK handles |
| [Device authorization](crates/infx/examples/oauth.rs) | Codex/Grok login from another device, expiration and cancellation |
| [ACP service](crates/infx/examples/acp.rs) | SDK-owned session shared over stdio and a listener |

For a complete application, try [INFX Notebook](examples/notebook/README.md).
It depends on the crates.io version, reads real Markdown notes through a Rust
tool, streams cited answers, and restores conversations after a process restart.

## ACP and SDK share live state

```rust,no_run
# async fn example(harness: infx::Harness) -> infx::Result<()> {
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
# }
```

```sh
# ACP over stdin/stdout
infx acp --stdio --workspace . --state-dir ./agent-state

# A listener, or stdio and a listener attached to the same engine.
# The listener writes its token to ./agent-state/acp-7788.token.
infx acp --listen 127.0.0.1:7788 --workspace . --state-dir ./agent-state
infx acp --stdio --listen 127.0.0.1:7788 --workspace . --state-dir ./agent-state

# Connect a stdio-only ACP client to the existing listener
infx acp --connect 127.0.0.1:7788 --token-file ./agent-state/acp-7788.token
```

These installed-binary commands correspond to `cargo run --bin infx -- ...`
when developing from source. Diagnostics go to stderr; ACP stdout contains only
protocol messages.

The listener is INFX's loopback TCP transport for newline-delimited ACP
JSON-RPC. It grants access to the entire harness, tool execution included, so
every connection must first prove it holds the listener's token. Public binds
are rejected. Network framing is an INFX transport extension, not a claim that
every ACP client supports TCP natively.

Each listener draws a new random token. `--listen` writes it to `--token-file`,
by default `acp-<PORT>.token` in the state directory. On Unix only the current
user can read it; on Windows it takes its folder's permissions, so keep that
folder private. When the listener stops on Ctrl-C (or, on Unix, SIGTERM), it
removes the file unless another listener has since written its own token
there. `infx acp --connect` reads the token from `--token-file` or
`INFX_ACP_TOKEN` and takes no other option, since the listener's harness has
its own. A client that connects directly sends this line first, within 3
seconds:

```json
{"jsonrpc":"2.0","method":"infx/authenticate","params":{"token":"<token>"}}
```

A wrong first line, or one longer than 1 KiB, gets one JSON-RPC error with a
`null` ID before the connection closes; so does a client that authenticates
while 32 connections are already served. `infx acp --connect` then exits with
an error. A connection that does not finish its first line in time is closed
without a reply. At most 64 connections at a time wait for their token or are
being refused; past that, the one held longest is closed (a refusal for being
busy counts from when it is refused), so idle connections cannot lock out a
client that holds the token, though a local process that floods the port can.
A failed accept, such as running out of file descriptors, does not stop the
listener.

Each attachment initializes independently and owns its request IDs. Replies
return to their caller; public events are broadcast. Permission requests go to
the client that started the turn, or the SDK's configured `ClientHandler`.
When a client ends its input, as `echo ... | infx acp` does, INFX answers the
requests it already sent, then closes; permission prompts to that client fail.
A TCP client that exits ends its input the same way, so its turn runs until it
finishes or a reply fails to send. A broken connection cancels that client's
prompts. A frame that is not JSON-RPC 2.0, a request ID that is not a string
or a signed 64-bit integer, or a private `_infx/` method ends that client's
attachment and cancels its prompts.
Either way the engine, provider setup, and saved session remain.
`infx acp --connect` fails if the listener closes before its input ends or with
requests unanswered.

One harness has **one loaded session and one active root turn**. Creating or
loading a session changes that shared selection for every attachment. Use
separate harnesses with separate state directories for independent concurrent
root sessions. Concurrent native subagents remain part of the fx runtime.

## Providers and authentication

```rust,no_run
# async fn example(harness: infx::Harness) -> infx::Result<()> {
use infx::Provider;

// Validate, persist, and activate a BYOK URL/key pair.
harness.configure_provider("https://your-provider.example/v1", "your-key").await?;

// Both Codex and Grok default to device-code authorization.
let login = harness.login(Provider::Codex).await?;
println!("Open {} and enter {}", login["verificationUri"], login["userCode"]);

// The user can authorize from a browser on another device.
let status = harness.login_status().await?;
if status["state"] == "succeeded" {
    harness.switch_provider(Provider::Codex).await?;
}
# Ok(())
# }
```

Device authorization works on remote hosts without a local browser or callback
listener. `login` waits for the initial device-code request, then returns a
snapshot containing `verificationUri`, `userCode`, `authorizationUrl` (which may
include the code), and `expiresIn` seconds. Check `state` for a preparation
failure before displaying these fields. The native runtime polls for approval,
validates the account, and saves credentials in the instance profile.

ACP `fx/provider/login/start` also defaults to `"method":"device_code"`. It
returns immediately, possibly with `"state":"preparing"`; poll
`fx/provider/login/status` to obtain the code and observe completion. SDK and
ACP callers share the same login job, including cancellation. The private
device credential is never part of these snapshots. Final status remains
observable after completion.

To use a browser callback explicitly, call
`login_with_method(provider, infx::LoginMethod::Browser)` or pass
`"method":"browser"` over ACP. Grok's browser flow additionally accepts a
manual callback code when `acceptsManualCode` is true. This is separate from
entering a device code on the provider website. The application controls
browser opening and display; the library never takes over its UI.

Other controls include `cancel_login`, `submit_login_code`, `provider_status`,
`provider_usage`, `refresh_credentials`, and `logout`. Refresh activates the
refreshed subscription provider. Logout removes its persisted credentials and
clears the active binding when applicable. Configured BYOK credentials survive
temporary provider switches. A pair saved by `configure_provider` also wins over
the builder's `api_key` and `base_url` on later runs with the same state
directory, until `logout(Provider::Gateway)` removes it.

`import_cli_credentials` and `credential_import_status` expose fx's existing
Codex/Grok CLI import flow. Imports use the instance profile and explicit
environment entries, rather than silently reading the application's default
credential directories.

## Add application tools

Implement `Tool::spec` and `Tool::execute`, then register the tool on the builder:

```rust,no_run
use infx::{json, Result, tool::{BoxFuture, Tool, ToolCall, ToolOutput, ToolSpec}};

struct Inventory;
impl Tool for Inventory {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "inventory".into(),
            description: "Read the current inventory count".into(),
            parameters: json!({"type":"object","properties":{},"additionalProperties":false}),
            read_only: true,
        }
    }

    fn execute(&self, _call: ToolCall) -> BoxFuture<'_, Result<ToolOutput>> {
        Box::pin(async { Ok(ToolOutput::text("7 items available")) })
    }
}
```

Use `.tool(Inventory)` before `.build()`. Tools execute inside the native root
turn and pass through fx's existing admission policy. Native subagents currently
retain fx's built-in tool set. Mutable tools default to
requiring approval; the default SDK handler declines unresolved permission
requests. Configure `ClientHandler` to integrate application approvals. Use
`.native_tools(false)` to expose only application tools.

Code mode is on by default on Linux, macOS, and Windows: every command the
agent runs with `exec_command` finds `fxtool` on its `PATH` and can call the agent's
tools from bash, application tools included, for example
`fxtool lookup_inventory '{"sku":"demo"}' | jq .count`. The result goes to the
command's standard output, so a large result can go to a file or a filter
before the model reads it. Each call passes the same admission policy as a
direct call. `fxtool list` and `fxtool help <tool>` describe the tools. Use
`.code_mode(false)`, `Harness::code_mode(false)` or `infx --no-code-mode` to
turn it off; left unset, the state directory's `code_mode` setting decides.
Code mode needs `exec_command`, so it does not apply with `.native_tools(false)`.
On Windows, fx runs commands in Git Bash, which rewrites arguments that look
like paths; pass a tool's arguments on standard input there
(`echo '{"sku":"demo"}' | fxtool lookup_inventory -`). One process runs one fx
tool bridge for all its harnesses, and on Linux and macOS the bridge normally
uses the `fxtool` in the cache folder of the harness whose command first
started it, for as long as that folder exists: `$XDG_CACHE_HOME/fx` when that
is an absolute path, otherwise a folder in that harness's state directory. A
process that runs several harnesses with
temporary state directories should set `XDG_CACHE_HOME`, in its own
environment or with `.env(...)`, so commands do not lose `fxtool` when the
harness that started the bridge shuts down.

Tools must validate their own arguments. A JSON schema describes model input
but does not replace application validation. Cancelling a turn drops outstanding
host futures. Host callbacks must not detach untracked work or block the Tokio
executor. Built-in executor names cannot be replaced by application tools.

## Native build options

Applications depend on `infx`; the five platform crates are internal
implementation details. A repository checkout needs
`python3 scripts/prepare-native.py` once to stage the pinned release asset.
Use `--target <rust-target>` when preparing a different compilation target.
This preparation step belongs to repository development and package assembly;
it is not required by consumers of the assembled crates.

To build the pinned fx source instead:

```sh
git submodule update --init --recursive
cargo build --no-default-features --features build-from-source
```

The source feature takes precedence if Cargo feature unification also enables
`prebuilt`; disable default features to avoid fetching the platform package.
A source build checks that `vendor/fx` (or a package's bundled source) is the
commit that `crates/infx-sys/native-release.json` pins. `INFX_FX_SOURCE`, an
absolute path, selects any other fx source checkout, such as unreleased engine
work.
`INFX_FX_LIB_DIR` selects an explicit developer-owned static library directory;
use `--no-default-features` with this override to avoid the prebuilt dependency.
Its target and C ABI must match the SDK. A library built for another target or
CRT is not interchangeable, even when its exported C symbols have the same names.

## Control surface and boundaries

| Capability | Rust interface |
| --- | --- |
| Create, load, list, close, delete sessions | `session`, `load_session`, `list_sessions`, `Session::close/remove` |
| Attach to an ACP-created session | `session_handle` |
| Text, images, resources | `Session::ask/prompt/prompt_content` |
| Turn observation, steering, cancellation | `Session::status/steer/cancel` |
| Compaction | `Session::compact` |
| Model, reasoning effort, mode and session options | `Session::set_option/set_mode` |
| Provider, BYOK, OAuth, usage | Provider methods above |
| Tool projection | `bash_first`, `code_mode`, `Builder::native_tools/code_mode/tool` |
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

Queues and frames are bounded. A slow event consumer receives `Error::Lagged`;
an ACP attachment that falls behind disconnects. Control calls time out after
60 seconds, host callbacks after five minutes. Dropping a prompt future cancels
its turn; other submitted controls may already have committed. Explicit
`shutdown` cancels work and waits for native cleanup. Final handle destruction
joins native workers before freeing state.

## Development and verification

```sh
cargo fmt --all --check
cargo fmt --manifest-path examples/notebook/Cargo.toml --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --all-targets --locked
cargo doc --workspace --no-deps --locked
cargo build --examples --locked
python3 scripts/smoke-examples.py --examples target/debug/examples
```

Integration tests use the actual native library and local protocol fixtures.
They cover model streaming, independent credentials, Rust tools, native shell
execution, shared ACP/SDK sessions, cancellation, BYOK persistence, and Codex/Grok
OAuth. The CI matrix runs the released native libraries on Linux and macOS for both
supported architectures, and on Windows x86_64 MSVC, without installing Zig or
checking out fx. Every runner executes the same SDK integration tests and CLI
workflow and runnable examples. Separate Linux and Windows jobs verify automatic compiler provisioning
and source builds. Linux x86_64 and Windows check the minimum Rust version.
Every push runs CI. On a branch other than `main` it runs only the jobs the
change needs (`scripts/ci_scope.py`): a change under `docs/` runs nothing, a
Rust change runs the native matrix and the package check, and the slower source
builds run only when `vendor/fx`, `crates/infx-sys`, a crate's `Cargo.toml` or
a script they use (`scripts/smoke-*.py`, `pin-zig.py`, `bundle-native.py`)
changes. A push to `main`, a manual
run and a change to CI or to `Cargo.toml`/`Cargo.lock` run everything. Changes
are counted from the branch's last passing run; `main`'s tip or a pull
request's base is used only if CI passed on that commit, else everything runs.
The fx feature branch also runs its own Full CI and packaged C ABI smoke tests.

Release preparation and package verification:

```sh
python3 scripts/prepare-native.py --all
python3 scripts/bundle-native.py
python3 scripts/verify-packages.py
```

The verifier assembles all seven `.crate` files, checks package builds through a
local registry substitute, and runs an ordinary consumer and the packaged CLI
offline with Zig disabled. It writes the verified artifacts to
`target/verified-packages`. No command above publishes a crate. Publish the five
platform crates before `infx-sys`, then `infx`, only after release verification.
After publishing, run `python3 scripts/verify-registry.py` to build and exercise
a notebook copy with a fresh Cargo cache and actual crates.io dependencies.
The manually dispatched **Published crate verification** workflow repeats this
on all five release targets. No registry credentials are needed for that check.

To update the engine release, update `crates/infx-sys/native-release.json` with
the release tag and its exact revision, advance `vendor/fx` to that revision,
and run `python3 scripts/prepare-native.py --all --record`. Review the resulting
checksums and repeat package and platform CI before publication.

The workspace separates the safe SDK (`crates/infx`), native ownership/build
boundary (`crates/infx-sys`), and the independently versioned engine
(`vendor/fx`). Read [AGENTS.md](AGENTS.md) before contributing. Engine commits
must be published before the parent repository advances its submodule pointer.

## License

Apache-2.0. The bundled fx source retains its own copyright and license notices.

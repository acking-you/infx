# ACP: share a live harness

INFX speaks the [Agent Client Protocol](https://agentclientprotocol.com) (ACP)
over stdio and over a loopback TCP listener. Every attachment drives the same
engine and session as the Rust SDK, so ACP clients and your own code can watch
and steer one live turn together.

## From Rust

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

## From the CLI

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

## The listener and its token

The listener is INFX's loopback TCP transport for newline-delimited ACP
JSON-RPC. It grants access to the entire harness, tool execution included, so
every connection must first prove it holds the listener's token. Public binds
are rejected. Network framing is an INFX transport extension, not a claim that
every ACP client supports TCP natively.

Each listener draws a new random token. `--listen` writes it to `--token-file`,
by default `acp-<PORT>.token` in the state directory. On Unix only the current
user can read it; on Windows it takes its folder's permissions, so keep that
folder private. Without `--state-dir` that is a temporary directory; the CLI
prints the file's path on stderr. When `infx acp --listen` stops on Ctrl-C
(or another shutdown signal; see [the `infx` command](cli.md)), it removes the
file unless another listener has since written its own token there. An SDK
listener removes its file only when you call `remove_token_file`. `infx acp --connect` reads the token from `--token-file` or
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

## Attachments share one runtime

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

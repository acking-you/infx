# The `infx` command

The `infx` binary runs the same embedded engine as the SDK. Use it to try a
model from a terminal, or to serve ACP to an editor or another client.

```sh
cargo install infx --locked
```

From a checkout, `cargo run --bin infx -- <ARGS>` runs the same commands.

## Commands

```text
infx run <PROMPT> [OPTIONS]                          One prompt; the answer goes to stdout
infx acp [OPTIONS]                                   Serve ACP on stdio, a listener, or both
infx acp --connect <ADDRESS> [--token-file <PATH>]   Bridge stdio to an existing listener
```

```sh
export MY_MODEL_KEY='your-key'
infx run "Explain this workspace" \
  --workspace . \
  --model openai/gpt-5 \
  --base-url https://your-provider.example/v1 \
  --api-key-env MY_MODEL_KEY
```

## Options

| Option | Meaning |
| --- | --- |
| `--workspace <PATH>` | Working directory (default: current directory) |
| `--state-dir <PATH>` | Persistent profile directory (default: temporary) |
| `--model <MODEL>` | Provider model ID |
| `--provider <PROVIDER>` | `gateway` (bring your own key, the default), `codex`, or `grok` |
| `--base-url <URL>` | Responses-compatible provider base URL |
| `--api-key-env <NAME>` | Read the API key from the named environment variable |
| `--no-native-tools` | Disable built-in tools |
| `--no-code-mode` | Commands get no `fxtool` to call the agent's tools |
| `--stdio` | `acp` only: serve ACP on stdin/stdout (default without `--listen`) |
| `--listen <ADDRESS>` | `acp` only: also serve ACP over loopback TCP |
| `--connect <ADDRESS>` | `acp` only: bridge stdio to an existing listener |
| `--token-file <PATH>` | `acp` only. Listener token: written by `--listen` (default: `<state-dir>/acp-<PORT>.token`), read by `--connect` (default: the `INFX_ACP_TOKEN` variable) |
| `--help`, `-h` | Print help |
| `--version` | Print the version and the native fx revision |

The CLI has no sign-in command. Sign in to Codex or Grok through the SDK or an
ACP client with the same `--state-dir` (see [providers](providers.md)), then
pass `--provider codex` or `--provider grok`.

`infx acp --connect` takes only `--token-file`, since the listener's harness
has its own options. Diagnostics go to stderr; in ACP mode stdout contains only
protocol messages. [ACP](acp.md) covers the listener, its token, and how
attachments share one session.

Ctrl-C shuts the CLI down gracefully, as do SIGTERM on Unix, and Ctrl-Break, a
closed console window, or system shutdown on Windows; a second signal while it
shuts down ends it at once.

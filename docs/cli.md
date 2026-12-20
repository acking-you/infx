# The `infx` command

The `infx` binary runs the same embedded engine as the SDK. Use it to try a
model from a terminal, to run one prompt from a script, or to serve ACP to an
editor or another client.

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

A `<PROMPT>` of `-` reads the prompt from standard input, to its end, before
the engine starts. The input must be UTF-8 and at most 8 MiB; white space
around it is dropped, and an empty prompt is an error. The limit that applies
in the end is fx's: the prompt, escaped as JSON inside its request, must fit
one 8 MiB ACP frame.

```sh
git diff | infx run - --workspace . --model openai/gpt-5 \
  --base-url https://your-provider.example/v1 --api-key-env MY_MODEL_KEY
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
| `--permission-mode <MODE>` | `ask`, `auto`, or `full-access` (default: the mode saved in the state directory, `auto` until one is saved) |
| `--env <NAME=VALUE>` | Set a variable for the engine and the commands it starts; repeatable, and a later one of the same name wins. A name with a provider prefix, such as `FX_` or `OPENAI_`, goes to the engine only. Not for secrets |
| `--no-native-tools` | Disable built-in tools |
| `--no-code-mode` | Commands get no `fxtool` to call the agent's tools |
| `--output <FORMAT>` | `run` only: `text` (the default) or `json` |
| `--timeout <SECONDS>` | `run` only: cancel the turn after this many seconds, from 1 to 31536000 (365 days) |
| `--stdio` | `acp` only: serve ACP on stdin/stdout (default without `--listen`) |
| `--listen <ADDRESS>` | `acp` only: also serve ACP over loopback TCP |
| `--connect <ADDRESS>` | `acp` only: bridge stdio to an existing listener |
| `--token-file <PATH>` | `acp` only. Listener token: written by `--listen` (default: `<state-dir>/acp-<PORT>.token`), read by `--connect` (default: the `INFX_ACP_TOKEN` variable) |
| `--help`, `-h` | Print help |
| `--version` | Print the version and the native fx revision |

The CLI has no sign-in command. Sign in to Codex or Grok through the SDK or an
ACP client with the same `--state-dir` (see [providers](providers.md)), then
pass `--provider codex` or `--provider grok`. Without `--model`, the CLI starts
the engine on the default provider and then switches to the subscription. fx
then picks a model from the provider's model list, the one saved for that
provider in the state directory if there is one. The switch needs a sign-in
saved in `--state-dir` and the provider's model list, so the CLI fails at the
start without them.

`infx acp --connect` takes only `--token-file`, since the listener's harness
has its own options. Diagnostics go to stderr; in ACP mode stdout contains only
protocol messages. [ACP](acp.md) covers the listener, its token, and how
attachments share one session.

### Permission mode

`--permission-mode` sets the mode every session of this run starts in. It is
never saved: the next run without the option starts in the state directory's
saved mode again.

- `auto`, fx's default, reviews an action with a model request of its own.
- `ask` sends every approval to the client. `infx run` has nobody to ask, so
  it declines each one, and the agent can do only what needs no approval.
  With `infx acp`, the ACP client answers.
- `full-access` runs every action without a review and without asking. With
  `infx acp --listen`, every client that holds the token then runs actions
  unchecked.

### Engine variables

`--env NAME=VALUE` sets a variable in the engine's own environment, which fx
reads and gives to the commands it starts; the CLI's own environment and the
shell are unchanged. The value is split from the name at the first `=`, so it
may be empty and may hold more `=`. Arguments are visible to other local users
in the process list, so do not pass secrets this way; `--api-key-env` exists
to keep the key off the command line.

The commands the agent runs inherit the CLI's environment, `HOME` included,
without the variables that have a provider prefix (`FX_`, `OPENAI_`, `GROK_`,
`CODEX_`, `AI_GATEWAY_`, `VERCEL_`, `GEMINI_`, `GOOGLE_`, `XAI_`,
`OPENROUTER_`); an `--env` variable with such a prefix reaches fx only. The
key, the base URL, and the state directory never reach a command, and the CLI
gives commands an empty value for the variable `--api-key-env` names.

`--base-url` takes an `https` URL, or an `http` URL for `localhost`,
`127.0.0.1`, or `[::1]`. The CLI fails at the start with any other, and the
message names the rule.

## Output

`infx run` writes the turn to stdout and diagnostics to stderr.

With `--output text`, stdout holds the text of the turn's agent messages as it
streams, then one line break. A turn can hold several messages, such as the
text before a tool call and the text after it; they come one blank line apart.
Stderr stays empty when the turn ends normally. Otherwise it holds one line
for each of these that applies, or `infx: <MESSAGE>` for a failure:

```text
infx: the turn ended with stop reason <REASON>
infx: missed <N> events; the output may be incomplete
infx: timed out after <N> s
infx: interrupted
```

With `--output json`, stdout is JSON Lines: one JSON object on each line.
Fields may be added in later releases; none is removed or renamed.

| Line | Fields |
| --- | --- |
| `{"type":"event", ...}` | `sequence`, `method`, and `params` of every harness event, as [`infx::Event`](sdk.md#answers-and-streaming) holds them. `session/update` events carry fx's ACP updates unchanged |
| `{"type":"lagged","missed":N}` | The CLI fell behind and `N` events before the next line are missing |
| `{"type":"result", ...}` | The closing line of a turn fx answered: `sessionId`; `text`, the joined message text, or `null` once it would pass 8 MiB; `turn`, fx's reply with its `stopReason`; `missedEvents`, the sum of the gaps |
| `{"type":"error", ...}` | The closing line of a run whose prompt got no reply: `message`, and `rpc` (`code`, `message`, and `data` when fx sent it) for a JSON-RPC error |

Once the command line is accepted, stdout ends with exactly one closing line,
a `result` or an `error`. A run stopped before fx answered ends with an
`error` line whose message is `timed out after <N> s` or `interrupted`.
Diagnostics, such as a shutdown that fails after the closing line, go to
stderr only. No closing line can be written to a stdout that was closed.

Stderr still gets `infx: <MESSAGE>` for a failure, a timeout, and a signal.
The stop reason and the missed events are in the JSON lines, so their stderr
lines are left out.

```sh
infx run "List the TODO comments" --output json --timeout 300 ... \
  | jq -r 'select(.type == "result") | .text'
```

Events are queued for the CLI, 512 at a time. If stdout is read so slowly
that the queue overflows, the oldest events are lost, not the run: the turn
goes on, the exit status does not change, and the gap is reported as above.
A reader that stops reading stdout altogether blocks the CLI in its write; no
signal and no timeout is handled until the write returns.

## Exit status

| Status | Meaning |
| --- | --- |
| 0 | The turn ended with stop reason `end_turn`, even if a cancel was already sent; help or the version was printed; `infx acp` ended normally |
| 1 | A failure after the command line was accepted; a turn that ended `refusal`, `cancelled` without a signal or timeout, or with any stop reason not listed here; a shutdown that failed |
| 2 | The command line is wrong. Nothing is written to stdout |
| 3 | The turn ended `max_tokens` or `max_turn_requests` |
| 124 | `--timeout` passed and the turn did not end `end_turn`, or the run was stopped before fx answered |
| 130 | A signal came, under the same conditions |

Status 0 means the turn ended normally, not that the task succeeded: fx also
answers `end_turn` for a turn that failed, for example on a model error, when
it keeps that turn in the session. Read the text, or the events, to judge the
work. `refusal` is fx's stop reason for a failed or paused turn that it did
not keep, not only for a model's refusal.

## Signals and timeouts

Ctrl-C stops the CLI, as do SIGTERM on Unix, and Ctrl-Break, a closed console
window, or system shutdown on Windows. `--timeout` stops `infx run` the same
way once its seconds, counted from the accepted command line, have passed.

A stop does not end `infx run` at once. The CLI cancels the turn and waits up
to 10 seconds for fx's answer, prints the result, and shuts the engine down,
which may take up to 10 seconds more; then it exits with 124 or 130. A stop
while the engine starts waits up to 10 seconds for the start to end and the
engine to shut down. A second signal during any of these waits ends the CLI at
once. A supervisor that kills the process sooner gets no closing line.

The shutdown is part of the run. If it fails, or a stop cuts it short, the CLI
says so on stderr, and a run that would have exited with 0 exits with 1, or
with the stop's 124 or 130. Any other status stands.

`infx acp` shuts down on the first signal and exits with 0. Its shutdown has
the same 10 seconds; a shutdown that fails exits with 1, and one that a second
signal or the 10 seconds cut short exits with 130. The listener's token file is
removed in each case.

Windows ends a process a few seconds after its console window is closed, which
is sooner than these waits, so the result may not be printed there.

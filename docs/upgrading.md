# Upgrading

## From 0.3.0 to 0.3.1

INFX 0.3.1 links fx v0.0.25. Nothing in the Rust API breaks.

```toml
[dependencies]
infx = "0.3.1"
```

### Behavior changes

- A model request that keeps failing for a reason that is not its fault, such
  as a provider outage, a refused connection, or HTTP 503, now ends its turn
  within five minutes of its first such failure; 0.3.0 resent it until the
  turn was cancelled. An HTTP error then ends the turn with stop reason
  `refusal` and the error as the agent's text; a connection or stream
  failure, or a server error inside the stream, makes `prompt` return
  `Error::Rpc`. See [failing model requests](sdk.md#failing-model-requests).
- With the `gateway` provider in the `auto` permission mode, the safety review
  of a command now asks for the model `FX_REVIEW_MODEL` names, when it is set
  through `Builder::env` or `--env`; 0.3.0 always asked the session's model.
  If the endpoint refuses that model, the review fails and the command needs
  an approval. See [commands the agent runs](tools-and-code-mode.md#commands-the-agent-runs).

### Additions

- **Retry budget.** `Builder::retry_budget(Duration)` sets how long fx resends
  a failing model request; `Duration::ZERO` resends nothing, and a budget over
  a day fails at `build`.

## From 0.2 to 0.3

INFX 0.3.0 links fx v0.0.24. It makes `infx run` usable from a script, keeps
the harness's credentials and state directory from the commands the agent
runs, and makes code mode something a model uses. The API is early and may
change in future 0.x releases.

```toml
[dependencies]
infx = "0.3.0"
```

### Breaking changes

1. **`Session::ask` keeps a turn's messages apart.** `Answer.text` now has one
   blank line between two agent messages of a turn, such as the text before a
   tool call and the text after it. 0.2 glued them together, as fx sends them
   with no line break in between. Code that parsed the glued text sees the
   blank line. `infx run` prints the same text.
2. **`infx run` exit statuses.** A wrong command line exits with 2, not 1. A
   turn that did not end with stop reason `end_turn` no longer exits with 0:
   it exits with 3 for `max_tokens` and `max_turn_requests` and with 1
   otherwise. A run stopped by a signal exits with 130, not 1. See
   [exit status](cli.md#exit-status).
3. **A signal no longer ends `infx run` at once.** The CLI cancels the turn,
   waits up to 10 seconds for fx's answer, prints the result, and shuts down,
   which may take 10 seconds more. A second signal ends it at once. A
   supervisor that kills the process sooner sees no result. The shutdown of
   `infx acp` after a signal now has the same 10 seconds.
4. **`infx run -` reads the prompt from standard input.** 0.2 sent the prompt
   `-`.
5. **`--provider codex` or `--provider grok` without `--model`** starts the
   engine on the default provider and then switches to the subscription. 0.2
   refused that command line with "no model is selected" unless a model was
   saved for the provider. The switch needs the saved sign-in and the
   provider's model list at the start, so a state directory that only has a
   saved model no longer starts the CLI this way. With `--model` the engine
   starts on the provider directly, as in 0.2.
6. **Commands keep the application's `HOME`.** A command the agent runs
   inherits the application's `HOME`; 0.2 set it to the state directory. `~`
   in a tool's path and the home directory the model is told follow it. For
   the old behavior, add `.env("HOME", state_dir)`.
7. **Commands get no credentials.** A command no longer gets the harness's
   API key and base URL, nor any variable with a provider prefix (`FX_`,
   `OPENAI_`, `GROK_`, `CODEX_`, `AI_GATEWAY_`, `VERCEL_`, `GEMINI_`,
   `GOOGLE_`, `XAI_`, `OPENROUTER_`), whether it comes from the application's
   environment or from `Builder::env`; only fx reads those. `infx` also gives
   commands an empty value for the variable `--api-key-env` names.
8. **A base URL fx will not use is refused.** `build` and
   `configure_provider` fail for a URL that is not `https`, or `http` on
   `localhost`, `127.0.0.1`, or `[::1]`, and the error names the rule. With
   such a URL, 0.2 built the harness and sent the key to `api.openai.com`.
9. **Commands have no input.** A command that the model starts without a
   terminal reads end-of-file from its standard input; 0.2 gave it a pipe that
   nothing closed, so a program that read its input held the turn until fx
   stopped waiting for it, 10 seconds by default.
10. **Command results changed shape.** The result the model gets for a
    command starts with `exit_code`, or `session_id` while the command runs,
    and a long output keeps its start and end around a marker that counts the
    omitted bytes. 0.2 kept only the start, which could hide the exit code.
    A client that parsed these results as text sees the new order.

### Behavior changes

- fx tells the model which `read_only: true` application tools a command can
  call with `fxtool`, and adds the command to a tool result that was too
  large to read whole or that makes a third step of direct calls to one tool;
  see [code mode](tools-and-code-mode.md#code-mode).
- A running command's `tool_call_update` events come at most every 100 ms.
  0.2 sent one for every chunk the command wrote, each with the whole output
  so far, which could overflow a subscriber's queue.
- `fxtool` prints its summary line on standard error for a command's first
  three results only. 0.2 printed one for every call, which could fill a
  loop's whole result.
- In the `auto` permission mode, fx no longer starts the application's own
  program a second time before it runs a routine command such as
  `git status`.
- In the `auto` permission mode, a command for which the model names a shell
  always goes to the safety review.
- `fxtool` now lives in the user's cache folder (`~/.cache/fx`,
  `~/Library/Caches/fx`, or `$XDG_CACHE_HOME/fx`), not in a harness's state
  directory, so a process with several temporary harnesses no longer needs
  `XDG_CACHE_HOME`.

### Additions

- **Permission mode.** `Builder::permission_mode(PermissionMode::...)` and
  `infx --permission-mode <ask|auto|full-access>` set the mode every session
  of a harness starts in, without saving it. `Builder::env("FX_PERMISSION_MODE", ...)`
  still works; the builder option wins over it.
- **`MessageText`** joins streamed `agent_message_chunk` text the way `ask`
  does; the stream and chat examples print through it.
- **`infx run --output json`** writes every event and one closing `result` or
  `error` line as JSON Lines; see [output](cli.md#output).
- **`infx run --timeout <SECONDS>`** cancels the turn and exits with 124.
- **`infx --env <NAME=VALUE>`** sets a variable for the engine, as
  `Builder::env` does. It is not for secrets.
- A slow reader of `infx run` no longer ends the run: missed events are
  reported and the turn goes on.

## From 0.1 to 0.2

INFX 0.2.0 links fx v0.0.23. It adds code mode, and the ACP listener now
requires a token. The API is early and may change in future 0.x releases.

```toml
[dependencies]
infx = "0.2.0"
```

### Breaking changes

1. **Listener token.** A client that connects to an ACP listener must first
   send the listener's token; see [the listener and its token](acp.md#the-listener-and-its-token).
2. **`acp::bridge_stdio`** takes that token as a second argument.
3. **`infx acp --connect`** sends the token from `--token-file` or
   `INFX_ACP_TOKEN`, and now refuses the harness options, such as `--stdio` or
   `--workspace`, which 0.1 ignored there; remove them from a client's command
   line.
4. **`infx::Error`** gains a variant and is now `#[non_exhaustive]`, so a
   `match` on it needs a `_` arm.

### Behavior changes

- Commands the agent runs now get `fxtool` by default; turn
  [code mode](tools-and-code-mode.md#code-mode) off with
  `Builder::code_mode(false)` or `infx --no-code-mode`.
- fx v0.0.23 saves new sessions in its v2 store (`.fx/sessions/v2/`); sessions
  saved by 0.1 are still listed and loaded.
- A prompt sent while another turn runs fails with the new `Error::TurnActive`
  rather than `Error::Busy`, which now means only that too many requests wait.
- fx's `$/cancel_request` for one of its requests to the host now ends that
  request's handler future instead of arriving as an `Event`.

## From Harnel

INFX was first published as `harnel` 0.1.0. `infx` 0.1.0 has the same API;
only names moved. To go on to 0.2, follow *From 0.1 to 0.2* above.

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

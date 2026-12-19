# Upgrading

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


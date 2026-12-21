# Application tools and code mode

The agent works with fx's built-in tools (files, search, shell commands and
more) plus any tools your application registers in Rust. Code mode lets the
commands the agent runs call all of those tools from bash.

## Add an application tool

Implement `Tool::spec` and `Tool::execute`, then register the tool on the builder:

```rust,no_run
use infx::{json, Result, tool::{BoxFuture, Tool, ToolCall, ToolOutput, ToolSpec}};

struct Inventory;
impl Tool for Inventory {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "lookup_inventory".into(),
            description: "Read the available quantity of a product by SKU".into(),
            parameters: json!({"type":"object","properties":{"sku":{"type":"string"}},"required":["sku"],"additionalProperties":false}),
            read_only: true,
        }
    }

    fn execute(&self, call: ToolCall) -> BoxFuture<'_, Result<ToolOutput>> {
        Box::pin(async move {
            // The schema guides the model; the tool still validates its input.
            let Some(sku) = call.arguments["sku"].as_str() else {
                return Ok(ToolOutput::failure("sku must be a string"));
            };
            Ok(ToolOutput::text(json!({"sku":sku,"quantity":7}).to_string()))
        })
    }
}
```

Use `.tool(Inventory)` before `.build()`. Tools execute inside the native root
turn and pass through fx's existing admission policy. Native subagents currently
retain fx's built-in tool set. Mutable tools default to
requiring approval; the default SDK handler declines unresolved permission
requests. Configure `ClientHandler` to integrate application approvals. Use
`.native_tools(false)` to expose only application tools.

The permission mode decides how far fx asks. `.permission_mode(...)` on the
builder, or `infx --permission-mode`, sets the mode every session of the
harness starts in: `PermissionMode::Ask` sends every approval to the
`ClientHandler`, `PermissionMode::Auto` (fx's default) reviews an action with
a model request of its own, and `PermissionMode::FullAccess` runs every action
without a review and without asking. The builder option is never saved; left
unset, sessions start in the mode saved in the state directory.
`Session::set_mode` changes one session, and that mode is saved.

Tools must validate their own arguments. A JSON schema describes model input
but does not replace application validation. Cancelling a turn drops outstanding
host futures. Host callbacks must not detach untracked work or block the Tokio
executor. Built-in executor names cannot be replaced by application tools.

The [custom tool example](../crates/infx/examples/custom_tool.rs) runs a
complete inventory lookup against a real model.

## Commands the agent runs

With the built-in tools on, the agent runs shell commands in the workspace
through fx's `exec_command`.

- **Environment.** A command inherits the application's environment and
  `HOME`, without the harness's key, endpoint, and state directory; see
  [the SDK guide](sdk.md#build-a-harness).
- **No input.** A command has no input unless the model asks for a terminal:
  its standard input reads end-of-file. A program that reads its input, such
  as `cat` or `rg PATTERN` with no path, ends at once instead of waiting.
- **Result.** The model's result starts with the exit code, or with the
  session ID of a command that is still running, and holds at most 16 KiB of
  output. A longer output keeps its start and its end around a marker that
  counts the omitted bytes and says how to read them.
- **Updates.** While a command runs, its `tool_call_update` events carry new
  output at most every 100 ms, not once for every chunk the command writes.
- **Review.** In the `auto` permission mode, fx's safety review checks each
  command before it runs, which is one more model request for each command.
  `full-access` runs commands without it.
- **Review model.** With the `gateway` provider the review uses the session's
  model unless `FX_REVIEW_MODEL` names another model of the same endpoint,
  such as a faster one: `Builder::env("FX_REVIEW_MODEL", "...")`, or
  `--env FX_REVIEW_MODEL=...` for the CLI. If the endpoint refuses that model,
  the session's model does not stand in: the command runs only if an approval
  allows it, which the default `ClientHandler` and `infx run` decline.

fx never starts the application's own program a second time to run a command.

## Code mode

Code mode is on by default on Linux, macOS, and Windows: every command the
agent runs with `exec_command` finds `fxtool` on its `PATH` and can call the
agent's tools from bash, application tools included:

```sh
fxtool list                                   # the tools this agent can call
fxtool help lookup_inventory                  # how to call one tool
fxtool lookup_inventory '{"sku":"keyboard"}' | jq .quantity
```

The result goes to the command's standard output, so a large result can go to
a file or a filter before the model reads it. Each call passes the same
admission policy as a direct call. When its output is not a terminal, `fxtool`
also prints one line on standard error that describes the shape of what it
wrote, for a command's first three results; later calls of a loop print none.

fx tells the model about `fxtool` in its instructions. Where commands run in
Bash or Zsh, the instructions name up to eight of the application tools
declared `read_only: true`, with a filter and a loop that call them, because a
model that only reads about `fxtool` in general rarely uses it. fx also
repeats the command on a tool result where it pays:

- **A result too large to read whole.** A direct call returned a preview or a
  cut result, or the result was refused as over the limit. The hint gives
  `fxtool NAME '<same JSON arguments>' | jq '<filter>'`.
- **A third step of direct calls.** The model called one tool directly in
  three steps of a turn. The hint gives a loop that makes the remaining calls
  in one command.

A hint is one paragraph that starts with `Code mode:`, added to the text the
model receives; the tool's result itself is unchanged. Only a `read_only: true`
application tool gets one, since the hinted command runs the tool again
without asking. On fourteen application-tool tasks with a Grok model in the
`full-access` mode, the named instructions and the hints cut model requests by
about 85 percent, tokens by about 70 percent, and wall time by about half,
with every answer still correct.

In the `auto` mode a command that calls `fxtool` is reviewed like any other
command, while a direct call to a `read_only` tool is not. The same tasks
there used about 70 percent fewer requests and 57 percent fewer tokens, but
took as long as before, because each review is one more request to the
session's model. Code mode saves time in `auto` only where one command
replaces many direct calls.

Turn it off with `.code_mode(false)` on the builder, with
`harness.code_mode(false).await` for commands started after that call, or with
`infx --no-code-mode`. Left unset, the state directory's `code_mode` setting
decides.
Code mode needs `exec_command`, so it does not apply with `.native_tools(false)`.

On Windows, fx runs commands in Git Bash, which rewrites arguments that look
like paths; pass a tool's arguments on standard input there
(`echo '{"sku":"keyboard"}' | fxtool lookup_inventory -`).

One process runs one fx tool bridge for all its harnesses. On Linux and macOS
the bridge keeps `fxtool` in the user's cache folder: `$XDG_CACHE_HOME/fx`
when that is an absolute path, otherwise `~/.cache/fx` or
`~/Library/Caches/fx`. The folder does not belong to a harness, so a harness
that shuts down takes `fxtool` from no other.

MCP is intentionally unsupported in this fork of fx. To reach an MCP server or
any other service, register an application tool that calls it; code mode then
makes it callable from bash as well.

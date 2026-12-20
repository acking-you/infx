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
admission policy as a direct call.

Turn it off with `.code_mode(false)` on the builder, with
`harness.code_mode(false).await` for commands started after that call, or with
`infx --no-code-mode`. Left unset, the state directory's `code_mode` setting
decides.
Code mode needs `exec_command`, so it does not apply with `.native_tools(false)`.

On Windows, fx runs commands in Git Bash, which rewrites arguments that look
like paths; pass a tool's arguments on standard input there
(`echo '{"sku":"keyboard"}' | fxtool lookup_inventory -`).

One process runs one fx tool bridge for all its harnesses, and on Linux and
macOS the bridge normally uses the `fxtool` in the cache folder of the harness
whose command first started it, for as long as that folder exists:
`$XDG_CACHE_HOME/fx` when that is an absolute path, otherwise a folder in that
harness's state directory. A process that runs several harnesses with
temporary state directories should set `XDG_CACHE_HOME`, in its own
environment or with `.env(...)`, so commands do not lose `fxtool` when the
harness that started the bridge shuts down.

MCP is intentionally unsupported in this fork of fx. To reach an MCP server or
any other service, register an application tool that calls it; code mode then
makes it callable from bash as well.

# Design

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

The SQLite comparison describes the product direction: explicit ownership, an
embedded deployment model, and a small integration surface. It is not a claim
of SQLite-equivalent binary size, storage guarantees, or maturity. Further size
optimization remains part of the product direction.

## Architecture

```text
your process
 └── infx            safe Rust SDK, shared control, ACP stdio and listener
      └── infx-sys   native ABI declarations and build integration
           └── fx    agent loop, tools, providers, auth, compaction, sessions
                     (static library from an infx-native-* crate, or vendor/fx)

ACP clients ── stdio or loopback TCP ──▶ the same harness
```

- `crates/infx` owns safe Rust APIs, shared control, and ACP attachments.
- `crates/infx-sys` owns the native ABI declarations and build integration.
- `vendor/fx` is the engine, an independent Git submodule: the agent loop,
  tools, providers, authentication, compaction, and durable session semantics.
- `crates/infx-native-*` hold the target-specific release libraries. They do
  not compile fx or download artifacts in consumer builds.

SDK and ACP callers operate on the same session and turn owners. A connection
owns transport state, request IDs, capabilities, and subscriptions; it does not
own the lifetime of an embedded harness. [AGENTS.md](../AGENTS.md) lists the
rules contributors follow to keep these boundaries.

## The name

- **IN + FX**: the fx engine, inside your application. The name keeps fx in plain sight.
- **infix**: in linguistics, an affix inserted inside a word. INFX inserts an
  agent inside a host program rather than running beside it.
- **X**: the open end. Any application, any host, any boundary the agent needs
  to reach.


The [logo](brand.md) draws the same idea: an *i* and an *X* woven together,
the engine threaded through the host.

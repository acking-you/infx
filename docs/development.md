# Development and releases

Read [AGENTS.md](../AGENTS.md) before contributing. It sets the ownership
boundaries between the Rust crates and the fx engine, and the verification
each change needs.

## Check a change

```sh
python3 scripts/prepare-native.py
cargo fmt --all --check
cargo fmt --manifest-path examples/notebook/Cargo.toml --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --all-targets --locked
cargo doc --workspace --no-deps --locked
cargo build --examples --locked
python3 scripts/smoke-examples.py --examples target/debug/examples
```

## What the tests cover

Integration tests use the actual native library and local protocol fixtures.
They cover model streaming, independent credentials, Rust tools, native shell
execution, the permission mode, a turn's messages kept apart in `ask`, shared
ACP/SDK sessions, cancellation, BYOK persistence, and Codex/Grok OAuth.
`tests/commands.rs` covers what a command gets and gives back: the host's
home and no credentials, no input, the exit status and both ends of a long
output, and a bounded stream of output updates. `tests/code_mode.rs` covers
`fxtool` and the hints that point a model to it, and `tests/native.rs` the
refusal of a base URL fx will not use. `tests/retry_budget.rs` runs turns
against a gateway that answers HTTP 503, fails inside the stream, or refuses
connections, and checks where `Builder::retry_budget` ends them.
`tests/host_process.rs` is its own
host program (`harness = false`) and checks that the engine never starts it a
second time.
`tests/cli.rs` runs the `infx` binary: text and JSON output, the permission
mode, a prompt from standard input, and the exit statuses of a wrong command
line and a failed start; `tests/auth.rs` starts it on a subscription without a
model. Unit tests cover the decisions that need no engine: the joining of
message text, the command line, the exit status, and the output lines.
`scripts/smoke-cli.py` drives the binary as a process against a model that
holds its stream, for what needs process control: `--timeout`, a signal during
a turn, and a stop before the prompt arrives.

The CI matrix runs the released native libraries on Linux and macOS for both
supported architectures, and on Windows x86_64 MSVC, without installing Zig or
checking out fx. Every runner executes the same SDK integration tests and CLI
workflow and runnable examples. Separate Linux and Windows jobs verify automatic compiler provisioning
and source builds. Linux x86_64 and Windows check the minimum Rust version.

## What CI runs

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

## Prepare a release

```sh
python3 scripts/prepare-native.py --all
python3 scripts/bundle-native.py
python3 scripts/verify-packages.py --source-build
```

`bundle-native.py` copies into `infx-sys` the fx sources that `zig build libfx`
reads: the Zig files that the build's roots import, and the data files under
`src/`. The verifier assembles all seven `.crate` files, rejects one over
crates.io's 10 MiB package limit, checks package builds through a
local registry substitute, and runs an ordinary consumer and the packaged CLI
offline with Zig disabled. `--source-build` then builds the packaged `infx-sys`
from that bundle, which shows the bundle is complete. It writes the verified artifacts to
`target/verified-packages`. No command above publishes a crate. Publish the five
platform crates before `infx-sys`, then `infx`, only after release verification.
After publishing, run `python3 scripts/verify-registry.py` to build and exercise
a notebook copy with a fresh Cargo cache and actual crates.io dependencies.
The manually dispatched **Published crate verification** workflow repeats this
on all five release targets. No registry credentials are needed for that check.

## Update the engine

To update the engine release, update `crates/infx-sys/native-release.json` with
the release tag and its exact revision, advance `vendor/fx` to that revision,
and run `python3 scripts/prepare-native.py --all --record`. Review the resulting
checksums and repeat package and platform CI before publication.
Engine commits must be published before the parent repository advances its
submodule pointer.

The full release checklist, including publication order and registry
verification, is in [the INFX release record](infx-rename-followups.md#release-procedure).

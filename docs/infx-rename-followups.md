# INFX rename and publication

## Completed rename

- The GitHub repository is `acking-you/infx`. GitHub redirects the former
  `acking-you/harnel` URL. Existing clones can update their remote with
  `git remote set-url origin https://github.com/acking-you/infx.git`.
- Crates, directories, the CLI, environment variables, ACP metadata, scripts,
  CI, and public links use `infx`.
- fx sends private host tool callbacks as `_infx/tool/call`, which is blocked
  on external ACP connections. INFX 0.1.0 also accepted the former
  `_harnel/tool/call` from the fx v0.0.10 prebuilt libraries; the repository
  removed that compatibility when it moved to fx v0.0.11.
- The README and notebook guide explain how to keep using an existing
  `.harnel-state` profile with `INFX_STATE_DIR`.

The published 0.3.1 crates contain fx v0.0.25 (revision `3d0e622b`), which the
repository's release lock and submodule pin; see **INFX 0.3.1** below. The
0.3.0 crates contain fx v0.0.24 (revision `ef62dd98`), the 0.2.0 crates
fx v0.0.23 (revision `d68b2b61`), and the 0.1.0 crates fx v0.0.10.

## Publication

The seven `infx` 0.1.0 crates were published to crates.io on October 22, 2026,
with maintainer authorization, from revision `5f10bc2`. That revision pins the
fx submodule at `76e507a6` and the prebuilt fx v0.0.10 libraries at `8d7653db`.

- fx PR acking-you/fx#46 passed Full CI (run 39784091074) and was merged into
  `byok` before publication, so the gitlink references a published commit.
- Parent CI passed on all five targets for that exact revision, in prebuilt,
  source, and packaged-consumer jobs (run 39792712979). The macOS aarch64
  prebuilt job passed on its second attempt; see **fx v0.0.11 native release**.
- `verify-packages.py` passed on that revision before publication.
- After publication, `verify-registry.py` passed on aarch64 macOS with the
  Xcode 27 linker, and **Published crate verification** passed on all five
  targets (run 39799446446).

The README and notebook guide describe the released crates; the README
embedded in a published crate cannot change without another crate release.
The old `harnel` release remains available to existing users and is not
yanked. An optional later maintenance release can point its users to `infx`;
yanking it should be a separate maintainer decision.

## Release procedure

### 1. Verify the exact release revision

Publish the fx source commit before a parent gitlink references it. Require the
parent's CI to pass on Linux GNU and macOS (x86_64/aarch64) and Windows x86_64
MSVC, including both prebuilt and source build jobs and package verification.
The fx change has its own Full CI requirement.

Prepare and verify all payloads from that same parent revision:

```sh
git submodule update --init --recursive
python3 scripts/prepare-native.py --all
python3 scripts/bundle-native.py
python3 scripts/verify-packages.py --source-build
```

If `crates/infx-sys/native` already exists, remove only that ignored generated
bundle before running `bundle-native.py` again. The bundle must come from a
clean, committed submodule. It holds the fx sources that `zig build libfx`
reads, not all of fx: crates.io accepts a package of at most 10 MiB, and the
whole of fx v0.0.23's `src/` made `infx-sys` larger than that. The verifier
rejects a package over that limit. It writes seven checked `.crate` files
to `target/verified-packages` and exercises the SDK, CLI, examples, and notebook
through an offline registry substitute, without Zig. `--source-build` then
builds the packaged `infx-sys` from its bundle with a provisioned Zig, which
is the check that the bundle left out no file the build needs.

Use the official toolchain's Cargo for these commands and for publication.
`verify-packages.py` passes `--target-dir`, and a Cargo that ignores it and
always builds in `./target`, as the huacnlee/cargo fork does, leaves the
packages where the script does not look.

Run them from a checkout that no other checkout of this repository contains.
In a worktree below the main checkout, Cargo takes the outer `Cargo.toml` for
the workspace of the platform crates, which this workspace excludes, and
`cargo package` fails with "current package believes it's in a workspace when
it's not". A detached worktree of the release revision elsewhere works, with
the generated `crates/infx-sys/native` bundle copied in and
`prepare-native.py --all` run there.

### 2. Publish in dependency order

After authorization and successful CI, use a crates.io token with publish scope:

```sh
cargo login

for target in x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu \
              x86_64-apple-darwin aarch64-apple-darwin x86_64-pc-windows-msvc; do
  cargo publish --manifest-path "crates/infx-native-$target/Cargo.toml" \
    --allow-dirty --no-verify
done
cargo publish -p infx-sys --allow-dirty
cargo publish -p infx --allow-dirty
```

Packaging includes generated, ignored payloads, hence `--allow-dirty`; tracked
sources must still match the verified revision. Platform packages use
`--no-verify` because their build scripts accept only their own target.
`verify-packages.py` assembles all five, and the native CI matrix verifies each
on its target. `infx-sys` and `infx` are verified again by `cargo publish`.

`cargo publish` verifies `infx-sys` and `infx` against the platform crates
published moments earlier. Cargo reads `.cargo/config.toml` from every ancestor
of the working directory as well as `CARGO_HOME`, so a crates.io mirror in that
configuration can hide them. In that case, publish from a detached worktree of
the verified revision outside those directories, with the verified generated
payloads copied in and a clean `CARGO_HOME`. crates.io rate-limits new crates:
a first release of all seven waits about ten minutes before each of the last
two uploads.

### 3. Verify registry consumers

```sh
python3 scripts/verify-registry.py
```

Dispatch **Published crate verification**, which runs all five target platforms
with fresh Cargo caches and real crates.io dependencies. Only after it passes,
record publication as verified in this checklist.

## fx v0.0.11 native release

This native release was staged as INFX 0.1.1, which was never published;
its changes ship in 0.2.0.

- **Native shell failure.** The `-32603 Unexpected` in run 39792712979 was not
  a shell failure. A diagnostic build reproduced it under compile-time CPU
  contention, also in tests that never run a shell. Zig 0.16's POSIX
  `connect` retries `connect(2)` after `EINTR`; a stray `SIGIO` from
  `std.Io.Threaded` cancellation interrupted a loopback connection that then
  completed, so the retry failed with `EISCONN`, which release builds report
  as `error.Unexpected`. fx treated that request-open failure as terminal.
  acking-you/fx#48 reports it as the retryable `ConnectionSetupFailed`, so the
  agent retries the model request.
- **Spurious bounded deadlines.** Pre-release verification found a second
  failure from the same signals: `Event.waitTimeout` reports any wakeup as
  `Timeout`, so OAuth device-code polls failed with `Timeout` about one second
  into `tests/auth.rs` (14 of 480 stressed runs). acking-you/fx#49 re-checks
  the clock before a deadline wins; the same stress then passed 480 of 480.
- **Aligned macOS archives.** Zig's archiver aligned members to two bytes.
  acking-you/fx#47 re-archives Darwin `libfx` with `zig ar --format=darwin`,
  and `package-native.py` rejects unaligned members. `cargo test -p infx-sys`
  now links with the Xcode 27 linker (ld-27037); with v0.0.10 it fails.
- **Release.** Each fx PR passed Full CI on its exact head (runs 39917056357,
  39920411373, 39928061870) and release PR acking-you/fx#50 passed run
  39928355743. Release run 39942494600 tagged `v0.0.11` at `baa53168` and
  published the CLI archives and all five native libraries with checksum files.
- **INFX.** `prepare-native.py --all --record` staged and recorded all five
  targets; the submodule points to `baa53168`. The SDK no longer accepts
  `_harnel/tool/call`, and the ACP isolation test covers `_infx/tool/call`.
  The Rust packages are version 0.1.1.

## INFX 0.2.0

The seven `infx` 0.2.0 crates were published to crates.io on December 19, 2026
(UTC), with maintainer authorization. They link fx v0.0.23 (revision
`d68b2b61`), and source builds use Zig 0.17.1. The release
adds code mode (`Builder::code_mode`, `Harness::code_mode`,
`infx --no-code-mode`) and an ACP listener that keeps serving after failed
accepts, requires a per-listener token, and answers peers whose input ended.
The token is a breaking change to the ACP wire protocol and to
`acp::bridge_stdio`, hence the minor version. `infx acp --connect` also refuses
the harness options, such as `--stdio` or `--workspace`, which 0.1 ignored
there.

The crates come from two revisions, because crates.io refused the first
`infx-sys` upload:

- The five platform crates were published from `08036c0`, which the `v0.2.0`
  tag names. Parent CI passed on all five targets for that revision, in
  prebuilt, source, and packaged-consumer jobs (run 50007297977), and
  `verify-packages.py` passed on it before publication.
- `infx-sys` from that revision was 10,717,484 bytes, and crates.io accepts a
  package of at most 10 MiB (`413 Payload Too Large`). Pull request #17 made
  the bundle hold only the fx sources that `zig build libfx` reads, which
  brought the package to 7,083,965 bytes.
- `infx-sys` and `infx` were published from `3678ef6`, the merge of #17. It
  differs from `08036c0` in the two packaging scripts and in documentation;
  the Rust sources, manifests, and release lock are the same, and the
  platform crates packaged from either revision have the same payloads.
  Parent CI passed on all five targets for `3678ef6` (run 50512875824), and
  `verify-packages.py --source-build` passed on it before publication.
- After publication, `verify-registry.py` passed on aarch64 macOS, and
  **Published crate verification** passed on all five targets (run
  50514850112).

Verification and publication ran with the official Rust 1.100.0 toolchain.
The notebook depends on `infx = "0.2.0"` and now builds from crates.io. The
GitHub release is
[INFX 0.2.0](https://github.com/acking-you/infx/releases/tag/v0.2.0).

## INFX 0.3.0

The seven `infx` 0.3.0 crates were published to crates.io on December 21, 2026
(UTC), with maintainer authorization, from revision `6263ef6`, which the
`v0.3.0` tag names. They link fx v0.0.24 (revision `ef62dd98`), and source
builds use Zig 0.17.1.

The release makes `infx run` usable from a script (#19) and moves to an fx
that keeps a harness's credentials and state directory from the commands the
agent runs, gives commands no input, keeps both ends of a long command result,
never starts the host program a second time, and names the application's
tools in code mode (#20). Several of these change what an application or a
script observes, hence the minor version; `docs/upgrading.md` lists them under
"From 0.2 to 0.3".

- fx pull requests acking-you/fx#53 to acking-you/fx#58 passed CI and were
  fast-forwarded into `byok` with the release commit `ef62dd98`. The fx
  Release workflow ran the whole CI again, built the five libfx archives, and
  tagged `v0.0.24` (run 50766603588) before the parent's lock moved. The
  archive checksums in the release lock match the `.sha256` files of that
  release.
- Parent CI passed on all five targets for `6263ef6`, in prebuilt, source, and
  packaged-consumer jobs (run 50776005866), and before the merge for the pull
  request's head, which has the same tree (run 50773494289).
- `verify-packages.py --source-build` passed on that tree before publication,
  from a detached worktree outside the main checkout.
- After publication, `verify-registry.py` passed on aarch64 macOS, and
  **Published crate verification** passed on all five targets (run
  50778453050).

Verification and publication ran with the official Rust 1.100.1 toolchain.
The notebook depends on `infx = "0.3.0"` and builds from crates.io. The GitHub
release is
[INFX 0.3.0](https://github.com/acking-you/infx/releases/tag/v0.3.0).

## INFX 0.3.1

The seven `infx` 0.3.1 crates were published to crates.io on December 21, 2026
(UTC), with maintainer authorization, from revision `0922d91`, which the
`v0.3.1` tag names. They link fx v0.0.25 (revision `3d0e622b`), and source
builds use Zig 0.17.1.

The release adds `Builder::retry_budget` and lets a `gateway` harness name
the model of its command reviews with `FX_REVIEW_MODEL` (#22). A model
request that keeps failing now ends its turn after five minutes by default,
which 0.3.0 resent until the turn was cancelled; nothing in the Rust API
breaks, hence the patch version.

- fx pull requests acking-you/fx#59 and acking-you/fx#60 each passed CI and
  were squash-merged into `byok`. The release commit `3d0e622b` went on top,
  and the fx Release workflow ran the whole CI on the two together, built the
  five libfx archives, and tagged `v0.0.25` (run 50843609832) before the
  parent's lock moved. The archive checksums in the release lock match the
  `.sha256` files of that release.
- Parent CI passed on all five targets for `0922d91`, in prebuilt, source, and
  packaged-consumer jobs (run 50853845239), and before the merge for the pull
  request's head, which has the same tree (run 50850159698).
- `verify-packages.py --source-build` passed on that tree before publication,
  from a detached worktree outside the main checkout.
- After publication, `verify-registry.py` passed on aarch64 macOS, and
  **Published crate verification** passed on all five targets (run
  50856925927).

Verification and publication ran with the official Rust 1.100.1 toolchain.
The notebook depends on `infx = "0.3.1"` and builds from crates.io. The GitHub
release is
[INFX 0.3.1](https://github.com/acking-you/infx/releases/tag/v0.3.1).

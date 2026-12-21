# Platforms and native builds

INFX links the fx engine as a static library. A packaged dependency uses a
precompiled library for its target; a source build compiles the pinned fx
revision with Zig. Either way the engine runs inside your process, with no
separate fx installation or agent service.

## Requirements

Default builds require Rust 1.85 or newer and the platform linker. They use
precompiled static libraries from **fx v0.0.25**, selected by Cargo's target.
No Zig compiler, fx executable, or build-time download script is needed by a
packaged dependency. Cargo downloads and caches the platform crate along with
ordinary dependencies; after dependencies are prepared, builds can run offline.

| Target | Minimum |
| --- | --- |
| `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu` | glibc 2.28 |
| `x86_64-apple-darwin`, `aarch64-apple-darwin` | macOS 13 |
| `x86_64-pc-windows-msvc` | Windows 10, dynamic MSVC CRT |

Windows requires the normal Rust MSVC linker and Windows SDK. Libraries use
baseline CPUs and stripped ReleaseSafe code. Running an application requires
neither Zig nor a separate agent service.

On Windows, use PowerShell or a developer terminal, and use `python` in place
of `python3` in the repository commands. Git Bash is recommended for the
native shell tools; fx also discovers installed PowerShell and cmd shells.
The CLI accepts both Ctrl-C and Ctrl-Break for graceful shutdown; [the `infx`
command](cli.md) lists every signal it handles.

## How the prebuilt library is checked

Applications depend on `infx`; the five `infx-native-*` platform crates are
internal implementation details. The native release lock
(`crates/infx-sys/native-release.json`) records the fx revision, ABI, and
archive/library checksums. Platform crates contain the original release
library, C header, manifest, and license notices. Build scripts validate the
target, ABI, revision, and checksums before linking. The release library is
embedded in the final application; it is not loaded from a separately
installed fx service.

## Build from a repository checkout

A repository checkout needs `python3 scripts/prepare-native.py` once to stage
the pinned release asset, and again after updating to a different native
release. Use `--target <rust-target>` when preparing a different compilation
target. This preparation step belongs to repository development and package
assembly; it is not required by consumers of the assembled crates. Default
builds do not need the fx submodule.

```sh
git clone https://github.com/acking-you/infx.git
cd infx
python3 scripts/prepare-native.py
cargo build --release
cargo run --bin infx -- --help
```

Python 3 is used only for repository preparation and verification.

## Build fx from source

```sh
git submodule update --init --recursive
cargo build --no-default-features --features build-from-source
```

Source builds compile the submodule in a checkout, or the bundled source in a
packaged crate. The package bundles the fx sources that the library build
reads, without fx's terminal interface and command line. Source builds use Zig
**0.17.1**, automatically obtaining the pinned,
checksum-verified compiler when it is not already available. Downloads and
compiler files stay in Cargo's build output directory. Set `ZIG` to use an
existing compiler, or `INFX_OFFLINE` (to any value, even `0`) to prohibit
compiler downloads.

The source feature takes precedence if Cargo feature unification also enables
`prebuilt`; disable default features to avoid fetching the platform package.
A source build checks that `vendor/fx` (or a package's bundled source) is the
commit that `crates/infx-sys/native-release.json` pins. `INFX_FX_SOURCE`, an
absolute path, selects any other fx source checkout, such as unreleased engine
work.

## Link your own library

`INFX_FX_LIB_DIR` selects an explicit developer-owned static library directory;
use `--no-default-features` with this override to avoid the prebuilt dependency.
Its target and C ABI must match the SDK. A library built for another target or
CRT is not interchangeable, even when its exported C symbols have the same names.

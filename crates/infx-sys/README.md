# infx-sys

Native fx ownership and build integration for [INFX](https://github.com/acking-you/infx).
Applications normally depend on `infx` instead of this crate.

Default builds statically link a pinned fx v0.0.25 release from a target-specific
platform crate. Linux GNU and macOS support x86_64/aarch64; Windows supports
x86_64 MSVC. Consumers need their normal Rust linker and platform SDK, with no
Zig installation or build-script network access. Platform packages validate
the native library checksum, target, and ABI; this crate also checks the
revision and that checksum against its release lock.

Select `--no-default-features --features build-from-source` for a source build.
Repository builds use the fx submodule; packaged builds use the included source
and its `REVISION`. Zig 0.17.1 is acquired and checksum-verified automatically
inside Cargo's build output directory when needed. `ZIG` selects an existing
compiler; `INFX_OFFLINE`, set to any value, disables compiler downloads. Automatic provisioning
selects the compiler for Cargo's host, while native compilation uses its target.

A source build checks that its fx source is the pinned commit.
`INFX_FX_SOURCE`, an absolute path, selects any other fx source checkout.
`INFX_FX_LIB_DIR` explicitly links a developer-supplied `libfx_core.a`
(`fx_core.lib` for MSVC); disable default features with this override to avoid
fetching the platform crate. Its ABI, target, and CRT must match the application.

The ABI wrapper owns every handle and joins native workers before destruction.

Host tool callbacks use the private `_infx/tool/call` method. It stays inside
the host and is rejected on external ACP connections.

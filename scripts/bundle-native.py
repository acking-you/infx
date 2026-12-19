#!/usr/bin/env python3
"""Stage a self-contained fx source bundle for cargo package; never publish.

The bundle holds what `zig build libfx` reads rather than all of fx, because
crates.io accepts a package of at most 10 MiB. A Zig file under src/ is
bundled only when one of ROOTS reaches it through `@import` or `@embedFile`.
Every other tracked file under the bundled paths is copied, since fx's build
scripts and computed `@embedFile` paths read some of them by name.
"""
import json
import pathlib
import posixpath
import re
import shutil
import subprocess
import sys

root = pathlib.Path(__file__).resolve().parents[1]
source = root / "vendor/fx"
destination = root / "crates/infx-sys/native"
# What the libfx step compiles (vendor/fx/build.zig): the build script, the
# library, the session manager module, and the fxtool helper it embeds.
ROOTS = ("build.zig", "src/c_api_main.zig", "src/core/session_manager/api.zig", "src/tool_client_main.zig")
# The opening of an import with a literal path; a named module such as
# `@import("std")` matches too and is dropped for not being a tracked file.
REFERENCE = re.compile(r'@(?:import|embedFile)\(\s*"([^"\\]+)"')


def git(*arguments):
    return subprocess.check_output(["git", "-C", str(source), *arguments])


def reachable(tracked):
    """The tracked files that ROOTS reach.

    This scans text, so it also follows imports in tests, in comments, and in
    branches for other targets: it can keep a file the compiler never opens.
    It follows a path written as a plain string literal right after the
    parenthesis, which is how fx writes every import of a Zig file. A Zig
    file named another way (an escaped or computed path) would be left out,
    and so would the files of a root that build.zig gains and ROOTS lacks.
    The packaged source build (`verify-packages.py --source-build`) fails on
    either, so run it whenever the pinned fx changes.
    """
    missing = [name for name in ROOTS if name not in tracked]
    if missing:
        sys.exit(f"fx has no {', '.join(missing)}; set ROOTS to what `zig build libfx` compiles.")
    seen, pending = set(), list(ROOTS)
    while pending:
        name = pending.pop()
        if name in seen or name not in tracked:
            continue
        seen.add(name)
        if name.endswith(".zig"):
            text = (source / name).read_text(encoding="utf-8")
            pending.extend(posixpath.normpath(posixpath.join(posixpath.dirname(name), reference))
                           for reference in REFERENCE.findall(text))
    return seen


if git("status", "--porcelain").strip():
    sys.exit("Commit the fx source before staging a reproducible native bundle.")
if destination.exists():
    sys.exit(f"Bundle already exists at {destination}; remove that generated directory before restaging.")

revision = git("rev-parse", "HEAD").decode().strip()
pinned = json.loads((root / "crates/infx-sys/native-release.json").read_text())["revision"]
if revision != pinned:
    sys.exit(f"vendor/fx is at {revision}, but native-release.json pins {pinned}; move one of them first.")
tracked = [name for name in git("ls-files", "-z", "src", "include", "build.zig", "build.zig.zon", "build_test_env.zig", "build_cold_blobs.zig", "LICENSE", "THIRD_PARTY_NOTICES.md").decode().split("\0") if name]
needed = reachable(set(tracked))
files = [name for name in tracked if name in needed or not (name.startswith("src/") and name.endswith(".zig"))]
destination.mkdir(parents=True)
try:
    for name in files:
        target = destination / name
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source / name, target)
    (destination / "REVISION").write_text(revision + "\n")
except Exception:
    shutil.rmtree(destination)
    raise
print(f"Staged fx {revision} in {destination}: {len(files)} files, "
      f"without {len(tracked) - len(files)} Zig files that the libfx build does not read")
print("Run cargo package -p infx-sys to verify the source package. No publication was performed.")

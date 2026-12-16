#!/usr/bin/env python3
"""Pin the Zig compiler that source builds download.

Reads the official release index at ziglang.org and rewrites
crates/infx-sys/build/zig-toolchains.json with each host's tarball,
SHA-256 and size. Run it whenever the required Zig version changes.
"""
import argparse
import json
import pathlib
import urllib.request

HOSTS = {
    "x86_64-unknown-linux-gnu": "x86_64-linux",
    "aarch64-unknown-linux-gnu": "aarch64-linux",
    "x86_64-apple-darwin": "x86_64-macos",
    "aarch64-apple-darwin": "aarch64-macos",
    "x86_64-pc-windows-msvc": "x86_64-windows",
}
INDEX = "https://ziglang.org/download/index.json"
OUTPUT = pathlib.Path(__file__).resolve().parent.parent / "crates/infx-sys/build/zig-toolchains.json"


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("version", nargs="?", default="0.17.1")
    args = parser.parse_args()
    with urllib.request.urlopen(INDEX, timeout=60) as response:
        index = json.load(response)
    release = index[args.version]
    pinned = {}
    for host, key in HOSTS.items():
        entry = release[key]
        pinned[host] = {"tarball": entry["tarball"], "shasum": entry["shasum"], "size": entry["size"]}
    OUTPUT.write_text(json.dumps(pinned, indent=2) + "\n")
    print(f"Pinned Zig {args.version} for {len(pinned)} hosts in {OUTPUT}")


if __name__ == "__main__":
    main()

#!/usr/bin/env python3
"""Decide which of CI's jobs a change needs (.github/workflows/ci.yml).

CI runs on every push, on pull requests from forks, and by hand. A push to a
branch other than main, or a pull request, runs only the jobs its change can
affect. A push to main, a run by hand, and a change to CI, Cargo's workspace
or lock file run everything.

Which change a run checks:

- a push: the change since the newest commit of the same branch whose CI push
  run passed and that the pushed commit descends from (GitHub's compare API
  decides), so a push after a failed or cancelled run still checks what that
  run did not; with no such commit, the change from main's tip. Trees are
  compared, so no history needs fetching;
- a pull request from a fork, or from main: the change from its base commit;
- a pull request from another branch of this repository: nothing, because the
  push of that branch runs CI on the same commit and its checks show on the
  pull request.

When the base cannot be found or read, everything runs.

The jobs, and the paths that need them (the first match wins):

- native: the Rust crates, the examples and the CLI on each platform against
  the pinned fx release (a few minutes);
- source: the same with fx built from vendor/fx, which takes about a quarter
  of an hour, so it runs only when the source build can change: vendor/ (the
  fx submodule), crates/infx-sys/ (its build script and Zig pin), the Zig
  pin script, the smoke scripts it runs, and the script that bundles fx
  source into the infx-sys package, which the packages job then builds;
- packages: the packaged crates, checked without Zig: any crate, vendor/fx
  (bundled into infx-sys), the README the infx crate ships, LICENSE, the
  packaging scripts, and .gitignore (git decides which files the infx crate,
  which has no include list, ships).

docs/, AGENTS.md and the registry check's script
(scripts/verify-registry.py) need nothing; any path not named here runs everything.

Usage: python3 scripts/ci_scope.py  (in a GitHub Actions job)
       python3 scripts/ci_scope.py --self-test
"""

from __future__ import annotations

import http.client
import json
import os
import re
import subprocess
import sys
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass, field
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DEFAULT_BRANCH = "main"
WORKFLOW_FILE = "ci.yml"
GREEN_CANDIDATES = 10
SHA = re.compile(r"\A[0-9a-f]{40}\Z")
JOBS = ("native", "source", "packages")

FULL = (".github/", "scripts/ci_scope.py", "Cargo.toml", "Cargo.lock", ".gitmodules", "rust-toolchain", "rust-toolchain.toml")
INERT = ("docs/", "AGENTS.md", "scripts/verify-registry.py")
# The source job runs the smoke scripts too.
SOURCE = ("vendor/", "crates/infx-sys/", "scripts/bundle-native.py", "scripts/pin-zig.py", "scripts/smoke-cli.py", "scripts/smoke-examples.py")
RUST = ("crates/", "examples/", "README.md", "LICENSE", "scripts/prepare-native.py")
PACKAGING = (".gitignore", "scripts/verify-packages.py", "scripts/test-native-distribution.py")


def _matches(path: str, patterns: tuple[str, ...]) -> bool:
    return any(path.startswith(pattern) if pattern.endswith("/") else path == pattern for pattern in patterns)


def classify(path: str) -> tuple[str, ...]:
    """The jobs a changed path needs; ("full",) for everything."""
    if _matches(path, FULL):
        return ("full",)
    if _matches(path, INERT):
        return ()
    if _matches(path, SOURCE):
        return JOBS
    # A crate's manifest wires its features, and only the source job builds
    # with `build-from-source`.
    if path.startswith("crates/") and path.endswith("/Cargo.toml"):
        return JOBS
    if _matches(path, RUST):
        return ("native", "packages")
    if _matches(path, PACKAGING):
        return ("packages",)
    return ("full",)


@dataclass
class Scope:
    full: bool = False
    jobs: dict[str, list[str]] = field(default_factory=dict)
    base: str = ""
    note: str = ""

    def everything(self, reason: str) -> None:
        self.full = True
        self.note = reason
        for job in JOBS:
            self.jobs.setdefault(job, []).append(reason)

    def outputs(self) -> dict[str, str]:
        flags = {job: "true" if job in self.jobs else "false" for job in JOBS}
        return {"full": "true" if self.full else "false", **flags}


def decide(changed: list[str], scope: Scope) -> Scope:
    for path in changed:
        jobs = classify(path)
        if jobs == ("full",):
            scope.everything(f"{path} changed")
            return scope
        for job in jobs:
            scope.jobs.setdefault(job, []).append(path)
    return scope


def git(*args: str) -> str:
    result = subprocess.run(["git", *args], cwd=ROOT, capture_output=True, timeout=120)
    if result.returncode != 0:
        raise RuntimeError(f"git {' '.join(args)} failed: {result.stderr.decode('utf-8', 'replace').strip()}")
    return result.stdout.decode("utf-8", "surrogateescape")


def api(path: str) -> dict:
    request = urllib.request.Request(os.environ.get("GITHUB_API_URL", "https://api.github.com") + path)
    request.add_header("Accept", "application/vnd.github+json")
    token = os.environ.get("GITHUB_TOKEN", "")
    if token:
        request.add_header("Authorization", f"Bearer {token}")
    with urllib.request.urlopen(request, timeout=30) as response:
        return json.load(response)


def last_green(repository: str, branch: str, head: str) -> str | None:
    query = urllib.parse.urlencode({"branch": branch, "event": "push", "status": "success", "per_page": GREEN_CANDIDATES})
    seen: set[str] = set()
    for run in api(f"/repos/{repository}/actions/workflows/{WORKFLOW_FILE}/runs?{query}").get("workflow_runs", []):
        sha = run.get("head_sha", "")
        if not SHA.match(sha) or sha == head or sha in seen:
            continue
        seen.add(sha)
        if api(f"/repos/{repository}/compare/{sha}...{head}").get("status") in ("ahead", "identical"):
            return sha
    return None


def verified_green(repository: str, sha: str) -> bool:
    """Whether a push or manual run of the CI workflow passed on `sha` itself.
    main runs cancel each other, so main's tip or a pull request's base may
    never have passed."""
    query = urllib.parse.urlencode({"head_sha": sha, "status": "success", "per_page": GREEN_CANDIDATES})
    runs = api(f"/repos/{repository}/actions/workflows/{WORKFLOW_FILE}/runs?{query}").get("workflow_runs", [])
    return any(run.get("head_sha") == sha and run.get("event") in ("push", "workflow_dispatch") for run in runs)


def find_base(event_name: str, event: dict, repository: str, branch: str, head: str) -> tuple[str, str]:
    if event_name == "pull_request":
        sha = event.get("pull_request", {}).get("base", {}).get("sha", "")
        if not SHA.match(sha):
            raise RuntimeError("the pull_request event has no base sha")
        if not verified_green(repository, sha):
            raise RuntimeError(f"CI has not passed on the pull request's base {sha[:12]}")
        return sha, "the pull request's base"
    try:
        green = last_green(repository, branch, head)
    except (OSError, ValueError, urllib.error.URLError, http.client.HTTPException) as error:
        print(f"Cannot list earlier CI runs ({error}); diffing against {DEFAULT_BRANCH}.", file=sys.stderr)
        green = None
    if green:
        return green, f"the last commit of {branch} that CI passed"
    sha = api(f"/repos/{repository}/branches/{DEFAULT_BRANCH}").get("commit", {}).get("sha", "")
    if not SHA.match(sha):
        raise RuntimeError(f"cannot read {DEFAULT_BRANCH}'s tip")
    if not verified_green(repository, sha):
        raise RuntimeError(f"CI has not passed on {DEFAULT_BRANCH}'s tip {sha[:12]}")
    return sha, f"{DEFAULT_BRANCH}'s tip (no earlier passing run of {branch})"


def changed_paths(base: str, head: str) -> list[str]:
    try:
        git("cat-file", "-e", f"{base}^{{commit}}")
    except RuntimeError:
        git("fetch", "--quiet", "--no-tags", "--depth=1", "origin", base)
    out = git("-c", "core.quotePath=false", "diff", "--no-renames", "--name-only", "-z", base, head, "--")
    return [path for path in out.split("\0") if path]


def run() -> Scope:
    scope = Scope()
    event_name = os.environ.get("GITHUB_EVENT_NAME", "")
    branch = os.environ.get("GITHUB_REF_NAME", "")
    if event_name not in ("push", "pull_request"):
        scope.everything(f"a {event_name or 'manual'} run checks everything")
        return scope
    if event_name == "push" and branch == DEFAULT_BRANCH:
        scope.everything(f"a push to {DEFAULT_BRANCH} checks everything")
        return scope
    try:
        event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text(encoding="utf-8"))
        repository = os.environ["GITHUB_REPOSITORY"]
        head_branch = event.get("pull_request", {}).get("head", {})
        if (
            event_name == "pull_request"
            and head_branch.get("repo", {}).get("full_name") == repository
            and head_branch.get("ref") != DEFAULT_BRANCH
        ):
            scope.note = "the push run of this branch checks it; this pull request run checks nothing"
            return scope
        head = git("rev-parse", "HEAD").strip()
        base, reason = find_base(event_name, event, repository, branch, head)
        changed = changed_paths(base, head)
        scope.base = base
        scope.note = reason
        for path in changed:
            print(f"Changed: {path!r} -> {', '.join(classify(path)) or 'nothing'}", file=sys.stderr)
        decide(changed, scope)
    except (KeyError, OSError, ValueError, RuntimeError, subprocess.TimeoutExpired, urllib.error.URLError, http.client.HTTPException) as error:
        scope = Scope()
        scope.everything(f"cannot decide what the change needs ({error})")
    return scope


def summary(scope: Scope) -> str:
    lines = ["### CI scope", ""]
    if scope.full:
        lines.append(f"Full run: {scope.note}")
    elif not scope.base:
        lines.append(f"Nothing runs: {scope.note}.")
    else:
        lines.append(f"Changes since `{scope.base[:12]}`, {scope.note}.")
        lines.append("")
        for job in JOBS:
            reasons = scope.jobs.get(job)
            if reasons:
                more = f" (and {len(reasons) - 3} more)" if len(reasons) > 3 else ""
                lines.append(f"- **{job}** runs: " + "; ".join(reasons[:3]) + more)
            else:
                lines.append(f"- {job} skipped")
    return "\n".join(lines) + "\n"


def self_test() -> int:
    cases = {
        "docs/guide.md": (),
        "AGENTS.md": (),
        "scripts/verify-registry.py": (),
        "crates/infx/src/lib.rs": ("native", "packages"),
        "crates/infx/Cargo.toml": JOBS,
        "examples/notebook/src/main.rs": ("native", "packages"),
        "README.md": ("native", "packages"),
        "crates/infx-sys/build.rs": JOBS,
        "crates/infx-sys/native-release.json": JOBS,
        "vendor/fx": JOBS,
        "scripts/pin-zig.py": JOBS,
        "scripts/smoke-cli.py": JOBS,
        "scripts/verify-packages.py": ("packages",),
        ".github/workflows/ci.yml": ("full",),
        "Cargo.lock": ("full",),
        "scripts/ci_scope.py": ("full",),
        "rust-toolchain.toml": ("full",),
        "something-new.txt": ("full",),
    }
    failures = [f"{path}: {classify(path)} != {want}" for path, want in cases.items() if classify(path) != want]
    docs = decide(["docs/a.md"], Scope()).outputs()
    if any(value == "true" for value in docs.values()):
        failures.append(f"a docs change runs {docs}")
    rust = decide(["crates/infx/src/lib.rs"], Scope()).outputs()
    if rust != {"full": "false", "native": "true", "source": "false", "packages": "true"}:
        failures.append(f"a Rust change runs {rust}")
    full = decide(["docs/a.md", "Cargo.lock"], Scope()).outputs()
    if set(full.values()) != {"true"}:
        failures.append(f"a lock file change runs {full}")
    global api
    real_api = api
    sha = "a" * 40
    try:
        for event, conclusion_runs, want in (
            ("push", True, True),
            ("workflow_dispatch", True, True),
            ("pull_request", True, False),
            ("push", False, False),
        ):
            runs = [{"head_sha": sha, "event": event}] if conclusion_runs else []
            api = lambda path, runs=runs: {"workflow_runs": runs}  # noqa: E731
            if verified_green("o/r", sha) != want:
                failures.append(f"verified_green with a {event} run (present={conclusion_runs}) != {want}")
        api = lambda path: {"workflow_runs": []}  # noqa: E731
        try:
            find_base("pull_request", {"pull_request": {"base": {"sha": sha}}}, "o/r", "b", "c" * 40)
            failures.append("an unverified pull request base was used")
        except RuntimeError:
            pass
    finally:
        api = real_api
    for failure in failures:
        print(f"FAIL {failure}", file=sys.stderr)
    print(f"{len(cases) + 8 - len(failures)} checks passed, {len(failures)} failed", file=sys.stderr)
    return 1 if failures else 0


def main(argv: list[str]) -> int:
    if argv[1:] == ["--self-test"]:
        return self_test()
    scope = run()
    outputs = scope.outputs()
    for key, value in outputs.items():
        print(f"{key}={value}")
    if os.environ.get("GITHUB_OUTPUT"):
        with open(os.environ["GITHUB_OUTPUT"], "a", encoding="utf-8") as out:
            out.writelines(f"{key}={value}\n" for key, value in outputs.items())
    text = summary(scope)
    if os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as out:
            out.write(text)
    else:
        sys.stderr.write(text)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))

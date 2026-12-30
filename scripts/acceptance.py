#!/usr/bin/env python3
"""Run release journeys with isolated projects, PTYs, loopback HTTP and fixture child processes.

Run scripts/preflight.sh first for the build and static checks. See docs/product-acceptance.md.
"""

import argparse
import os
from pathlib import Path
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parents[1]
CASES = (
    "journeys", "automation", "settings", "models", "images", "routing", "memory",
    "index", "lsp", "skills", "subagents", "workspaces", "usage", "tui", "polish", "coding", "engineering", "collaboration", "quality", "delivery", "stages", "reliability", "coding_core", "chatgpt",
)


def plan(args):
    cargo = ["cargo", "test", "--locked", "--offline"]
    yield "workspace", [*cargo, "--workspace", "--quiet", "--no-fail-fast", "--", "--test-threads=4"]
    yield "release", ["cargo", "build", "--locked", "--offline", "--release", "-p", "baiji", "-p", "baiji-extensions"]
    yield "release-cli", [*cargo, "--release", "-p", "baiji", "--test", "doctor", "--test", "preflight", "--test", "sessions"]
    python = [sys.executable, "-B", "-u"]
    for case in CASES:
        yield case, [*python, f"scripts/verify_{case}.py"]
    gradle = ["--gradle", args.gradle.resolve()] if args.gradle else []
    yield "projects", [*python, "scripts/verify_projects.py", *gradle]
    yield "stability", [*python, "scripts/stability.py", "--rounds", str(args.rounds),
                        "--period", "0.35", "--idle-seconds", "5"]
    if args.daily:
        yield "daily", [*python, "scripts/verify_daily.py"]
    if args.field:
        yield "field", [*python, "scripts/verify_field.py"]
    if args.installed_lsp:
        yield "installed-lsp", [*python, "scripts/verify_lsp_servers.py"]
    if args.pet:
        yield "pet", [*python, "scripts/verify_desktop.py", "--pet", args.pet.resolve()]
    if args.live_chatgpt:
        yield "live-chatgpt", [*cargo, "--release", "-p", "baiji", "--test", "live_chatgpt",
                           "--", "--ignored", "--test-threads=1"]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--list", action="store_true", help="show selected groups without building or running")
    parser.add_argument("--installed-lsp", action="store_true", help="also start four locally installed language servers")
    parser.add_argument("--field", action="store_true", help="run isolated Rust engineering tasks and regression comparisons")
    parser.add_argument("--daily", action="store_true", help="build and test the current Rust sources in an isolated copy")
    parser.add_argument("--live-chatgpt", action="store_true", help="also use the ChatGPT subscription in isolated fixtures (uses quota)")
    parser.add_argument("--pet", type=Path, help="also run the Host from this trusted Pet checkout")
    parser.add_argument("--gradle", type=Path, help="also use this local Gradle executable with bundled JUnit 4")
    parser.add_argument("--rounds", type=int, default=30, help="batches of four parallel serve runs")
    args = parser.parse_args()
    if args.rounds < 2:
        parser.error("--rounds must be at least two")
    steps = list(plan(args))
    skipped = [name for name, enabled in [
        ("installed-lsp", args.installed_lsp), ("live-chatgpt", args.live_chatgpt),
        ("pet", args.pet), ("gradle", args.gradle), ("daily", args.daily), ("field", args.field),
        ("schema", os.getenv("BAIJI_VALIDATE_SCHEMA") == "1"),
    ] if not enabled]
    print("Selected:", ", ".join(name for name, _ in steps))
    print("Optional checks omitted:", ", ".join(skipped) or "none", flush=True)
    if args.list:
        return 0
    if os.name != "posix" or not __debug__ or os.getenv("PYTHONOPTIMIZE"):
        parser.error("requires unoptimized Python on Unix")
    started = time.monotonic()
    failed = []
    for name, command in steps:
        print(f"\n=== {name} ===", flush=True)
        env = os.environ.copy()
        env.pop("BAIJI_LIVE_GLM", None)
        env.pop("BAIJI_LIVE_CHATGPT", None)
        if name == "live-chatgpt":
            env["BAIJI_LIVE_CHATGPT"] = "1"
        result = subprocess.run(command, cwd=ROOT, env=env)
        if result.returncode:
            failed.append(name)
            if name == "release":
                # The remaining checks must not pick up an older executable.
                break
    print(f"\nElapsed {time.monotonic() - started:.1f}s. Failed groups:", ", ".join(failed) or "none")
    return int(bool(failed))


if __name__ == "__main__":
    raise SystemExit(main())

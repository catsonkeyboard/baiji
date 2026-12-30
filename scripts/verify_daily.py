#!/usr/bin/env python3
"""Exercise a disposable copy of the current Baiji Rust workspace, never an external model."""

import argparse
import asyncio
from collections import defaultdict
import json
import math
import os
from pathlib import Path
import shutil
import statistics
import subprocess
import tempfile
import time

from stability import BINARY, Fixture, delta, response
from terminal_fixture import pty_process
from verify_automation import tool

ROOT = Path(__file__).resolve().parents[1]
LIB = "crates/baiji-context/src/lib.rs"
TEST = "crates/baiji-context/tests/daily_cutoff.rs"
CASE = """use baiji_ai::Message;
use baiji_context::old_region_cutoff;

#[test]
fn zero_budget_still_retains_the_last_turn() {
    let history = [
        Message::user("before"),
        Message::assistant("before reply"),
        Message::user("latest"),
        Message::assistant("latest reply"),
    ];
    assert_eq!(old_region_cutoff(&history, 0), Some(0));
}
"""


def snapshot(dest):
    # Include in-progress Rust source, but no Git history, user config, hooks,
    # credentials, caches, symlinks, unrelated files or Cargo configuration.
    copied = 0
    for folder in ("src", "crates", "tests", "benches"):
        for path in sorted((ROOT / folder).rglob("*")):
            if path.suffix != ".rs" and path.name != "Cargo.toml":
                continue
            rel = path.relative_to(ROOT)
            if any(p.startswith(".") or p == "target" for p in rel.parts):
                continue
            if not path.is_file() or path.resolve() != path:
                continue
            (dest / rel).parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(path, dest / rel)
            copied += path.suffix == ".rs"
    # Include the static fixtures used by include_str!, not the user's
    # global configuration or any private project settings.
    for name in ("Cargo.toml", "Cargo.lock", "config.sample.json", "tests/live_quality/check.py",
                 "tests/live_quality/delivery.py", "tests/live_quality/engineering.py",
                 "crates/baiji-tools/src/tools/testdata/ddg_results.html",
                 "crates/baiji-tools/src/tools/testdata/ddg_anomaly.html"):
        (dest / name).parent.mkdir(parents=True, exist_ok=True)
        assert (ROOT / name).resolve() == ROOT / name
        if name == "config.sample.json":
            sample = json.loads((ROOT / name).read_text())
            assert sample["vendor"] == "chatgpt" and sample["api_key"] is None and "model_profiles" not in sample
        shutil.copyfile(ROOT / name, dest / name)
    print("Workspace:", copied, "Rust files")
    assert (dest / LIB).is_file() and not (dest / TEST).exists()


def stats(label, samples):
    durations = sorted(samples)
    p95 = durations[math.ceil(len(samples) * .95) - 1]
    print(f"{label:24} n={len(samples):3} median={statistics.median(samples):8.2f} ms p95={p95:8.2f} ms")


class Daily(Fixture):
    async def reply(self, key, reader, writer):
        if key == "inspect":
            body = tool("inspect", "read", path=LIB)
        elif key in ("draft", "denied"):
            body = tool(key, "write", path=TEST, content=CASE)
        elif key == "fix":
            body = tool("fix", "edit", path=TEST, old_string="Some(0)", new_string="Some(2)")
        elif key == "review":
            body = tool("review", "read", path=TEST)
        else:
            body = response(delta("OK-" + key.split()[0]) + b"data: [DONE]\n\n")
        writer.write(body)

    def tool_step(self, message):
        uid = message["tool_call_id"]
        if uid == "inspect":
            assert "old_region_cutoff" in message["content"]
        elif uid == "review":
            assert "Some(2)" in message["content"]
        return response(delta("done-" + uid) + b"data: [DONE]\n\n")

    async def measure(self, label, *args, code=0):
        start = time.perf_counter()
        if label == "cargo":
            proc = await asyncio.create_subprocess_exec(
                self.binary, *args, "--json", cwd=self.work, env=self.cargo_env,
                stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE)
            try:
                raw, err = await asyncio.wait_for(proc.communicate(), 420)
            finally:
                if proc.returncode is None:
                    proc.kill()
                    await proc.wait()
        else:
            async with self.process(*args, "--json") as proc:
                raw, err = await asyncio.wait_for(proc.communicate(), 60)
        ms = (time.perf_counter() - start) * 1000
        assert proc.returncode == code, (label, proc.returncode, err[-300:], raw[-500:])
        self.timings[label].append(ms)
        return json.loads(raw)

    async def index(self, runs, baseline):
        cold = (await self.measure("cold", "index", "build"))["stats"]
        print("Index build:", cold, round(self.timings["cold"][0], 1), "ms")
        current = self.binary
        builds = [("", current)]
        if baseline:
            builds.append(("baseline ", baseline.resolve()))
        for i in range(runs + 1):
            for action, extra in [("refresh", []), ("related", ["old_region_cutoff"])]:
                reference = None
                for prefix, binary in (builds if i % 2 else reversed(builds)):
                    self.binary = binary
                    label = prefix + "index " + action
                    report = await self.measure(label, "index", action, *extra)
                    counts = report["stats"]
                    assert counts["reused"] == cold["files"] and not counts["parsed"]
                    if reference is not None:
                        assert report == reference, "index results differ across builds"
                    reference = report
                    if not i:
                        self.timings[label].clear()
        self.binary = current
        for prefix, _ in builds:
            for key in ("index refresh", "index related"):
                stats(prefix + key, self.timings[prefix + key])

    def prepare_cargo(self):
        sysroot = subprocess.check_output(["rustc", "--print", "sysroot"], text=True).strip()
        # Reuse downloaded crates without importing Cargo credentials, global
        # config or rustup shims from the developer's bin directory.
        cargo = self.home / ".cargo"
        cargo.mkdir()
        registry = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo")) / "registry"
        (cargo / "registry").symlink_to(registry.resolve(), target_is_directory=True)
        self.cargo_env = dict(HOME=str(self.home), PATH=sysroot + "/bin:/usr/bin:/bin",
                              CARGO_HOME=str(cargo),
                              CARGO_TARGET_DIR=str(self.home / "build"), CARGO_NET_OFFLINE="true",
                              BAIJI_HOOKS="off", BAIJI_WEB="off", BAIJI_SKILLS="off",
                              BAIJI_AGENTS_MD="off", NO_PROXY="*", no_proxy="*")

    async def development(self):
        self.prepare_cargo()
        path = self.data / "config.json"
        cfg = json.loads(path.read_text())
        cfg["policy"].update(bash_timeout_secs=240, require_confirmation_tools=["write", "edit", "bash"])
        path.write_text(json.dumps(cfg))
        one = await self.measure("read", "-e", "inspect", "--plan")
        sid = one["session_id"]
        session = ("--session", sid)
        await self.measure("refused", *session, "-e", "denied", code=2)
        assert not (self.work / TEST).exists()
        for prompt, expected, code in [("draft", "failed", 1), ("fix", "passed", 0)]:
            result = await self.measure("cargo", *session, "-e", prompt, "--yes", "--verify", code=code)
            verification = result["verification"]
            assert verification["status"] == expected, verification
            assert verification["planned"] == 4 and verification["passed"] == (3 if code else 4), verification
            print("Real module", prompt, expected, verification["passed"], "/ 4 checks")
        saved = await self.measure("progress", "session", "summary", sid)
        assert saved["task"]["verification"]["status"] == "passed"
        assert (self.work / TEST).read_text() == CASE.replace("Some(0)", "Some(2)")
        assert (self.work / LIB).read_bytes() == (ROOT / LIB).read_bytes()
        refreshed = await self.measure("incremental", "index", "refresh")
        assert refreshed["stats"]["parsed"] == 1, refreshed["stats"]
        await self.measure("review", *session, "-e", "review", "--plan")
        assert len(self.sessions()) == 1
        return sid

    async def reopen(self, sid, turns):
        """Measure marker arrival, not the test driver's sleep interval."""
        start = time.perf_counter()
        async with pty_process(self, ("--session", sid)) as (fd, proc):
            loop = asyncio.get_running_loop()
            ready = asyncio.Event()
            loop.add_reader(fd, ready.set)
            output = bytearray()

            async def wait_for(marker):
                buffer = bytearray()
                while marker not in buffer:
                    await asyncio.wait_for(ready.wait(), 5)
                    ready.clear()
                    try:
                        data = os.read(fd, 65536)
                    except BlockingIOError:
                        continue
                    assert data, marker
                    buffer.extend(data)
                    output.extend(data)
                return time.perf_counter()

            try:
                await wait_for(b"\x1b[?u")
                os.write(fd, b"\x1b[?1;2c")
                visible = await wait_for(f"OK-turn-{turns}".encode())
                opened = time.perf_counter()
                os.write(fd, b"\x1bOR")
                reader = await wait_for(b"Conversation reader")
                os.write(fd, b"\rq/quit\r")
                while proc.returncode is None:
                    try:
                        data = os.read(fd, 65536)
                        if not data:
                            break
                        output.extend(data)
                    except BlockingIOError:
                        await asyncio.sleep(.005)
                    except OSError:
                        break
                    assert time.perf_counter() - reader < 5
                assert await asyncio.wait_for(proc.wait(), 5) == 0
                assert b"fixture-only" not in output
                self.timings["reopen PTY"].append((visible - start) * 1000)
                self.timings["open F3 PTY"].append((reader - opened) * 1000)
            finally:
                loop.remove_reader(fd)

    async def continue_work(self, sid, turns):
        async with self.process("serve") as proc:
            async def send(uid, method, params):
                doc = dict(id=uid, method=method, params=params)
                proc.stdin.write(json.dumps(doc).encode() + b"\n")
                await proc.stdin.drain()
                reply = json.loads(await asyncio.wait_for(proc.stdout.readline(), 20))
                assert reply["id"] == uid and "result" in reply, method
                return reply["result"]

            base = dict(cwd=str(self.work), sessionId=sid)
            for i in range(turns + 1):
                start = time.perf_counter()
                marker = f"turn-{i}"
                opened = await send(2 * i, "run/start", dict(base, runId=marker, protocolVersion=2,
                                    prompt=marker + " " + "review current test coverage " * 25))
                assert opened["sessionId"] == sid
                first = None
                while True:
                    msg = json.loads(await asyncio.wait_for(proc.stdout.readline(), 10))
                    assert msg["method"] == "run/event" and msg["params"]["runId"] == marker
                    event = msg["params"]["event"]
                    if event["type"] == "text_delta" and first is None:
                        first = time.perf_counter()
                    assert event["type"] not in ("failed", "cancelled", "paused")
                    if event["type"] == "completed":
                        assert event["answer"] == "OK-" + marker and first is not None
                        break
                end = time.perf_counter()
                snapshot = await send(2 * i + 1, "session/get", base)
                assert not snapshot["busy"] and snapshot["task"]["status"] == "completed"
                assert snapshot["task"]["verification"] is None
                if i:
                    self.timings["first text"].append((first - start) * 1000)
                    self.timings["completed"].append((end - start) * 1000)
                    self.timings["session/get"].append((time.perf_counter() - end) * 1000)
            rest, _ = await asyncio.wait_for(proc.communicate(), 5)
            assert proc.returncode == 0 and not rest
        lines = self.sessions()[0].read_bytes().splitlines()
        summaries = sum(json.loads(line)["record"] == "summary" for line in lines)
        print("Continuous use:", turns + 1, "turns,", summaries, "summaries")
        if turns >= 20:
            assert summaries > 0


async def main(args):
    with tempfile.TemporaryDirectory(prefix="baiji-daily-") as tmp:
        fx = Daily(Path(tmp).resolve(), args.binary.resolve())
        fx.timings = defaultdict(list)
        snapshot(fx.work)
        await fx.index(args.samples, args.baseline)
        if args.index_only:
            return
        async with await asyncio.start_server(fx.handle, "127.0.0.1", 0) as server:
            fx.configure(server.sockets[0].getsockname()[1])
            sid = await fx.development()
            await fx.continue_work(sid, args.turns)
            for key in ("first text", "completed", "session/get"):
                stats(key, fx.timings[key])
            calls = sum(map(len, fx.requests.values()))
            for _ in range(args.samples + 1):
                await fx.reopen(sid, args.turns)
            assert sum(map(len, fx.requests.values())) == calls
            for key in ("reopen PTY", "open F3 PTY"):
                stats(key, fx.timings[key][1:])


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=BINARY)
    parser.add_argument("--baseline", type=Path, help="trusted previous binary for paired index checks")
    parser.add_argument("--samples", type=int, default=21)
    parser.add_argument("--turns", type=int, default=60)
    parser.add_argument("--index-only", action="store_true")
    args = parser.parse_args()
    if not __debug__ or os.name != "posix" or min(args.turns, args.samples) < 1:
        parser.error("requires unoptimized Python on Unix and positive sample counts")
    asyncio.run(main(args))

#!/usr/bin/env python3
"""Long TUI sessions and recovery checks with a private HOME and a loopback model."""
import argparse
import asyncio
import fcntl
import json
import os
import re
from pathlib import Path
import statistics
import struct
import subprocess
import tempfile
import termios
import time

from stability import BINARY, Fixture, delta, response
from verify_automation import tool
from terminal_fixture import pty_process


async def wait_text(fd, marker, timeout=12):
    """Wait on PTY readability, without counting polling delays as render time."""
    loop = asyncio.get_running_loop()
    ready = asyncio.Event()
    loop.add_reader(fd, ready.set)
    buffer = bytearray()
    deadline = loop.time() + timeout
    # Wide glyphs may be separated by cursor-position sequences in a diff.
    def seen():
        if marker in buffer:
            return True
        if not marker.isascii() or b" " in marker:
            cleaned = re.sub(rb"\x1b\[[0-9;?]*[a-zA-Z]", b"", buffer)
            return marker.replace(b" ", b"") in cleaned.replace(b" ", b"")
        return False
    try:
        while not seen():
            await asyncio.wait_for(ready.wait(), deadline - loop.time())
            ready.clear()
            try:
                data = os.read(fd, 65536)
            except BlockingIOError:
                continue
            assert data
            buffer.extend(data)
            assert b"fixture-only" not in buffer
            if len(buffer) > 256 * 1024:
                del buffer[:-65536]
    finally:
        loop.remove_reader(fd)


async def startup(fd):
    await wait_text(fd, b"\x1b[?u")
    os.write(fd, b"\x1b[?1;2c")


async def quit_tui(proc, fd):
    os.write(fd, b"/quit\r")
    await wait_text(fd, b"\x1b[?1049l", timeout=5)
    await asyncio.wait_for(proc.wait(), 5)
    assert proc.returncode == 0


def rss(pid):
    return int(subprocess.check_output(["ps", "-o", "rss=", "-p", str(pid)]))


async def resident_buffer(fx):
    # Whitespace is valid before a JSON line. It isolates the lifetime of the
    # input buffer without allocating an equally large model or session.
    async with fx.process("serve") as proc:
        sizes = []
        for i, size in enumerate((0, 16 * 1024 * 1024, 0, 16 * 1024 * 1024, 0)):
            proc.stdin.write(b" " * size + json.dumps(dict(id=i, method="status")).encode() + b"\n")
            await proc.stdin.drain()
            reply = json.loads(await asyncio.wait_for(proc.stdout.readline(), 10))
            assert reply["id"] == i and reply["result"]["ready"]
            await asyncio.sleep(.15)
            sizes.append(rss(proc.pid))
        rest, _ = await asyncio.wait_for(proc.communicate(), 5)
        assert proc.returncode == 0 and not rest
        print("serve status: before and two pairs of 16 MiB / normal lines (KiB)", sizes)


async def history(fx, turns):
    log = fx.data / "sessions" / "long.jsonl"
    log.parent.mkdir(exist_ok=True)
    with log.open("w") as stream:
        def append(row):
            stream.write(json.dumps(row, ensure_ascii=False) + "\n")
        append(dict(record="started", meta=dict(id="long", created_at="2026-12-01T00:00:00Z")))
        for i in range(turns):
            question = f"REQUEST-{i:06} 核对第 {i} 次检查结果"
            body = "".join(f"- **Step {j}**: 检查 `module_{i}` 的状态并记录变更。 Result {i*j}\n"
                           for j in range(1, 11))
            append(dict(record="message", message=dict(role="user", content=question)))
            append(dict(record="message", message=dict(role="assistant", content=body + f"\nRESULT-{i:06}")))
    end = f"RESULT-{turns-1:06}".encode()
    head = b"REQUEST-000000"
    before = log.stat().st_size
    started = time.monotonic()
    async with pty_process(fx, ("--session", "long")) as (fd, proc):
        await startup(fd)
        await wait_text(fd, end)
        loaded = time.monotonic() - started
        await asyncio.sleep(.2)
        initial = rss(proc.pid)
        def drain():
            count = 0
            while True:
                try:
                    data = os.read(fd, 65536)
                    if not data:
                        return count
                    count += len(data)
                except BlockingIOError:
                    return count
        drain()
        await asyncio.sleep(1.1)
        idle_bytes = drain()
        latencies = []
        for _ in range(6):
            for code, label in ((b"\x1b[1;5H", head), (b"\x1b[1;5F", end)):
                start = time.monotonic()
                os.write(fd, code)
                await wait_text(fd, label)
                latencies.append((time.monotonic() - start) * 1000)
        for width in (82, 128):
            fcntl.ioctl(fd, termios.TIOCSWINSZ, struct.pack("HHHH", 36, width, 0, 0))
            await asyncio.sleep(.25)
            os.write(fd, b"\x1b[1;5H")
            await wait_text(fd, head)
            os.write(fd, b"\x1b[1;5F")
            await wait_text(fd, end)
        await asyncio.sleep(.2)
        print(f"history turns={turns} bytes={before} idle_bytes={idle_bytes} initial_kib={initial} final_kib={rss(proc.pid)} "
              f"startup_ms={loaded*1000:.1f} jump_median_ms={statistics.median(latencies):.2f} "
              f"jump_max_ms={max(latencies):.2f}", flush=True)
        await quit_tui(proc, fd)
    assert log.stat().st_size == before and not fx.requests


class Work(Fixture):
    def setup(self, port, retries, lang="en"):
        self.configure(port)
        path = self.data / "config.json"
        cfg = json.loads(path.read_text())
        cfg["policy"].update(no_progress_limit=2, require_confirmation_tools=[])
        cfg["ui"] = {"language": lang}
        cfg["retry"].update(max_retries=retries, max_delay_ms=1600)
        path.write_text(json.dumps(cfg))

    async def reply(self, key, reader, writer):
        if key == "checklist":
            self.mode = key
            self.steps = 0
            writer.write(tool("create-review", "todo", action="add", content="review artifact"))
        elif key in ("stalled", "advance"):
            self.mode = key
            self.steps = 0
            writer.write(tool("first", "todo", action="add", content="finish report"))
        elif key.startswith("继续，按 todo"):
            self.steps += 1
            system = "\n".join(m["content"] for m in self.last_messages if m["role"] == "system")
            self.focus.append("focus on todo #1 first" in system)
            self.warned.append("last continuation did not advance" in system)
            if self.mode == "checklist":
                if self.steps == 1:
                    assert "focus on todo #2 first" in system
                    writer.write(tool("apply", "write", path="artifact.txt", content="checked"))
                else:
                    assert self.steps == 2 and "focus on todo #1 first" in system
                    assert "artifact written" in system
                    writer.write(tool("inspect", "read", path="artifact.txt"))
            elif self.mode == "advance" and self.steps == 3:
                writer.write(tool("finish", "todo", action="update", id=1, status="done", note="checked"))
            else:
                value = "original" if self.steps == 1 or self.mode == "stalled" else "updated"
                writer.write(tool("w" + str(self.steps), "write", path="report.txt", content=value))
        elif key == "incomplete":
            writer.write(response(delta("PARTIAL_42"), missing=2048))
            await writer.drain()
            await asyncio.sleep(.1)
        else:
            await super().reply(key, reader, writer)

    def tool_step(self, message):
        uid = message["tool_call_id"]
        if uid == "create-review":
            return tool("create-edit", "todo", action="add", content="implement artifact")
        if uid == "create-edit":
            return tool("prioritize", "todo", action="update", id=2, status="in_progress")
        if uid == "apply":
            return tool("written", "todo", action="update", id=2, status="done", note="artifact written")
        if uid == "inspect":
            assert "checked" in message["content"]
            return tool("reviewed", "todo", action="update", id=1, status="done", note="read back")
        return response(delta("STEP DONE") + b"data: [DONE]\n\n")

    async def checklist(self):
        self.focus, self.warned = [], []
        folder = self.work / ".baiji"
        folder.mkdir(exist_ok=True)
        (folder / "verify.json").write_text(json.dumps({"commands": ["grep -qx checked artifact.txt"]}))
        # --yes is scoped to this generated project and pre-defined local responses.
        async with self.process("-e", "checklist", "--continue-until-done", "--verify", "--yes", "--json") as proc:
            raw, err = await asyncio.wait_for(proc.communicate(), 20)
        assert proc.returncode == 0, (proc.returncode, err[-200:], raw[-400:])
        report = json.loads(raw)
        assert report["task"]["done"] == report["task"]["total"] == 2
        assert report["verification"]["status"] == "passed"
        assert report["verification"]["passed"] == report["verification"]["planned"] == 1
        assert self.steps == 2 and self.focus == [False, True] and not any(self.warned)
        print("Checklist: in-progress priority, saved evidence, read-back and final verification passed")

    async def complex_task(self, mode):
        self.focus, self.warned = [], []
        target = self.work / "report.txt"
        target.write_text("original")
        before = set(self.sessions())
        async with self.process("-e", mode, "--continue-until-done") as proc:
            await asyncio.wait_for(proc.communicate(), 20)
        log, = set(self.sessions()) - before
        state = [r["state"] for r in map(json.loads, log.read_bytes().splitlines()) if r["record"] == "task"][-1]
        if mode == "stalled":
            assert proc.returncode == 1 and state["blocker"] == "no_progress", state
            assert self.steps == state["stagnant_runs"] == 2 and target.read_text() == "original"
        else:
            assert proc.returncode == 0 and state["status"] == "completed", state
            assert self.steps == 3 and target.read_text() == "updated"
        assert all(self.focus) and self.warned == [False, True, False][:self.steps], (self.focus, self.warned)
        print(f"{mode}: follow-ups={self.steps} state={state['status']} focus and progress checks passed")


async def recover(fx, port):
    for lang, label in (("en", b"Retry 1 in"), ("zh", "秒后第 1 次重试".encode())):
        fx.setup(port, 1, lang)
        fx.requests.clear()
        async with pty_process(fx, ()) as (fd, proc):
            await startup(fd)
            os.write(fd, b"throttle\r")
            await wait_text(fd, label)
            await wait_text(fd, b"OK-throttle")
            await quit_tui(proc, fd)
        assert len(fx.requests["throttle"]) == 2
    # Esc during backoff must never dispatch another request.
    fx.setup(port, 1)
    fx.requests.clear()
    async with pty_process(fx, ()) as (fd, proc):
        await startup(fd)
        os.write(fd, b"throttle\r")
        await wait_text(fd, b"Retry 1 in")
        os.write(fd, b"\x1b")
        await wait_text(fd, b"cancelled")
        await asyncio.sleep(1.8)
        assert len(fx.requests["throttle"]) == 1
        os.write(fd, b"auth\r")
        await wait_text(fd, b"Authentication failed")
        await quit_tui(proc, fd)
    assert len(fx.requests["auth"]) == 1
    fx.setup(port, 0)
    before = set(fx.sessions())
    async with pty_process(fx, ()) as (fd, proc):
        await startup(fd)
        os.write(fd, b"incomplete\r")
        await wait_text(fd, b"/continue")
        assert len(fx.requests["incomplete"]) == 1
        log, = set(fx.sessions()) - before
        assert b"PARTIAL_42" not in log.read_bytes()
        os.write(fd, b"/continue\r")
        await wait_text(fd, b"OK-Continue")
        # Another process appends a completed turn. The original UI must
        # report that the session changed before it can submit more work.
        async with fx.process("--session", log.stem, "-e", "other-client") as other:
            await asyncio.wait_for(other.communicate(), 10)
        assert other.returncode == 0
        os.write(fd, b"stale-question\r")
        await wait_text(fd, b"/resume ")
        assert not fx.requests["stale-question"]
        os.write(fd, f"/resume {log.stem}\r".encode())
        # Match the selected row, not the title of a still loading dialog.
        await wait_text(fd, "▸ ".encode() + log.stem.encode())
        os.write(fd, b"\r")
        await wait_text(fd, b"switched session")
        os.write(fd, b"after-reload\r")
        await wait_text(fd, b"OK-after-reload")
        await quit_tui(proc, fd)
    assert b"stale-question" not in log.read_bytes()
    assert b"after-reload" in log.read_bytes() and len(fx.requests["after-reload"]) == 1
    print("Bilingual retry, cancellation during backoff, auth, partial stream, resume and conflict reload passed")


async def main(args):
    with tempfile.TemporaryDirectory(prefix="baiji-polish-") as tmp:
        fx = Work(Path(tmp).resolve(), args.binary.resolve())
        async with await asyncio.start_server(fx.handle, "127.0.0.1", 0) as server:
            fx.configure(server.sockets[0].getsockname()[1])
            await resident_buffer(fx)
            await history(fx, args.turns)
            if not args.history_only:
                port = server.sockets[0].getsockname()[1]
                fx.setup(port, 0)
                for mode in ("stalled", "advance"):
                    await fx.complex_task(mode)
                await fx.checklist()
                await recover(fx, port)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=BINARY)
    parser.add_argument("--history-only", action="store_true")
    parser.add_argument("--turns", type=int, default=6000)
    args = parser.parse_args()
    if not __debug__ or os.name != "posix" or args.turns < 20:
        parser.error("requires unoptimized Python on Unix and at least 20 turns")
    asyncio.run(main(args))

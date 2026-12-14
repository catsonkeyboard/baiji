#!/usr/bin/env python3
"""Opt-in release tests with a temporary loopback provider. No real credentials."""
import argparse
import asyncio
import hashlib
import json
import os
import re
import shutil
import subprocess
import tempfile
import time
from collections import defaultdict
from contextlib import asynccontextmanager
from pathlib import Path

BINARY = Path(__file__).resolve().parents[1] / "target/release/baiji"


def delta(text):
    return frame({"content": text})


def frame(change, finish=None):
    event = {"choices": [{"index": 0, "delta": change, "finish_reason": finish}]}
    return b"data: " + json.dumps(event).encode() + b"\n\n"


def response(body, status=200, *, extra="", missing=0, mime="text/event-stream"):
    head = (f"HTTP/1.1 {status} Test\r\nContent-Type: {mime}\r\n"
            f"Content-Length: {len(body) + missing}\r\nConnection: close\r\n{extra}\r\n")
    return head.encode() + body


class Fixture:
    def __init__(self, root, binary=BINARY):
        self.binary = binary
        self.last_messages = []
        self.work = root / "project"
        self.work.mkdir(parents=True)
        self.home = root / "home"
        self.data = self.home / ".baiji"
        self.data.mkdir(parents=True)
        self.requests = defaultdict(list)
        self.tool_outputs = {}
        self.active = self.peak = 0

    def configure(self, port):
        # 固定回环地址、合成凭证和模型，完全隔离个人配置与项目指令。
        cfg = {
            "vendor": "openai", "model": "fixture-1", "api_key": "fixture-only",
            "protocol": "chat", "base_url": f"http://127.0.0.1:{port}/v1",
            "max_turns": 6, "max_tokens": 1024, "policy": {"max_tool_output_bytes": 2048},
            "retry": {"max_retries": 2, "base_delay_ms": 40, "max_delay_ms": 320},
            "compaction": {"enabled": True, "max_estimated_tokens": 1536, "keep_recent_turns": 3},
            "external_agents": [],
        }
        (self.data / "config.json").write_text(json.dumps(cfg))

    @asynccontextmanager
    async def process(self, *args):
        env = dict(HOME=str(self.home), PATH="/usr/bin:/bin", NO_PROXY="*", no_proxy="*",
                   BAIJI_AGENTS_MD="off", BAIJI_SKILLS="off", BAIJI_WEB="off", BAIJI_HOOKS="off")
        proc = await asyncio.create_subprocess_exec(
            self.binary, *args, cwd=self.work, env=env, stdin=asyncio.subprocess.PIPE,
            stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE)
        try:
            yield proc
        finally:
            if proc.returncode is None:
                proc.kill()
                await proc.wait()

    async def handle(self, reader, writer):
        try:
            headers = await reader.readuntil(b"\r\n\r\n")
            if headers.startswith(b"GET /v1/models "):
                writer.write(response(b'{"data":[{"id":"fixture-1","context_length":8192}]}',
                                      mime="application/json"))
            elif headers.startswith(b"POST /v1/chat/completions "):
                length = int(re.search(rb"(?im)^content-length:\s*(\d+)", headers)[1])
                req = json.loads(await reader.readexactly(length))
                self.last_messages = req["messages"]
                last = self.last_messages[-1]
                if last["role"] == "tool" or last["content"] == "large":
                    writer.write(self.tool_step(last))
                else:
                    key = last["content"]
                    self.requests[key].append(time.monotonic())
                    await self.reply(key, reader, writer)
            else:
                writer.write(response(b"{}", 404))
            await writer.drain()
        except (ConnectionError, asyncio.IncompleteReadError):
            pass
        finally:
            writer.close()

    async def reply(self, key, reader, writer):
        attempt = len(self.requests[key])
        if key == "throttle" and attempt == 1:
            writer.write(response(b"{}", 429, extra="Retry-After: 5\r\n"))
        elif key in ("bad", "auth", "exhaust") or (key == "retry" and attempt < 3):
            writer.write(response(b"{}", {"bad": 400, "auth": 401}.get(key, 503)))
        elif key == "disconnect" and attempt == 1:
            writer.transport.abort()
        elif key in ("truncated", "idle", "crash") and attempt == 1:
            # 先发出可见的增量，再提前关连接、等待读取超时或由测试中止 CLI。
            writer.write(response(delta("DISCARD"), missing=4096))
            await writer.drain()
            if key == "truncated":
                await asyncio.sleep(0.1)
            else:
                await asyncio.wait_for(reader.read(1), 210)
        else:
            self.active += 1
            self.peak = max(self.peak, self.active)
            try:
                await asyncio.sleep(0.025)
                writer.write(response(delta("OK-" + key) + b"data: [DONE]\n\n"))
            finally:
                self.active -= 1

    async def check_request(self, key, attempts, code=0, *options):
        async with self.process("--plan", "-e", key, *options) as proc:
            out, err = await asyncio.wait_for(proc.communicate(), 215 if key == "idle" else 15)
        times = self.requests[key]
        assert proc.returncode == code and len(times) == attempts, (key, proc.returncode, len(times))
        if not code:
            assert out.endswith(f"OK-{key}\n".encode()), key
        if key in ("truncated", "idle"):
            assert b"stream reset" in err and b"DISCARD" in out
        if key == "throttle":
            assert 0.30 <= times[1] - times[0] < 4, "Retry-After cap"
        if key == "idle":
            assert times[1] - times[0] >= 179, "early timeout"
        print(key, "exit", code, "attempts at ms", [round((t - times[0]) * 1000) for t in times])

    async def crash(self):
        # 仅中止本测试创建的子进程；随后向独立会话追加截断的 UTF-8 尾行。
        async with self.process("--plan", "-e", "crash") as proc:
            assert await asyncio.wait_for(proc.stdout.readexactly(7), 15) == b"DISCARD"
            proc.kill()
            await proc.wait()
        file, = self.sessions()
        assert b"crash" in file.read_bytes()
        with file.open("ab") as writer:
            writer.write(b'{"record":"message","message":{"role":"assistant","content":"\xe7\x94')
        before = file.read_bytes()
        await self.check_request("resume", 1, 0, "--session", file.stem)
        raw = file.read_bytes()
        assert raw.startswith(before + b"\n")
        assert b"OK-resume" in raw and b"DISCARD" not in raw

    def tool_step(self, message):
        # 使用模型实际收到的句柄，验证跨轮次 read → expand → read。
        def call(name, uid, **args):
            function = dict(name=name, arguments=json.dumps(args))
            tool = dict(index=0, id=uid, type="function", function=function)
            return response(frame({"tool_calls": [tool]}) + frame({}, "tool_calls") + b"data: [DONE]\n\n")

        if message["role"] == "user":
            return call("read", "preview", path="large.txt")
        uid = message["tool_call_id"]
        self.tool_outputs[uid] = message["content"]
        if uid == "preview":
            match = re.search(r"ctx:[a-f0-9]{16}", message["content"])
            if not match:
                return response(b"{}", 400)
            return call("expand", "page", handle=match[0], offset=3, limit=1)
        if uid == "page":
            return call("read", "limit", path="above-limit.txt", offset=1, limit=1)
        return response(delta("END") + b"data: [DONE]\n\n")

    async def large_file(self):
        # 让首行超过预览预算，再从落盘内容中取回带多字节字符的下一行。
        marker = "世界TAIL-SAFE0123456789abcdefghijklmno"
        text = "0123456789abcdef" * 54000 + "\n" + marker + "\n" + "a\n" * 38
        (self.work / "large.txt").write_text(text, encoding="utf-8")
        (self.work / "above-limit.txt").write_bytes(b"a" * (1024 * 1024 + 1))
        async with self.process("--plan", "-e", "large") as proc:
            out, _ = await asyncio.wait_for(proc.communicate(), 20)
        assert proc.returncode == 0 and out.strip() == b"END"
        assert marker not in self.tool_outputs["preview"]
        assert marker in self.tool_outputs["page"]
        assert "too large" in self.tool_outputs["limit"]
        print("read / expand / size limit passed")

    def sessions(self):
        return list((self.data / "sessions").glob("*.jsonl"))

    async def upgrade(self, previous):
        """Exercise both a binary rollback and a separate restored copy of the old data."""
        candidate = self.binary
        cfg = (self.data / "config.json").read_bytes()
        key = hashlib.sha256(os.fsencode(self.work.resolve())).hexdigest()[:8]
        memory = self.data / "memory" / f"project-{key}.jsonl"
        memory.parent.mkdir()
        entries = [dict(kind="fact", fact=fact, learned_at="2020-01-01T00:00:00+00:00",
                        valid_until=expiry, source="agent") for fact, expiry in [
            ("QA-ACTIVE-3141", "2099-01-01T08:00:00+08:00"),
            ("QA-EXPIRED-3141", "2021-01-01T00:00:00Z"),
        ]]
        memory.write_text(json.dumps(entries[0]) + "\n")
        self.binary = previous
        await self.check_request("before", 1)
        # 模拟旧版关闭后有一条记忆到期。旧版读取时会清理过期项，候选版只读。
        with memory.open("a") as stream:
            stream.write(json.dumps(entries[1]) + "\n")
        raw = memory.read_bytes()
        session, = self.sessions()
        backup = self.work.parent / "backup"
        shutil.copytree(self.home, backup)
        for binary, prompt, expected in [
            (candidate, "upgrade", ["OK-before"]),
            (previous, "rollback", ["OK-before", "OK-upgrade"]),
            (previous, "restored", ["OK-before"]),
        ]:
            if prompt == "restored":
                # 从快照另建副本，绝不回写备份，也不覆盖新会话。
                self.home = self.work.parent / "restored"
                shutil.copytree(backup, self.home)
                self.data = self.home / ".baiji"
            self.binary = binary
            log = self.data / "sessions" / session.name
            before = log.read_bytes()
            await self.check_request(prompt, 1, 0, "--session", session.stem)
            history = [m["content"] for m in self.last_messages if m["role"] == "assistant"]
            assert history == expected, prompt
            system = "".join(m["content"] for m in self.last_messages if m["role"] == "system")
            assert "QA-ACTIVE-3141" in system and "QA-EXPIRED-3141" not in system
            assert log.read_bytes().startswith(before) and list(self.sessions()) == [log]
            assert (self.data / "config.json").read_bytes() == cfg
            current = (self.data / "memory" / memory.name).read_bytes()
            if binary == candidate:
                assert current == raw
            else:
                assert [json.loads(line) for line in current.splitlines()] == entries[:1]
        assert (backup / ".baiji" / "memory" / memory.name).read_bytes() == raw
        assert b"OK-rollback" in session.read_bytes() and b"OK-restored" not in session.read_bytes()
        print("upgrade, binary rollback and independent snapshot restore passed")

    async def soak(self, rounds, period, fixed_history=False, idle_seconds=0):
        sessions = {}
        seeds = {}
        start = time.monotonic()
        async with self.process("serve") as proc:
            for step in range(rounds):
                # 四路同时运行，交替使用两组会话。每轮都核对返回路由与终态。
                ids = {f"t{step}_{j}": j + 4 * (step % 2) for j in range(4)}
                for key, lane in ids.items():
                    if lane in seeds:
                        # 上一轮已收到终态。只还原临时目录中本测试创建的单轮会话。
                        path, seed = seeds[lane]
                        path.write_bytes(seed)
                    params = dict(runId=key, cwd=str(self.work), sessionId=sessions.get(lane), prompt=key)
                    request = dict(id=key, method="run/start", params=params)
                    proc.stdin.write(json.dumps(request).encode() + b"\n")
                await proc.stdin.drain()
                pending, text = set(ids), {}
                while pending:
                    item = json.loads(await asyncio.wait_for(proc.stdout.readline(), 15))
                    if "id" in item:
                        key = item["id"]
                        assert key in pending and key not in text
                        sid = item["result"]["sessionId"]
                        assert re.fullmatch(r"[a-zA-Z0-9_]+", sid)
                        assert sessions.setdefault(ids[key], sid) == sid
                        text[key] = ""
                        continue
                    key, event = item["params"]["runId"], item["params"]["event"]
                    assert key in pending and key in text
                    if event["type"] == "text_delta":
                        text[key] += event["text"]
                    elif event["type"] == "completed":
                        assert text[key] == event["answer"] == "OK-" + key
                        assert len(self.requests[key]) == 1
                        pending.remove(key)
                    else:
                        assert event["type"] == "turn_started", event["type"]
                if fixed_history:
                    for key, lane in ids.items():
                        path = self.data / "sessions" / (sessions[lane] + ".jsonl")
                        assert path.resolve().parent == (self.data / "sessions").resolve()
                        raw = path.read_bytes()
                        expected = ["OK-" + key]
                        if lane in seeds:
                            assert raw.startswith(seeds[lane][1])
                            expected.insert(0, f"OK-t{lane // 4}_{lane % 4}")
                        else:
                            seeds[lane] = (path, raw)
                        assert assistant_replies(raw) == expected
                if step == 0 or (step + 1) % 30 == 0 or step + 1 == rounds:
                    sample(proc.pid, step + 1, start)
                await asyncio.sleep(max(0, start + (step + 1) * period - time.monotonic()))
            if idle_seconds:
                await asyncio.sleep(idle_seconds)
                sample(proc.pid, "idle", start)
                proc.stdin.write(b'{"id":"probe","method":"status"}\n')
                await proc.stdin.drain()
                probe = json.loads(await asyncio.wait_for(proc.stdout.readline(), 5))
                assert probe["id"] == "probe" and probe["result"]["ready"]
            proc.stdin.close()
            extra, err = await asyncio.wait_for(proc.communicate(), 8)
            assert proc.returncode == 0 and not extra and not err
        assert len(set(sessions.values())) == 8
        summaries = 0
        for lane, sid in sessions.items():
            file = self.data / "sessions" / (sid + ".jsonl")
            raw = file.read_bytes()
            summaries += sum(json.loads(line)["record"] == "summary" for line in raw.splitlines())
            if not fixed_history:
                assert assistant_replies(raw) == [f"OK-t{i}_{lane % 4}" for i in range(lane // 4, rounds, 2)]
        print("runs", rounds * 4, "sessions", len(sessions), "peak", self.peak, "summaries", summaries)


def assistant_replies(raw):
    rows = (json.loads(line) for line in raw.splitlines())
    return [row["message"]["content"] for row in rows
            if row.get("message", {}).get("role") == "assistant"]


def sample(pid, step, start):
    rss = int(subprocess.check_output(["ps", "-o", "rss=", "-p", str(pid)]))
    fds = "n/a"
    if shutil.which("lsof"):
        files = subprocess.check_output(["lsof", "-nP", "-a", "-p", str(pid), "-Ff"])
        fds = len(re.findall(rb"(?m)^f\d+$", files))
    print("step", step, "s", round(time.monotonic() - start, 1), "rssKiB", rss, "fds", fds, flush=True)


async def main(args):
    with tempfile.TemporaryDirectory(prefix="baiji-stability-") as tmp:
        fx = Fixture(Path(tmp), args.binary)
        async with await asyncio.start_server(fx.handle, "127.0.0.1", 0) as server:
            fx.configure(server.sockets[0].getsockname()[1])
            await fx.crash()
            await fx.large_file()
            for case in ("throttle", "disconnect", "truncated"):
                await fx.check_request(case, 2)
            await fx.check_request("retry", 3)
            await fx.check_request("exhaust", 3, 1)
            for case in ("bad", "auth"):
                await fx.check_request(case, 1, 1)
            if args.idle_timeout:
                await fx.check_request("idle", 2)
            assert all(b"DISCARD" not in path.read_bytes() for path in fx.sessions())
            if args.rounds:
                await fx.soak(args.rounds, args.period, args.fixed_history, args.idle_seconds)
        if args.previous:
            upgrade = Fixture(Path(tmp) / "migration", args.binary)
            async with await asyncio.start_server(upgrade.handle, "127.0.0.1", 0) as server:
                upgrade.configure(server.sockets[0].getsockname()[1])
                await upgrade.upgrade(args.previous)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=lambda s: Path(s).resolve(), default=BINARY)
    parser.add_argument("--previous", type=lambda s: Path(s).resolve(), help="trusted baseline CLI for upgrade tests")
    parser.add_argument("--idle-timeout", action="store_true", help="include the 180 s idle stream")
    parser.add_argument("--rounds", type=int, default=0, help="run four parallel requests per round")
    parser.add_argument("--fixed-history", action="store_true", help="reuse a one-turn history for each session")
    parser.add_argument("--idle-seconds", type=int, default=0, help="resample and probe after this idle interval")
    parser.add_argument("--period", type=float, default=1, help="seconds between batch starts")
    args = parser.parse_args()
    if not __debug__ or os.name != "posix" or not args.binary.is_file():
        parser.error("requires unoptimized Python on Unix and a release build of baiji")
    if args.previous and (not args.previous.is_file() or args.previous.samefile(args.binary)):
        parser.error("select a separate previous baiji executable")
    if args.rounds < 0 or args.rounds == 1 or not 0 <= args.period <= 60:
        parser.error("use 0 or at least 2 rounds, with a period between 0 and 60")
    if args.idle_seconds < 0 or (args.fixed_history or args.idle_seconds) and not args.rounds:
        parser.error("fixed history and idle sampling require --rounds and a nonnegative idle interval")
    asyncio.run(main(args))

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
                self.last_model = req["model"]
                self.last_tools = req.get("tools", [])
                self.last_effort = req.get("reasoning_effort")
                self.last_messages = req["messages"]
                last = self.last_messages[-1]
                if last["role"] == "tool" or last["content"] == "large":
                    await self.tool_reply(last, writer)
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

    async def tool_reply(self, last, writer):
        writer.write(self.tool_step(last))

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
        async with self.process("session", "summary", file.stem, "--json") as proc:
            out, _ = await asyncio.wait_for(proc.communicate(), 15)
        assert json.loads(out)["task"]["status"] == "interrupted" and file.read_bytes() == before
        await self.check_request("resume", 1, 0, "--session", file.stem)
        raw = file.read_bytes()
        assert raw.startswith(before + b"\n")
        assert b"OK-resume" in raw and b"DISCARD" not in raw

        # 最新会话仍是同一条受损后恢复的日志，且上轮回答已进入新请求。
        await self.check_request("continued", 1, 0, "--continue")
        assert self.sessions() == [file] and file.read_bytes().startswith(raw)
        history = [m["content"] for m in self.last_messages if m["role"] == "assistant"]
        assert history[-1] == "OK-resume"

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


class TaskGuardFixture(Fixture):
    """A deterministic loop, a usage overrun and a chain with no todo progress."""
    def call(self, tool, args, overrun=False):
        self.calls += 1
        fn = dict(name=tool, arguments=json.dumps(args))
        item = dict(index=0, id=f"tool-{self.calls}", type="function", function=fn)
        data = frame({"tool_calls": [item]}) + frame({}, "tool_calls")
        if overrun:
            data += b'data: {"choices":[],"usage":{"prompt_tokens":500000,"completion_tokens":10,"total_tokens":500010}}\n\n'
        return response(data + b"data: [DONE]\n\n")

    async def reply(self, key, reader, writer):
        if key == "repeat":
            writer.write(self.call("read", {"path": "sample.txt"}))
        elif key == "overrun":
            writer.write(self.call("write", {"path": "never.txt", "content": "bad"}, overrun=True))
        elif key == "stuck":
            writer.write(self.call("todo", {"action": "add", "content": "pending"}))
        else:
            writer.write(response(delta("still waiting") + b"data: [DONE]\n\n"))

    def tool_step(self, last):
        if self.mode == "repeat":
            return self.call("read", {"path": "sample.txt"})
        return response(delta("initial response") + b"data: [DONE]\n\n")

    async def check_guard(self, mode, blocker):
        self.mode, self.calls = mode, 0
        cfg_file = self.data / "config.json"
        cfg = json.loads(cfg_file.read_text())
        cfg["policy"].update(max_task_tokens=200000, no_progress_limit=2,
                             repeated_tool_limit=3, require_confirmation_tools=[])
        cfg_file.write_text(json.dumps(cfg))
        (self.work / "sample.txt").write_text("unchanged")
        before = set(self.sessions())
        async with self.process("-e", mode, "--continue-until-done") as proc:
            _, err = await asyncio.wait_for(proc.communicate(), 15)
        assert proc.returncode == 1, (mode, proc.returncode, err[-300:])
        log, = set(self.sessions()) - before
        rows = [json.loads(line) for line in log.read_text().splitlines()]
        state = [row["state"] for row in rows if row["record"] == "task"][-1]
        assert state["status"] == "blocked" and state["blocker"] == blocker, state
        if mode == "repeat":
            assert self.calls == 3
            messages = [row["message"] for row in rows if row["record"] == "message"]
            assert sum(m["role"] == "tool" for m in messages) == 3
        if mode == "overrun":
            assert not (self.work / "never.txt").exists()
        if mode == "stuck":
            assert state["stagnant_runs"] == 2 and state["turns"] == 4
        print(mode, blocker, "passed")


async def check_task_guards(root, binary):
    fx = TaskGuardFixture(Path(root) / "task-guards", binary)
    async with await asyncio.start_server(fx.handle, "127.0.0.1", 0) as server:
        fx.configure(server.sockets[0].getsockname()[1])
        for mode, blocker in [("repeat", "repeated_tools"), ("overrun", "token_limit"), ("stuck", "no_progress")]:
            await fx.check_guard(mode, blocker)


class RecoveryFixture(Fixture):
    """Verify the explicit resume path across separate CLI processes."""

    async def reply(self, key, reader, writer):
        if key == "start-task":
            args = {"action": "add", "content": "resume-step"}
        else:
            assert key.startswith("Continue the saved task")
            system = "".join(m["content"] for m in self.last_messages if m["role"] == "system")
            assert "resume-step" in system
            args = {"action": "update", "id": 1, "status": "done"}
        fn = dict(name="todo", arguments=json.dumps(args))
        call = dict(index=0, id=args["action"], type="function", function=fn)
        writer.write(response(frame({"tool_calls": [call]}) + frame({}, "tool_calls") + b"data: [DONE]\n\n"))

    def tool_step(self, message):
        return response(delta("SAVED-" + message["tool_call_id"]) + b"data: [DONE]\n\n")

    async def check_recovery(self):
        async with self.process("-e", "start-task") as proc:
            out, _ = await asyncio.wait_for(proc.communicate(), 15)
        assert proc.returncode == 0 and b"SAVED-add" in out
        log, = self.sessions()
        before = log.read_bytes()
        async with self.process("session", "summary", log.stem, "--json") as proc:
            out, _ = await asyncio.wait_for(proc.communicate(), 15)
        task = json.loads(out)["task"]
        assert task["paused"] and task["status"] == "pending" and task["next"] == "resume-step"
        assert log.read_bytes() == before and len(self.requests) == 1
        async with self.process("--continue", "-e", "/continue") as proc:
            out, _ = await asyncio.wait_for(proc.communicate(), 15)
        assert proc.returncode == 0 and b"SAVED-update" in out
        after = log.read_bytes()
        assert self.sessions() == [log] and after.startswith(before)
        rows = [json.loads(line) for line in after.splitlines()]
        assert [r["state"]["status"] for r in rows if r["record"] == "task"][-1] == "completed"
        assert [r["items"] for r in rows if r["record"] == "todo"][-1][0]["status"] == "done"
        requests = sum(map(len, self.requests.values()))
        async with self.process("--session", log.stem, "-e", "/continue") as proc:
            await asyncio.wait_for(proc.communicate(), 15)
        assert proc.returncode == 1 and sum(map(len, self.requests.values())) == requests
        assert log.read_bytes() == after
        print("task recovery: read-only progress, explicit continuation, no repeated work passed")


class GitApprovalFixture(Fixture):
    """The ordinary --yes shortcut cannot stand in for a Git decision."""
    async def reply(self, key, reader, writer):
        args = json.dumps({"command": "git branch demo"})
        call = dict(index=0, id="git-approval", type="function",
                    function=dict(name="bash", arguments=args))
        writer.write(response(frame({"tool_calls": [call]}) + frame({}, "tool_calls") + b"data: [DONE]\n\n"))

    def tool_step(self, message):
        self.tool_outputs[message["tool_call_id"]] = message["content"]
        return response(delta("done"))

    async def check_git(self):
        cfg = self.data / "config.json"
        body = json.loads(cfg.read_text())
        body["policy"].update(require_confirmation_tools=[], trusted_commands=["git branch"])
        cfg.write_text(json.dumps(body))
        async with self.process("-e", "branch", "--yes") as proc:
            _, err = await asyncio.wait_for(proc.communicate(), 15)
        assert proc.returncode == 2 and "interactive approval" in self.tool_outputs["git-approval"], err
        print("Git action requires independent approval despite --yes and trusted prefix")


class VerificationFixture(Fixture):
    """Isolated check that fails once and requires a new model run."""
    async def reply(self, key, reader, writer):
        # A two-turn repair gets a budget notice as the final user message.
        if key.startswith("[system notice] FINAL TURN"):
            writer.write(response(delta("ANSWER-DONE")))
            return
        if key.startswith("[system notice] You have ONE turn"):
            key = self.last_messages[-2]["content"]
        repair = key.startswith("Fix the failed verification")
        if repair:
            assert "SYNTHETIC-FAILURE" in key
            self.repairs += 1
        if key == "no-changes":
            writer.write(response(delta("no changes")))
            return
        body = "fixed" if repair and self.can_fix else "broken"
        args = json.dumps({"path": "task.txt", "content": body})
        call = dict(index=0, id=f"write{self.repairs}", type="function",
                    function=dict(name="write", arguments=args))
        writer.write(response(frame({"tool_calls": [call]}) + frame({}, "tool_calls") + b"data: [DONE]\n\n"))

    def tool_step(self, message):
        return response(delta("ANSWER-DONE"))

    def prepare_checks(self, limit=1):
        self.repairs = 0
        self.can_fix = True
        settings = self.data / "config.json"
        cfg = json.loads(settings.read_text())
        cfg["policy"].update(verify_repair_attempts=limit, require_confirmation_tools=[])
        settings.write_text(json.dumps(cfg))
        dest = self.work / ".baiji"
        dest.mkdir(exist_ok=True)
        command = "grep -qx fixed task.txt || { printf 'SYNTHETIC-FAILURE'; exit 1; }"
        (dest / "verify.json").write_text(json.dumps({"commands": [command, "printf checked > checked.txt"]}))

    async def check_verification(self):
        self.prepare_checks()
        async with self.process("-e", "no-changes", "--verify") as proc:
            out, err = await asyncio.wait_for(proc.communicate(), 15)
        assert proc.returncode == 2 and b"blocked" in err and b"no changes" in out
        assert not (self.work / "checked.txt").exists()
        async with self.process("-e", "start", "--verify", "--yes") as proc:
            out, err = await asyncio.wait_for(proc.communicate(), 15)
        assert proc.returncode == 0 and b"2/2 checks" in err and self.repairs == 1, (proc.returncode, err)
        assert out.count(b"ANSWER-DONE") == 2 and b"SYNTHETIC-FAILURE" not in out
        assert (self.work / "checked.txt").read_text() == "checked"
        assert (self.work / "task.txt").read_text() == "fixed"
        assert all(b"SYNTHETIC-FAILURE" not in p.read_bytes() for p in self.sessions())
        self.prepare_checks(9)
        self.can_fix = False
        async with self.process("-e", "unfixable", "--verify", "--yes") as proc:
            out, err = await asyncio.wait_for(proc.communicate(), 15)
        assert proc.returncode == 1 and b"failed" in err and self.repairs == 2, (proc.returncode, err)
        self.prepare_checks(2)
        self.can_fix = False
        settings = self.data / "config.json"
        cfg = json.loads(settings.read_text())
        cfg["policy"]["verify_repair_turns"] = 2
        settings.write_text(json.dumps(cfg))
        async with self.process("-e", "bounded", "--verify", "--yes") as proc:
            out, err = await asyncio.wait_for(proc.communicate(), 15)
        assert proc.returncode == 1 and self.repairs == 1 and out.count(b"ANSWER-DONE") == 2
        self.repairs = 0
        (self.work / ".baiji/verify.json").write_text(
            json.dumps({"commands": ["nonexistent_baiji_test_dependency"]}))
        async with self.process("-e", "env", "--verify", "--yes") as proc:
            _, err = await asyncio.wait_for(proc.communicate(), 15)
        assert proc.returncode == 1 and self.repairs == 0 and b"category environment" in err
        print("verification: approvals, repair turns, environment failures, recheck and history passed")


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
        await check_task_guards(tmp,args.binary)
        git = GitApprovalFixture(Path(tmp) / "git", args.binary)
        async with await asyncio.start_server(git.handle, "127.0.0.1", 0) as server:
            git.configure(server.sockets[0].getsockname()[1])
            await git.check_git()
        recovery = RecoveryFixture(Path(tmp) / "recovery", args.binary)
        async with await asyncio.start_server(recovery.handle, "127.0.0.1", 0) as server:
            recovery.configure(server.sockets[0].getsockname()[1])
            await recovery.check_recovery()
        verification = VerificationFixture(Path(tmp) / "verification", args.binary)
        async with await asyncio.start_server(verification.handle, "127.0.0.1", 0) as server:
            verification.configure(server.sockets[0].getsockname()[1])
            await verification.check_verification()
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

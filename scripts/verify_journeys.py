#!/usr/bin/env python3
"""Cross-client acceptance in private HOME directories with a loopback model."""

import argparse
import asyncio
import json
from pathlib import Path
import tempfile

from stability import BINARY, Fixture, RecoveryFixture, delta, response
from terminal_fixture import terminal
from verify_automation import tool


async def wizard(fx, action):
    config = fx.data / "config.json"
    secret = "synthetic-setup-key"
    reference = "$BAIJI_JOURNEY_KEY"
    concurrent = '{"model":"other-writer"}'

    async def interact(key, shown, raw):
        shown("Language")
        await key("\r")
        shown("Provider")
        # Select the API-key provider at the top of the list for this specific key-entry fixture.
        await key("\x1b[H")
        for label in ("Endpoint", "API key"):
            await key("\r")
            shown(label)
        missing = "$NOT_SET"
        await key(missing + "\r")
        shown("Check the key")
        await key("\x7f" * len(missing) + reference + "\r")
        shown("Model")
        await key("m")
        await key("demo-model\r")
        shown("Review")
        shown("Store only an environment variable reference")
        await key("\r")
        assert not config.exists()
        if action == "conflict":
            config.write_text(concurrent)
            await key("s")
            shown("Configuration changed")
        await key("s" if action == "save" else "\x1b", 0.35)
        assert secret.encode() not in raw

    await terminal(fx, interact, args=("init",), quit_command=False,
                   exit_code=0 if action == "save" else 130, BAIJI_JOURNEY_KEY=secret)
    assert not fx.sessions()
    if action == "conflict":
        assert config.read_text() == concurrent
    elif action == "save":
        value = json.loads(config.read_text())
        assert value["api_key"] == reference and value["model"] == "demo-model"
        assert not config.stat().st_mode & 0o077
    else:
        assert not config.exists()


class Journey(RecoveryFixture):
    async def reply(self, key, reader, writer):
        if key == "start-task" or key.startswith("Continue the saved task"):
            await super().reply(key, reader, writer)
        elif key.startswith("write-"):
            writer.write(tool("write", "write", path="task.txt", content=key[6:]))
        else:
            writer.write(response(delta("ANSWER") + b"data: [DONE]\n\n"))

    def tool_step(self, message):
        return response(delta("ANSWER") + b"data: [DONE]\n\n")

    async def cli(self, *args, code=0):
        async with self.process(*args, "--json") as proc:
            raw, err = await asyncio.wait_for(proc.communicate(), timeout=15)
            assert proc.returncode == code, (proc.returncode, err[-180:], raw[-250:])
        return json.loads(raw)

    async def snapshots(self, sid):
        log = self.data / "sessions" / (sid + ".jsonl")
        before = log.read_bytes()
        cli = await self.cli("session", "summary", sid)
        async with self.process("serve") as proc:
            request = dict(id=1, method="session/get", params=dict(sessionId=sid, cwd=str(self.work)))
            proc.stdin.write(json.dumps(request).encode() + b"\n")
            await proc.stdin.drain()
            reply = json.loads(await asyncio.wait_for(proc.stdout.readline(), timeout=5))
            assert reply["id"] == 1 and not reply["result"]["busy"]
            rest, _ = await asyncio.wait_for(proc.communicate(), timeout=5)
            assert not rest and proc.returncode == 0
        assert before == log.read_bytes()
        desktop = reply["result"]["task"]
        assert desktop["status"] == cli["task"]["status"]
        for name in ("status", "planned", "passed", "files"):
            assert (desktop["verification"] or {}).get(name) == (cli["task"]["verification"] or {}).get(name)
        assert "task.txt" not in json.dumps(desktop)
        return desktop["verification"]

    async def compact_and_continue(self):
        first = await self.cli("-e", "start-task")
        sid = first["session_id"]
        log = self.data / "sessions" / (sid + ".jsonl")
        for i in range(12):
            follow = await self.cli("--session", sid, "-e", f"unrelated-{i} " + "sample " * 380)
            assert follow["session_id"] == sid
        rows = [json.loads(line) for line in log.read_bytes().splitlines()]
        summaries = sum(row["record"] == "summary" for row in rows)
        assert summaries > 0, "fixture did not compact"
        task = (await self.cli("session", "summary", sid))["task"]
        assert task["paused"] and task["next"] == "resume-step" and task["done"] == 0
        resumed = await self.cli("--session", sid, "-e", "/continue")
        assert resumed["session_id"] == sid
        saved = (await self.cli("session", "summary", sid))["task"]
        assert saved["status"] == "completed" and saved["done"] == saved["total"] == 1
        assert len(self.requests["start-task"]) == 1
        print(f"Task handoff passed across 12 unrelated turns and {summaries} persisted summaries")

    async def verify(self):
        settings = self.data / "config.json"
        cfg = json.loads(settings.read_text())
        cfg["policy"].update(require_confirmation_tools=["write", "edit", "bash"])
        settings.write_text(json.dumps(cfg))
        folder = self.work / ".baiji"
        folder.mkdir()
        (folder / "verify.json").write_text(json.dumps({"commands": ["grep -qx fixed task.txt"]}))
        first = await self.cli("-e", "write-fixed", "--verify", "--yes")
        sid = first["session_id"]
        assert first["verification"]["status"] == "passed"
        assert (await self.snapshots(sid))["status"] == "passed"

        second = await self.cli("--session", sid, "-e", "write-broken", "--yes")
        assert second["verification"] is None and (self.work / "task.txt").read_text() == "broken"
        assert await self.snapshots(sid) is None

        async def history(key, shown, raw):
            await key("/verify last\r", 0.4)
            shown("Last verification")
            shown("1/1")
            assert b"fixture-only" not in raw

        await terminal(self, history, args=("--session", sid))
        assert await self.snapshots(sid) is None

        denied = await self.cli("--session", sid, "-e", "write-denied", "--verify", code=2)
        assert denied["verification"]["status"] == "blocked"
        assert (await self.snapshots(sid))["status"] == "blocked"
        assert (self.work / "task.txt").read_text() == "broken"
        assert sum(map(len, self.requests.values())) == 3


async def main(binary):
    with tempfile.TemporaryDirectory(prefix="baiji-journey-") as temp:
        root = Path(temp).resolve()
        for action in ("cancel", "conflict", "save"):
            await wizard(Fixture(root / action, binary), action)
        print("First run: invalid environment reference, review, cancellation, concurrent edit and save passed")
        fx = Journey(root / "handoff", binary)
        async with await asyncio.start_server(fx.handle, "127.0.0.1", 0) as server:
            fx.configure(server.sockets[0].getsockname()[1])
            await fx.verify()
            await fx.compact_and_continue()
        print("CLI, TUI and serve: check history, unverified change, denial and read-only snapshots passed")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=BINARY)
    if not __debug__:
        parser.error("requires unoptimized Python")
    args = parser.parse_args()
    asyncio.run(main(args.binary.resolve()))

#!/usr/bin/env python3
"""Isolated engineering tasks: reverse dependencies, replanning, blocked edits and recovery."""

import asyncio
import json
import os
from pathlib import Path
import subprocess
import tempfile

from stability import Fixture
from terminal_fixture import terminal
from verify_automation import tool, validate
from verify_coding import answer, edits, BILLING, SERVICE


class Engineering(Fixture):
    def setup(self, port):
        self.configure(port)
        cfg = self.data / "config.json"
        data = json.loads(cfg.read_text())
        data["max_turns"] = 14
        data["policy"].update(require_confirmation_tools=["edit", "write", "bash"])
        cfg.write_text(json.dumps(data))
        (self.work / ".baiji").mkdir()
        (self.work / ".baiji/verify.json").write_text(
            json.dumps({"commands": ["python3 -B -m unittest discover -s tests"]}))
        (self.work / "tests").mkdir()
        (self.work / "billing.py").write_text(BILLING)
        (self.work / "service.py").write_text(SERVICE)
        (self.work / "api.py").write_text("from service import quote\ndef checkout():\n    return quote(2)\n")
        (self.work / "tests/test_checkout.py").write_text(
            "from api import checkout\nimport unittest\n"
            "class TestApi(unittest.TestCase):\n"
            "    def test_checkout(self):\n        self.assertEqual(checkout(), 2)\n")
        self.recoveries = 0

    async def cli(self, *args, code=0):
        async with self.process(*args, "--json") as proc:
            data, err = await asyncio.wait_for(proc.communicate(), 20)
        assert proc.returncode == code, (args[:2], proc.returncode, err[-160:], data[-500:])
        if "-e" in args:
            return validate(data, code, False)[1]
        return json.loads(data)

    async def impact(self):
        report = await self.cli("index", "impact", "billing.py#price")
        impact = report["impact"]
        assert (impact["direct"], impact["indirect"]) == (1, 2), impact
        last = impact["affected"][-1]
        assert last["test"] and last["depth"] == 3
        assert [e["to"]["symbol"] for e in last["via"]] == ["checkout", "quote", "price"]
        task = await self.cli("index", "task", "price")
        assert "tests/test_checkout.py" in {h["anchor"]["path"] for h in task["hits"]}
        # A new, isolated Git workspace; no branch, commit or remote.
        subprocess.run(["git", "init", "--quiet"], cwd=self.work, check=True,
                       env={"HOME": str(self.home), "PATH": "/usr/bin:/bin", "GIT_CONFIG_NOSYSTEM": "1"})
        changed = await self.cli("index", "impact")
        assert changed["impact"]["targets"] == 4, changed["impact"]
        assert "verify.json" not in json.dumps(changed)
        (self.work / ".git/info").mkdir(exist_ok=True)
        excludes = self.work / ".git/info/exclude"
        original = excludes.read_bytes() if excludes.exists() else b""
        try:
            excludes.write_text("*\n")
            clean = await self.cli("index", "impact")
        finally:
            excludes.write_bytes(original)
        assert clean["impact"]["targets"] == clean["impact"]["unmatched"] == 0
        assert not clean["hits"]
        assert not self.sessions() and not self.requests
        print("Offline impact: three-hop caller/test path, task selection and Git change targets passed")

    async def reply(self, key, reader, writer):
        if key == "investigate":
            payload = tool("impact", "imports", direction="impact", target="billing.py#price")
        elif key == "break":
            payload = edits("broken", "missing_price")
        elif key.startswith("Continue the saved task"):
            assert "failed targets" in key
            self.recoveries += 1
            if self.recoveries == 1:
                payload = tool("fixed-lib", "edit", path="./billing.py",
                               old_string="def price(n):", new_string="def total(n):")
            elif self.recoveries == 2:
                payload = tool("unchanged", "write", path="service.py", content=SERVICE)
            elif self.recoveries == 3:
                payload = answer("All done")  # claims alone cannot clear a failed target
            else:
                payload = tool("fixed-call", "edit", path="service.py", old_string=SERVICE,
                               new_string=SERVICE.replace("price", "total"))
        else:
            raise AssertionError("unexpected task or automatic replay")
        writer.write(payload)

    def tool_step(self, message):
        uid = message["tool_call_id"]
        if uid == "impact":
            assert "tests/test_checkout.py" in message["content"]
            return tool("plan", "todo", action="plan", steps=["adapt caller", "change contract"],
                        check="run consumer tests")
        if uid == "plan":
            return tool("start", "todo", action="update", id=1, status="in_progress", note="keep evidence")
        if uid == "start":
            return tool("stale", "todo", action="replan", order=[2, 1], reason="missing dependency")
        if uid == "stale":
            assert "Invalid plan" in message["content"]
            return tool("fresh", "todo", action="replan", order=[2, 1, 3], reason="contract first", id=2, steps=["confirm schema"])
        if uid == "fresh":
            assert "Next task #4" in message["content"] and "keep evidence" in message["content"]
        return answer("All done")

    async def exercise(self):
        planned = await self.cli("-e", "investigate")
        sid = planned["session_id"]
        saved = await self.cli("session", "summary", sid)
        assert saved["task"]["next_id"] == 4 and saved["task"]["next_parent_id"] == 2 and saved["task"]["quality"] == "incomplete"
        assert saved["task"]["total"] == 4 and saved["task"]["done"] == 0
        print("Model impact tool and checkpointed replanning passed")
        broken = await self.cli("-e", "break", "--verify", "--yes", code=2)
        sid = broken["session_id"]
        for expected in (2, 1, 1, 1):
            assert broken["status"] == "blocked" and broken["error"]["code"] == "unresolved_edits"
            assert broken["verification"]["status"] == "blocked"
            assert broken["task"]["next_action"] == "inspect_edits"
            snap = await self.cli("session", "summary", sid)
            assert snap["task"]["unresolved_edits"] == expected, snap["task"]
            broken = await self.cli("--session", sid, "-e", "/continue", "--yes", "--verify",
                                    code=0 if self.recoveries == 3 else 2)
        assert broken["task"]["quality"] == "verified", broken["task"]
        assert broken["task"]["unresolved_edits"] == 0
        assert broken["verification"]["passed"] == 1 and self.recoveries == 4
        print("Two failed targets, one fix, an unchanged write, an unsupported completion claim, explicit recovery and real unittest passed")

    async def panel(self):
        before = sum(map(len, self.requests.values()))

        async def keys(key, shown, raw):
            await key("/index impact billing.py\r", .55)
            shown("Impact")
            shown("test_checkout.py")
            await key("\x1b")
            await key("/todo add first\r")
            await key("/todo add dependency\r")
            await key("/todo next 2\r")
            await key("/progress\r")
            shown("Next #2")
            shown("dependency")
            await key("/todo split 2 contract | consumer\r")
            await key("/progress\r")
            shown("Parent #2")
            shown("Next #3")
            shown("contract")
            assert b"fixture-only" not in raw

        await terminal(self, keys)
        assert sum(map(len, self.requests.values())) == before
        print("PTY impact and manual priority change without a model request passed")


async def main():
    with tempfile.TemporaryDirectory(prefix="baiji-engineering-") as tmp:
        fx = Engineering(Path(tmp).resolve())
        async with await asyncio.start_server(fx.handle, "127.0.0.1", 0) as server:
            fx.setup(server.sockets[0].getsockname()[1])
            await fx.impact()
            await fx.exercise()
            await fx.panel()


if __name__ == "__main__":
    if not __debug__ or os.name != "posix":
        raise SystemExit("requires unoptimized Python on Unix")
    asyncio.run(main())

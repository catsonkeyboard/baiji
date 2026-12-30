#!/usr/bin/env python3
"""Isolated module indexing, concurrent readers, guarded edits and dependent checks."""
import asyncio
import json
import os
from pathlib import Path
import re
import tempfile
import time

from stability import Fixture, frame, response
from terminal_fixture import terminal
from verify_automation import validate
from verify_subagents import answer, USAGE


def batch(*items):
    calls = [
        dict(index=i, id=uid, type="function", function=dict(name=name, arguments=json.dumps(args)))
        for i, (uid, name, args) in enumerate(items)
    ]
    return response(frame({"tool_calls": calls}) + frame({}, "tool_calls") + USAGE)


CORE = "pkg/core.py"
API = "pkg/api.py"
CONTRACT = "def price(n):\n    return n * 2\n"
CONSUMER = "from pkg.core import price\ndef quote(n):\n    return price(n)\n"
EXTERNAL = "# external change\n"


class Collaboration(Fixture):
    def setup(self, port):
        self.configure(port)
        self.config = self.data / "config.json"
        self.set_cap(9000)
        self.reviews = 0
        self.revisions = {}
        for name in ["aaa", "pkg", "tests", ".baiji"]:
            (self.work / name).mkdir()
        for i in range(2050):
            (self.work / "aaa" / f"m{i:04}.py").write_text("def price(n):\n    return n\n")
        (self.work / CORE).write_text(CONTRACT)
        (self.work / API).write_text(CONSUMER)
        (self.work / "tests/test_quote.py").write_text(
            "import unittest\nfrom pkg.api import quote\nclass Pricing(unittest.TestCase):\n"
            "    def test_quote(self):\n        self.assertEqual(quote(4), 8)\n")
        rules = [
            dict(name="checkout", depends_on=["api"], paths=["tests"],
                 commands=["python3 -B -m unittest discover -s tests"]),
            dict(name="api", depends_on=["core"], paths=[API],
                 commands=["python3 -B -c 'from pkg.api import quote; assert quote(1) == 2'"]),
            dict(name="core", paths=[CORE],
                 commands=["python3 -B -c 'from pkg.core import total; assert total(2) == 4'"]),
            dict(name="unrelated", paths=["aaa"], commands=["false"]),
        ]
        (self.work / ".baiji/verify.json").write_text(json.dumps(dict(rules=rules)))

    def set_cap(self, cap):
        cfg = json.loads(self.config.read_text())
        cfg["max_turns"] = 12
        cfg["policy"].update(max_subagent_tokens=cap, max_tool_output_bytes=16384,
                             require_confirmation_tools=["edit", "write", "bash"])
        self.config.write_text(json.dumps(cfg))

    async def cli(self, *args):
        async with self.process(*args, "--json") as proc:
            raw, err = await asyncio.wait_for(proc.communicate(), 40)
        assert proc.returncode == 0, (args[:2], proc.returncode, err[-200:], raw[-500:])
        if "-e" in args:
            return validate(raw, 0, False)[1]
        return json.loads(raw)

    async def index(self):
        full = await self.cli("index", "build")
        assert full["stats"]["truncated"] and full["stats"]["files"] == 2000
        scope = ("in:pkg", "in:tests")
        scoped = await self.cli("index", "build", *scope)
        assert scoped["stats"]["parsed"] == 3 and not scoped["stats"]["truncated"]
        started = time.monotonic()
        warm = await self.cli("index", "impact", *reversed(scope), CORE + "#price")
        elapsed = time.monotonic() - started
        assert warm["stats"]["reused"] == 3 and warm["stats"]["parsed"] == 0
        assert [g["focus"] for g in warm["impact"]["review_groups"]] == [[CORE], [API], ["tests/test_quote.py"]]
        assert warm["impact"]["review_groups"][-1]["test"]
        (self.work / CORE).write_text(CONTRACT.replace("2", "3"))
        changed = await self.cli("index", "refresh", *scope)
        assert changed["stats"]["changed"] == 1 and changed["stats"]["reused"] == 2
        (self.work / CORE).write_text(CONTRACT)
        assert (await self.cli("index", "status"))["stats"]["files"] == 2000
        assert not self.requests
        print(f"2053 files: scoped warm impact reused 3 files in {elapsed*1000:.1f}ms, same-size edit parsed 1")

    def read_files(self, *paths):
        return batch(*[(p, "read", dict(path=p, mode="versioned", offset=1, limit=1)) for p in paths])

    def apply_pair(self, prefix):
        return batch(
            (prefix+"0", "edit", dict(path=CORE, expected_revision=self.revisions[CORE],
                                     line_range=dict(start=1, end=1, lines=["def total(n):"]))),
            (prefix+"1", "edit", dict(path=API, old_string="price", new_string="total",
                                     replace_all=True, expected_revision=self.revisions[API])))

    async def reply(self, key, reader, writer):
        if key.startswith("[system notice]"):
            key = next(m["content"] for m in reversed(self.last_messages)
                       if m["role"] == "user" and not m["content"].startswith("[system notice]"))
        name = key.splitlines()[0]
        if name in ("parallel", "tight", "panel"):
            self.case = name
            payload = batch(
                ("first", "task", dict(prompt="contracts", focus=[CORE, API], tools=[],
                                       max_turns=1, summary_chars=256)),
                ("second", "task", dict(prompt="clients", focus=["./" + API, "tests/test_quote.py"],
                                        tools=[], max_turns=2)))
        elif name in ("contracts", "clients"):
            assert "Review focus" in key and API in key
            self.reviews += 1
            self.active += 1
            self.peak = max(self.peak, self.active)
            await asyncio.sleep(.18 if name == "contracts" else .04)
            self.active -= 1
            payload = answer(("CORE " + "甲" * 320) if name == "contracts" else "API test_quote")
        elif name == "refactor":
            payload = self.read_files(CORE, API)
        else:
            raise AssertionError(name)
        writer.write(payload)

    def tool_step(self, msg):
        uid = msg["tool_call_id"]
        pair = self.last_messages[-2:]
        if uid == "second":
            assert [m["tool_call_id"] for m in pair] == ["first", "second"]
            passed = "0/2" if self.case == "tight" else "2/2"
            assert f"[Batch review] {passed}" in msg["content"] and "1 shared" in msg["content"]
            if self.case != "tight":
                assert "truncated at 256" in pair[0]["content"] and "API test_quote" in msg["content"]
            return answer("PARENT-REVIEWED")
        if uid == API:
            fresh = bool(self.revisions)
            for m in pair:
                if m["role"] == "tool" and m["tool_call_id"] in (CORE, API):
                    self.revisions[m["tool_call_id"]] = re.search(
                        r"\[revision (r1_[0-9a-f]+)\]", m["content"])[1]
            if not fresh:
                (self.work / API).write_text(CONSUMER + EXTERNAL)
            return self.apply_pair("fresh" if fresh else "stale")
        if uid == "stale1":
            assert "Revision conflict" in msg["content"]
            assert (self.work / CORE).read_text() == CONTRACT
            assert (self.work / API).read_text() == CONSUMER + EXTERNAL
            return self.read_files(API)
        assert uid == "fresh1"
        assert (self.work / API).read_text() == CONSUMER.replace("price", "total") + EXTERNAL
        return answer("READY-FOR-CHECKS")

    async def exercise(self):
        report = await self.cli("--plan", "-e", "parallel")
        sub = report["subagents"]
        assert sub["completed"] == 2 and sub["shared_files"] == 1 and self.peak == 2, sub
        assert sub["budget_used"] == 80 and sub["token_limit"] == 9000
        assert [j["max_turns"] for j in sub["attempts"]] == [1, 2]
        assert [j["truncated"] for j in sub["attempts"]] == [True, False]
        assert API not in json.dumps(sub)
        log = (self.data / "sessions" / (report["session_id"] + ".jsonl")).read_text()
        assert "[Batch review]" not in log
        self.set_cap(1)
        tight = (await self.cli("-e", "tight"))["subagents"]
        assert tight["failed"] == 2 and tight["budget_used"] == 0 and self.reviews == 2
        assert all(job["failure"] == "token_limit" for job in tight["attempts"])
        print("Parallel overlap, ordered results, capped summaries, private metadata and pre-request budget stop passed")
        self.set_cap(9000)
        result = await self.cli("-e", "refactor", "--yes", "--verify")
        assert result["task"]["quality"] == "verified" and result["verification"]["passed"] == 3
        assert result["task"]["unresolved_edits"] == 0
        stats = result["usage"]["coding"]
        failures = stats["edit_failures"]
        scope = result["verification"]["coverage"]
        assert scope == dict(required=False,changed=2,matched=2,direct_rules=2,downstream_rules=1)
        assert stats["successful_edits"] == 2 and stats["reads"] == 3, stats
        assert failures["conflict"] == failures["group_aborted"] == 1 and sum(failures.values()) == 2, stats
        print("External change stopped both edits, refreshed revision preserved it, 3 dependent Python checks passed")

    async def panel(self):
        async def keys(key, shown, raw):
            await key("/index impact in:pkg in:tests pkg/core.py#total\r", .55)
            shown("Review groups")
            shown("in:pkg")
            await key("\x1b")
            await key("panel\r", .9)
            await key("/subagents summary\r", .35)
            shown("Shared review")
            shown(API)
            shown("Child budget")
            await key("\x1b")
        await terminal(self, keys)
        print("Scoped index and F7 summary in a real PTY passed")


async def main():
    with tempfile.TemporaryDirectory(prefix="baiji-collaboration-") as tmp:
        fx = Collaboration(Path(tmp).resolve())
        async with await asyncio.start_server(fx.handle, "127.0.0.1", 0) as server:
            fx.setup(server.sockets[0].getsockname()[1])
            await fx.index()
            await fx.exercise()
            await fx.panel()


if __name__ == "__main__":
    if not __debug__ or os.name != "posix":
        raise SystemExit("requires unoptimized Python on Unix")
    asyncio.run(main())

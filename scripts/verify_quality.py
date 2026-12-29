#!/usr/bin/env python3
"""Offline evaluation plus disposable loopback and behavioral checks. No real API calls."""
import asyncio
import json
import os
from pathlib import Path
import tempfile

from stability import Fixture
from terminal_fixture import terminal
from verify_automation import validate
from verify_collaboration import batch
from verify_subagents import answer


class Quality(Fixture):
    def setup(self, port):
        self.configure(port)
        self.cfg = self.data / "config.json"
        self.folder = self.work / ".baiji"
        self.folder.mkdir()
        self.plan = self.folder / "verify.json"
        self.plan.write_text(json.dumps({
            "commands": ["python3 -B -c 'import api'"],
            "rules": [{"name": "boundary", "paths": ["api.py", "capacity.py"], "commands": [
                {"command": "python3 -B cases.py", "expect_json": {
                    "marker": "PRIVATE-ASSERTION", "results": [True, False, True, False]}}]}]}))
        (self.work / "cases.py").write_text(
            "from api import allow\nimport json\n"
            "cases=[(2,4,2),(2,4,3),(4,4,0),(4,4,1)]\n"
            "print(json.dumps(dict(results=[allow(*t) for t in cases],marker='PRIVATE-ASSERTION')))\n")
        self.events = []

    def reset(self, model, repairs=0):
        cfg = json.loads(self.cfg.read_text())
        cfg.update(model=model, max_turns=8, usage=dict(enabled=True, currency="CNY", prices=[
            dict(vendor="openai", model=m, input=1.0, output=2.0) for m in ("first", "repair")]))
        cfg["policy"].update(require_confirmation_tools=["bash", "write", "edit"],
                             verify_repair_attempts=repairs)
        self.cfg.write_text(json.dumps(cfg))
        (self.work / "capacity.py").write_text("def fits(used, limit, requested):\n    return used < limit\n")
        (self.work / "api.py").write_text(
            "from capacity import fits\n\ndef allow(used, limit, requested):\n    return fits(used, limit, 0)\n")

    async def reply(self, key, reader, writer):
        self.events.append(key)
        if key in ("first", "repair", "wrong"):
            op = "<=" if key == "first" else "<"
            payload = batch(
                ("contract", "edit", dict(path="capacity.py", old_string="used < limit",
                                          new_string=f"used + requested {op} limit")),
                ("api", "edit", dict(path="api.py", old_string="fits(used, limit, 0)",
                                     new_string="fits(used, limit, requested)")))
        elif key.startswith("Fix the failed verification"):
            assert "Category: behavior" in key and "PRIVATE-ASSERTION" not in key
            payload = batch(("fix", "edit", dict(path="capacity.py", old_string="requested < limit",
                                                 new_string="requested <= limit")))
        elif key in ("dispute", "agree", "incomplete"):
            self.review = key
            payload = batch(*[(uid, "task", dict(prompt=uid, tools=[], review_id="capacity-boundary"))
                              for uid in ["inspect-left", "inspect-right", "inspect-third"]])
        elif key.startswith("inspect-"):
            assert "Independently assess" in key
            verdict = "fail" if self.review == "dispute" and key.startswith("inspect-right") else "pass"
            body = dict(verdict=verdict, evidence="capacity.py:2")
            payload = answer("not JSON" if self.review == "incomplete" and key.startswith("inspect-left")
                             else json.dumps(body))
        else:
            assert key in ("answer", "denied"), key[:48]
            payload = answer("CLAIM-ONLY")

        writer.write(payload)

    def tool_step(self, message):
        if message["tool_call_id"] == "inspect-third":
            expected = dict(dispute="disputed", agree="confirmed", incomplete="inconclusive")[self.review]
            assert "[Cross-check capacity-boundary] " + expected in message["content"]
        return answer("CLAIM-ONLY")

    async def cli(self, prompt, *flags, code=0, repairs=0, stream=False):
        self.reset(prompt, repairs)
        fmt = "--stream-json" if stream else "--json"
        async with self.process("-e", prompt, *flags, fmt) as proc:
            raw, err = await asyncio.wait_for(proc.communicate(), 30)
        assert proc.returncode == code, (prompt, proc.returncode, raw[-500:], err[-100:])
        _, final = validate(raw, code, stream)
        assert b"PRIVATE-ASSERTION" not in raw and b"fixture-only" not in raw
        (self.work / (prompt + ".json")).write_bytes(raw)
        return final

    async def evaluate(self, *args, code=0, json_mode=True):
        requests = len(self.events)
        flags = ["--json"] if json_mode else []
        async with self.process("eval", *args, *flags) as proc:
            raw, err = await asyncio.wait_for(proc.communicate(), 10)
        assert proc.returncode == code, (args, proc.returncode, err[-280:], raw[:360])
        assert len(self.events) == requests
        for secret in [b"CLAIM-ONLY", b"PRIVATE-ASSERTION", b"fixture-only", b"capacity.py", b"cases.py"]:
            assert secret not in raw + err
        if code == 1:
            assert not raw
            return
        return json.loads(raw) if json_mode else raw.decode()

    async def exercise(self):
        first = await self.cli("first", "--yes", "--verify")
        check = first["verification"]
        assert check["behavior_planned"] == check["behavior_passed"] == 1
        assert check["checks"][1]["expects_json"] and check["passed"] == 2
        repair = await self.cli("repair", "--yes", "--verify", repairs=1, stream=True)
        assert repair["repairs"] == 1 and repair["verification_history"][0]["failure_kind"] == "behavior"
        assert repair["verification"]["plan_id"] == check["plan_id"]
        wrong = await self.cli("wrong", "--yes", "--verify", code=1)
        assert wrong["verification"]["behavior_passed"] == 0
        assert wrong["verification"]["failure_kind"] == "behavior"
        assert wrong["task"]["quality"] == "incomplete"
        await self.cli("answer")
        await self.cli("denied", "--verify", code=2)
        print("Behavior oracle: two-file change, exit-zero mismatch, guided repair, privacy and denied checks passed")

        inputs = ["capacity=first.json", "capacity=repair.json"]
        report = await self.evaluate(*inputs, "--require-behavior")
        assert report["comparable"] and report["meets_behavior_gate"]
        a, b = report["models"]
        assert a["first_pass"] == b["repaired"] == 1 and b["first_pass"] == 0
        assert b["total_tokens"] > a["total_tokens"] > 0
        assert b["cost"]["estimated"] > a["cost"]["estimated"] > 0
        assert "P95" in await self.evaluate(*inputs, json_mode=False)
        failed = await self.evaluate(*inputs, "capacity=wrong.json", "--require-behavior", code=3)
        assert not failed["meets_behavior_gate"] and failed["models"][-1]["cost"] is None
        unchecked = await self.evaluate("capacity=answer.json", "--require-behavior", code=3)
        assert unchecked["models"][0]["verified"] == 0
        blocked = await self.evaluate("capacity=denied.json", "--require-behavior", code=3)
        assert blocked["models"][0]["samples"][0]["outcome"] == "blocked"
        unmatched = await self.evaluate("different=first.json", inputs[1], "--require-behavior", code=3)
        assert not unmatched["comparable"]
        assert unmatched["incomparable_cases"] == ["capacity", "different"]
        changes = json.loads(json.dumps(first))
        changes["subagents"] = dict(discarded=0,reviews=dict(confirmed=0,disputed=1,rejected=0,inconclusive=0))
        (self.work / "disputed.json").write_text(json.dumps(changes))
        unresolved = await self.evaluate("capacity=disputed.json", "--require-behavior", code=3)
        assert unresolved["models"][0]["verified"] == unresolved["models"][0]["review_required"] == 1
        changes.pop("subagents")
        changes["verification"]["plan_id"] = changes["verification_history"][0]["plan_id"] = "0000000000000000"
        (self.work / "other-plan.json").write_text(json.dumps(changes))
        mismatch = await self.evaluate("capacity=other-plan.json",inputs[1],"--require-behavior",code=3)
        assert mismatch["incomparable_cases"] == ["capacity"]
        await self.evaluate(inputs[0], inputs[0], code=1)
        stream = (self.work / "repair.json").read_bytes().splitlines(keepends=True)
        # --stream-json --output saves the last event with its original sequence.
        (self.work / "terminal.json").write_bytes(stream[-1])
        await self.evaluate("capacity=terminal.json", "--require-behavior")
        for broken in (stream[:-1], stream[1:], stream + stream[-1:]):
            (self.work / "bad.json").write_bytes(b"".join(broken))
            await self.evaluate("bad=bad.json", code=1)
        different = json.loads(json.dumps(first))
        different["verification"]["passed"] = 0
        (self.work / "bad.json").write_text(json.dumps(different))
        await self.evaluate("bad=bad.json", code=1)
        print("Offline model comparison: costs, first pass, repair, coverage, gate, invalid and duplicate records passed")

        for case, decision in [("dispute", "disputed"), ("agree", "confirmed"), ("incomplete", "inconclusive")]:
            out = await self.cli(case, "--plan")
            assert out["subagents"]["reviews"][decision] == 1
            assert "capacity-boundary" not in json.dumps(out["subagents"])
            log = (self.data / "sessions" / (out["session_id"] + ".jsonl")).read_text()
            assert "[Cross-check " not in log
            result = await self.evaluate("review=" + case + ".json")
            assert result["models"][0]["review_required"] == int(case != "agree")
            assert result["models"][0]["verified"] == 0

        async def keys(key, shown, raw):
            await key("dispute\r", .85)
            await key("/subagents summary\r", .35)
            shown("Disputed")
            shown("capacity-boundary")
            shown("2/1/0")
            await key("\x1b")

        await terminal(self, keys)
        print("Cross-checks: agreement, minority objection, missing evidence, transient feedback and F7 passed")


async def main():
    with tempfile.TemporaryDirectory(prefix="baiji-quality-") as tmp:
        actor = Quality(Path(tmp).resolve())
        async with await asyncio.start_server(actor.handle, "127.0.0.1", 0) as server:
            actor.setup(server.sockets[0].getsockname()[1])
            await actor.exercise()


if __name__ == "__main__":
    if not __debug__ or os.name != "posix":
        raise SystemExit("requires unoptimized Python on Unix")
    asyncio.run(main())

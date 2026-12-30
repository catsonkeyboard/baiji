#!/usr/bin/env python3
"""Offline evaluation plus disposable loopback and behavioral checks. No real API calls."""
import asyncio
import json
import os
import re
from pathlib import Path
import tempfile

from repeat_coding import select_failed, diagnosis

from stability import Fixture
from terminal_fixture import terminal
from verify_automation import tool, validate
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
        elif key == "recover-edit":
            payload = batch(
                ("untouched", "edit", dict(path="api.py", old_string="limit, 0)", new_string="limit, requested)")),
                ("miss", "edit", dict(path="capacity.py", old_string="used <= limit", new_string="used + requested <= limit")))
        elif key.startswith("Fix the failed verification"):
            assert "Investigation: boundary" in key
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
        uid = message["tool_call_id"]
        if uid == "miss":
            assert "No exact match" in message["content"] and "line_range" in message["content"]
            assert "used < limit" not in message["content"]
            assert "limit, 0)" in (self.work / "api.py").read_text()
            return tool("inspect-core", "read", path="capacity.py", mode="versioned")
        if uid == "inspect-core":
            rev = re.search(r"\[revision (r1_[a-f0-9]+)\]", message["content"])[1]
            return batch(
                ("core-fixed", "edit", dict(path="capacity.py", expected_revision=rev,
                 line_range=dict(start=2, end=2, lines=["    return used + requested <= limit"]))),
                ("api-fixed", "edit", dict(path="api.py", old_string="limit, 0)", new_string="limit, requested)")))
        if uid == "inspect-third":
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
        assert a["implementation"]["clean_first_pass"] == 1 and not report["meets_first_pass_gate"]
        assert b["implementation"]["clean_first_pass"] == 0 and b["implementation"]["successful_edits"] == 3
        clean = await self.evaluate(inputs[0], "--require-first-pass")
        assert clean["meets_first_pass_gate"]
        recovered = await self.cli("recover-edit", "--yes", "--verify", stream=True)
        failures = recovered["usage"]["coding"]["edit_failures"]
        assert failures["not_found"] == failures["group_aborted"] == 1 and sum(failures.values()) == 2
        retried = await self.evaluate("capacity=recover-edit.json", "--require-first-pass", code=3)
        assert retried["meets_behavior_gate"] and retried["models"][0]["first_pass"] == 1
        assert retried["models"][0]["implementation"]["clean_first_pass"] == 0
        legacy = json.loads(json.dumps(first))
        legacy["usage"].pop("coding")
        (self.work / "legacy.json").write_text(json.dumps(legacy))
        old = await self.evaluate("capacity=legacy.json", "--require-first-pass", code=3)
        assert old["meets_behavior_gate"] and old["models"][0]["implementation"]["measured"] == 0
        legacy["usage"]["coding"] = first["usage"]["coding"] | {"repeated_reads": 70}
        (self.work / "invalid-counters.json").write_text(json.dumps(legacy))
        await self.evaluate("capacity=invalid-counters.json", code=1)
        print("Clean edits, grouped mismatch recovery, legacy data and invalid counters passed")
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
        base = await self.evaluate(inputs[0])
        (self.work / "baseline.json").write_text(json.dumps(base))
        prior = ["--baseline", "baseline.json"]
        stable = await self.evaluate(inputs[0], *prior, "--fail-on-regression")
        assert all(p["implementation"]["clean_first_pass"] == 1 for p in stable["history"]["cases"][0]["points"])
        assert stable["history"]["comparable"] and not stable["history"]["regressed"]
        # Reproduce a later build of the same model with a real failed check.
        await self.cli("wrong", "--model", "first", "--yes", "--verify", code=1)
        sample = await self.evaluate(inputs[0], "capacity=wrong.json", "--min-runs","2",code=3)
        result = sample["repetitions"][0]
        assert not sample["meets_repeat_gate"] and result["outcome"] == "mixed" and result["failed_inputs"] == [2]
        few = await self.evaluate(inputs[0],"--min-runs","2",code=3)
        assert few["repetitions"][0]["outcome"] == "insufficient"
        await self.evaluate(inputs[0],"--min-runs","1",code=1)
        await self.evaluate(inputs[0],"--min-runs","3","--min-runs","4",code=1)
        (self.work / "prior.json").write_text(json.dumps(first))
        await self.cli("first","--yes","--verify")
        repeated = await self.evaluate("capacity=prior.json", inputs[0], "--min-runs","2")
        assert repeated["meets_repeat_gate"] and repeated["repetitions"][0]["passed"] == 2
        assert "全部通过" in await self.evaluate("capacity=prior.json", inputs[0], "--min-runs","2", json_mode=False)
        assert diagnosis(b"PRIVATE-ASSERTION Decision phase draft Decision phase review missing clarification") == {
            "phase":"review", "failure_kind":"questions_missing"}
        assert diagnosis(b"fixture run failed (turn_limit) PRIVATE-ASSERTION")["runtime_kind"] == "turn_limit"
        redacted = diagnosis(b"Fixture target absolute PRIVATE-ASSERTION Fixture operation write denied_by_policy")
        assert redacted["target_kinds"] == ["absolute"] and redacted["unsuccessful"] == [("write","denied_by_policy")]
        assert "PRIVATE-ASSERTION" not in json.dumps(redacted)
        manifest = self.work / "simulated-failures.json"
        replay = dict(suite="baiji-coding-1", attempts=[
            dict(case="rust",status="failed"),dict(case="typescript",status="passed"),
            dict(case="rust",status="passed"),dict(case="clarify",status="timeout")])
        manifest.write_text(json.dumps(replay))
        assert select_failed(manifest) == ["clarify","rust"]
        replay["attempts"][0]["case"] = "../not-a-fixture"
        manifest.write_text(json.dumps(replay))
        try:
            select_failed(manifest)
        except ValueError:
            pass
        else:
            raise AssertionError("unknown fixture accepted")
        print("Independent samples, mixed outcomes, insufficient evidence and fixed retry selection passed")
        worse = await self.evaluate("capacity=wrong.json", *prior, *prior, "--fail-on-regression", code=4)
        trend = worse["history"]["cases"][0]
        assert trend["regressions"] == ["verified","behavior","first_pass"]
        assert [p["verified"] for p in trend["points"]] == [1,1,0]
        missing = await self.evaluate("other=first.json", *prior, "--fail-on-regression", code=4)
        assert not missing["history"]["comparable"]
        await self.evaluate(inputs[0], "--fail-on-regression",code=1)
        await self.evaluate(inputs[0], "--baseline", "bad.json",code=1)
        print("Historical comparison, missing cases, malformed snapshots and strict exit codes passed")
        config = json.loads(self.plan.read_text())
        config["require_rule_coverage"] = True
        config["rules"][0]["paths"] = ["capacity.py"]
        config["commands"] = ["touch unapproved-check-ran"]
        self.plan.write_text(json.dumps(config))
        blocked = await self.cli("first","--yes","--verify",code=2,repairs=2)
        assert blocked["verification"]["failure_kind"] == "configuration"
        assert blocked["verification"]["checks"] == [] and not (self.work / "unapproved-check-ran").exists()
        assert blocked["verification"]["coverage"] == dict(required=True, changed=2, matched=1,
                                                            direct_rules=1, downstream_rules=0)
        assert blocked["repairs"] == 0
        async with self.process("--verify-plan","--changed","capacity.py","--changed","capacity.py",
                                "--changed","api.py","--json") as proc:
            raw, _ = await proc.communicate()
        assert proc.returncode == 2 and json.loads(raw)["coverage"] == blocked["verification"]["coverage"]
        config["rules"].append(dict(name="api",paths=["api.py"], depends_on=["boundary"],commands=["true"]))
        config["commands"] = ["true"]
        self.plan.write_text(json.dumps(config))
        resolved = await self.cli("first","--yes","--verify")
        scope = resolved["verification"]["coverage"]
        assert scope["matched"] == scope["changed"] == scope["direct_rules"] == 2
        assert resolved["verification"]["passed"] == 3
        print("Incomplete path coverage stopped all commands, complete coverage verified both targets")
        (self.work / "runner.py").write_text("def fail():\n    raise RuntimeError('sample failure')\nfail()\n")
        self.plan.write_text(json.dumps(dict(commands=["python3 -B runner.py"])))
        runtime = await self.cli("answer","--yes","--verify",code=1)
        assert runtime["verification"]["failure_kind"] == "runtime"
        assert runtime["verification"]["checks"][0]["location"] == dict(path="runner.py",line=2,column=None)
        print("Runtime traceback: innermost workspace frame and line verified")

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

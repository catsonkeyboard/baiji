#!/usr/bin/env python3
"""Exercise explicit design approval, generated cases and repair in isolated sessions."""
import asyncio
import json
import hashlib
import os
from pathlib import Path
import tempfile

from stability import Fixture
from terminal_fixture import terminal
from verify_automation import tool, validate
from verify_collaboration import batch
from verify_subagents import answer

SPEC = """# Capacity
## Requirements
- [R1] Allow equality when reserving capacity
- [R2] Reject overbooking
## Design
core.py checks the aggregate and api.py passes through the requested units.
## Tasks
- [ ] [R1] Fix capacity in core.py
- [ ] [R2] Update api.py and tests
## Acceptance
```baiji-cases
[
  {"requirement":"R1","name":"PRIVATE-BOUNDARY","input":[2,4,2],"expected":true},
  {"requirement":"R2","name":"overflow","input":[2,4,3],"expected":false}
]
```
"""
CORE = "def fits(u, cap, n):\n    return u < cap\n"
API = "from core import fits\ndef allow(u, cap, n):\n    return fits(u, cap, 0)\n"


class Delivery(Fixture):
    def setup(self, port):
        self.configure(port)
        config = self.data / "config.json"
        cfg = json.loads(config.read_text())
        cfg["max_turns"] = 12
        cfg["thinking"] = "high"
        cfg["policy"]["draft_thinking"] = "low"
        cfg["policy"].update(require_confirmation_tools=["edit", "write", "bash"], verify_repair_attempts=1)
        config.write_text(json.dumps(cfg))
        (self.work / ".baiji").mkdir()
        (self.work / ".baiji/verify.json").write_text(json.dumps({
            "commands": ["python3 -B -c 'import api'"], "spec_runner": "python3 -B runner.py"}))
        (self.work / "runner.py").write_text(
            "import sys, json\nfrom api import allow\n"
            "inputs=json.load(sys.stdin)\nassert inputs==[[2,4,2],[2,4,3]]\n"
            "print(json.dumps([allow(*x) for x in inputs]))\n")
        self.reset()
        self.fixes = 0

    def reset(self):
        (self.work / "core.py").write_text(CORE)
        (self.work / "api.py").write_text(API)

    async def cli(self, *args, code=0):
        async with self.process(*args, "--json") as proc:
            data, err = await asyncio.wait_for(proc.communicate(), 30)
        assert proc.returncode == code, (args[:2], proc.returncode, err[-120:], data[-350:])
        assert b"PRIVATE-BOUNDARY" not in data and b"fixture-only" not in data
        if "-e" in args:
            return validate(data, code, False)[1]
        return json.loads(data)

    async def reply(self, key, reader, writer):
        if key in ("quota", "second", "tamper", "missing"):
            payload = tool("draft", "write", path=f".baiji/specs/{key}.md", content=SPEC)
        elif key == "empty":
            payload = answer("Ready for approval")
        elif key in ("malformed", "recover"):
            self.incomplete = key
            payload = tool("partial", "write", path=f".baiji/specs/{key}.md", content="# Draft only")
        elif key.startswith("[Draft review]"):
            if self.incomplete == "malformed":
                payload = tool("fixed-design", "write", path=".baiji/specs/malformed.md", content=SPEC)
            else:
                payload = answer("Incomplete draft")
        elif key.startswith("Repair only the current incomplete design draft."):
            payload = tool("restored-design", "write", path=".baiji/specs/recover.md", content=SPEC)
        elif key == "escape":
            payload = batch(("edit1", "edit", dict(path="core.py", old_string="u < cap", new_string="True")),
                            ("edit2", "edit", dict(path="api.py", old_string="cap, 0", new_string="cap, n")),
                            ("shell", "bash", dict(command="printf bad > outside")))
        elif key == "unclear":
            assert self.last_effort == "low"
            schemas = {t["function"]["name"]: t["function"]["parameters"] for t in self.last_tools}
            for name in ("edit", "write"):
                assert schemas[name]["properties"]["path"]["enum"] == [".baiji/specs/unclear.md"]
            assert "enum" not in schemas["read"]["properties"]["path"]
            assert "bash" not in schemas and "todo" not in schemas
            payload = tool("pending", "write", path=".baiji/specs/unclear.md",
                           content="# Capacity\n## Questions\n- Is equality allowed?\n- May requests be zero?")
        elif key.startswith("Revise only the existing design draft.") and "panel clarification" in key:
            payload = tool("revised", "write", path=".baiji/specs/panel.md", content=SPEC)
        elif key.startswith("Revise only the existing design draft."):
            assert "equality allowed" in key and "zero allowed" in key
            payload = tool("clarified", "write", path=".baiji/specs/unclear.md", content=SPEC)
        elif key == "implement":
            assert self.last_effort == "high"
            payload = batch(("core", "edit", dict(path="core.py", old_string="u < cap", new_string="u + n < cap")),
                            ("api", "edit", dict(path="api.py", old_string="cap, 0", new_string="cap, n")))
        elif key.startswith("Fix the failed verification"):
            assert "Design case #1 failed" in key and "R1" in key and "Category: behavior" in key
            self.fixes += 1
            payload = tool("fixed", "edit", path="core.py", old_string="n < cap", new_string="n <= cap")
        elif key.startswith("Draft the specification for:"):
            payload = tool("draft", "write", path=".baiji/specs/panel.md", content="## Questions\n- Which boundary?")
        else:
            raise AssertionError("unexpected request")
        writer.write(payload)

    def tool_step(self, msg):
        uid = msg["tool_call_id"]
        if uid == "api":
            return tool("t1", "todo", action="update", id=1, status="done", note="core ready")
        if uid == "t1":
            return tool("t2", "todo", action="update", id=2, status="done", note="caller updated")
        return answer("ready")

    async def draft(self, slug):
        draft = await self.cli("-e", slug, "--design", "--yes")
        assert draft["task"]["status"] == "awaiting_approval", draft["task"]
        assert draft["task"]["spec_slug"] == slug
        before = sum(map(len,self.requests.values()))
        check = await self.cli("spec", "check", slug)
        assert sum(map(len,self.requests.values())) == before
        assert check["cases"] == check["tasks"] == len(check["coverage"]) == 2
        assert len(check["digest"]) == 64 and check["runner_configured"]
        return ("--session",draft["session_id"],"--approve-spec",check["digest"])

    async def exercise(self):
        questions = await self.cli("-e", "unclear", "--design", "--yes", code=2)
        assert questions["turns"] == 1 and questions["answer"].startswith("[Clarification]")
        assert "Is equality allowed?" not in questions["answer"]
        assert questions["error"]["code"] == "clarification" and questions["task"]["open_questions"] == 2
        sid = questions["session_id"]
        before = sum(map(len, self.requests.values()))
        draft = await self.cli("spec", "check", "unclear", code=2)
        assert draft == dict(status="needs_clarification", questions=["Is equality allowed?", "May requests be zero?"])
        summary = await self.cli("session", "summary", sid)
        assert summary["task"]["next_action"] == "answer_questions"
        raw = (self.work / ".baiji/specs/unclear.md").read_bytes()
        await self.cli("--session",sid,"--approve-spec",hashlib.sha256(raw).hexdigest(),"-e","implement","--yes",code=1)
        assert sum(map(len, self.requests.values())) == before
        updated = await self.cli("--session", sid, "--clarify", "-e", "equality allowed, zero allowed", "--yes")
        assert updated["turns"] == 1 and updated["answer"].startswith("[Design ready]")
        assert updated["task"]["next_action"] == "review" and updated["task"]["open_questions"] == 0
        assert (self.work / "core.py").read_text() == CORE
        assert (await self.cli("spec", "check", "unclear"))["cases"] == 2
        await self.cli("--session", sid, "--clarify", "-e", "unexpected", "--yes", code=1)
        print("Pending questions, offline review, early approval refusal and scoped clarification passed")
        repaired = await self.cli("-e", "malformed", "--design", "--yes")
        assert repaired["turns"] == 2 and repaired["task"]["next_action"] == "review"
        record = (self.data / "sessions" / (repaired["session_id"] + ".jsonl")).read_text()
        assert "[Draft review]" not in record
        invalid = await self.cli("-e", "recover", "--design", "--yes", code=1)
        assert invalid["task"]["next_action"] == "repair_draft" and invalid["task"]["can_continue"]
        sid = invalid["session_id"]
        assert (await self.cli("session", "summary", sid))["task"]["next_action"] == "repair_draft"
        resumed = await self.cli("-e", "/continue", "--session", sid, "--yes")
        assert resumed["task"]["next_action"] == "review" and not resumed["task"]["can_continue"]
        assert (self.work / "core.py").read_text() == CORE
        print("Immediate validated handoff, private correction hint and explicit draft-only recovery passed")
        empty=await self.cli("-e","empty","--design","--yes",code=1)
        assert empty["error"]["code"]=="design"
        escape = await self.cli("-e","escape","--design","--yes",code=2)
        assert escape["denied_tools"] == 3 and not (self.work / "outside").exists()
        assert (self.work / "core.py").read_text() == CORE and (self.work / "api.py").read_text() == API
        args = await self.draft("tamper")
        path = self.work / ".baiji/specs/tamper.md"
        path.write_text(SPEC.replace("Allow equality", "Allow exact equality"))
        before = sum(map(len,self.requests.values()))
        stale=await self.cli(*args,"-e","implement","--yes",code=1)
        assert stale["error"]["code"]=="spec_approval"
        path.write_text(SPEC.replace("[R2] Update","[R1] Update"))
        invalid = await self.cli("spec","check","tamper",code=1)
        assert "R2" in invalid["error"] and sum(map(len,self.requests.values())) == before
        print("Draft write restrictions, stale approval and uncovered requirement checks passed")
        policy = self.work / ".baiji/verify.json"
        config = json.loads(policy.read_text())
        (self.work / "strict.py").write_text(
            "import json,sys\nprint(json.dumps([u+n<cap for u,cap,n in json.load(sys.stdin)]))\n")
        config["spec_mutants"] = ["python3 -B strict.py"]
        policy.write_text(json.dumps(config))
        args = await self.draft("quota")
        result = await self.cli(*args, "-e", "implement", "--yes", "--verify")
        failed, passed = result["verification_history"]
        assert failed["failure_kind"] == "behavior" and failed["cases_passed"] == 0
        assert passed["cases_planned"] == passed["cases_passed"] == 2 and self.fixes == 1
        assert failed["plan_id"] == passed["plan_id"]
        assert failed["mutants_detected"] == 0 and passed["mutants_planned"] == passed["mutants_detected"] == 1
        assert passed["checks"][-1]["spec_mutant"] and passed["checks"][-1]["command"] is None
        assert result["task"]["quality"] == "verified"
        (self.work / "reviewed.json").write_text(json.dumps(result))
        evaluation = await self.cli("eval","feature=reviewed.json","--require-behavior")
        assert evaluation["models"][0]["samples"][0]["cases_passed"] == 2
        result["verification"]["cases_passed"] = 1
        result["verification_history"][-1]["cases_passed"] = 1
        (self.work / "fake.json").write_text(json.dumps(result))
        async with self.process("eval", "feature=fake.json", "--json") as proc:
            raw,_ = await proc.communicate()
        assert proc.returncode==1 and not raw
        summary = await self.cli("session","summary",args[1])
        assert summary["task"]["verification"]["cases_passed"] == 2
        print("Reviewed inputs only, independent runner, failed case, repair, recheck and replay passed")
        self.reset()
        args = await self.draft("second")
        # Equal results cannot distinguish a defect. Never repair by weakening approved cases.
        config["spec_mutants"] = ["python3 -I -B runner.py"]
        policy.write_text(json.dumps(config))
        survived = await self.cli(*args, "-e", "implement","--yes","--verify",code=1)
        assert survived["verification"]["cases_passed"] == 2
        assert survived["verification"]["mutants_detected"] == 0
        assert survived["verification"]["strategy"] is None and survived["repairs"] == 1
        assert self.fixes == 2
        print("Controlled defect detected, indistinguishable runner blocked without extra repair")
        self.reset()
        args = await self.draft("missing")
        (self.work / ".baiji/verify.json").write_text(json.dumps({"commands":["true"]}))
        result = await self.cli(*args, "-e", "implement", "--yes", "--verify",code=3)
        assert result["verification"]["status"] == "unverified"
        assert result["verification"]["cases_planned"] == 2 and result["task"]["quality"] == "unverified"
        print("Successful ordinary command cannot stand in for missing design runner")

    async def panel(self):
        async def keys(key, shown, raw):
            await key("/spec design panel\r", .5)
            shown("write")
            await key("y", .6)
            await key("/spec check\r", .35)
            shown("Which boundary?")
            await key("/spec answer panel clarification\r", .6)
            shown("write")
            await key("y", .6)
            await key("/spec check\r", .35)
            shown("Spec check")
            shown("2 requirements")
            shown("R1")
        await terminal(self,keys)


async def main():
    with tempfile.TemporaryDirectory(prefix="baiji-delivery-") as tmp:
        actor=Delivery(Path(tmp).resolve())
        async with await asyncio.start_server(actor.handle,"127.0.0.1",0) as server:
            actor.setup(server.sockets[0].getsockname()[1])
            await actor.exercise()
            await actor.panel()
            print("Interactive draft approval and offline coverage review passed")


if __name__ == "__main__":
    if not __debug__ or os.name != "posix":
        raise SystemExit("requires unoptimized Python on Unix")
    asyncio.run(main())

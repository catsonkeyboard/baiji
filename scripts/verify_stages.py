#!/usr/bin/env python3
"""Staged delivery on a disposable four-module project. No external provider."""

import asyncio
import json
import os
from pathlib import Path
import tempfile

from verify_delivery import Delivery, CORE, API
from terminal_fixture import terminal
from verify_automation import tool
from verify_subagents import answer
from verify_collaboration import batch

STAGES = [
    dict(id="tests", requirements=["R4"], depends_on=["api", "report"], files=["check.py"]),
    dict(id="api", requirements=["R2"], depends_on=["core"], files=["api.py"]),
    dict(id="report", requirements=["R3"], depends_on=["core"], files=["report.py"]),
    dict(id="core", requirements=["R1"], files=["core.py"]),
]
DOC = (
    """# Capacity
## Requirements
- [R1] Enforce capacity
- [R2] Propagate quantity
- [R3] Produce a status label
- [R4] Exercise the downstream interface
## Design
Change core.py before api.py and report.py. Cover both consumers in check.py.
## Tasks
- [ ] [R4] Regression test
- [ ] [R2] Update api
- [ ] [R3] Update reporting
- [ ] [R1] Update core
## Stages
```baiji-stages
"""
    + json.dumps(STAGES)
    + """
```
## Acceptance
```baiji-cases
[
  {"requirement":"R1","name":"equal","input":[2,4,2],"expected":true},
  {"requirement":"R2","name":"overflow","input":[2,4,3],"expected":false},
  {"requirement":"R3","name":"zero","input":[4,4,0],"expected":true},
  {"requirement":"R4","name":"empty","input":[0,5,3],"expected":true}
]
```
"""
)
CHANGED = CORE.replace("u < cap", "u + n <= cap")
REPORT = 'from core import fits\ndef label(u, cap, n):\n    return "ok" if fits(u, cap, n) else "full"\n'
CHECK = """from api import allow
from report import label
assert allow(2, 4, 2)
assert not allow(2, 4, 3)
assert label(2, 4, 2) == "ok"
assert label(2, 4, 3) == "full"
"""


class Stages(Delivery):
    def setup(self, port):
        super().setup(port)
        self.calls = 0
        (self.work / "runner.py").write_text(
            "from api import allow\nimport json,sys\nprint(json.dumps([allow(*v) for v in json.load(sys.stdin)]))\n"
        )
        (self.work / ".baiji/verify.json").write_text(
            json.dumps(
                {
                    "spec_runner": "python3 -B runner.py",
                    "rules": [
                        dict(name="core", paths=["core.py"], commands=["python3 -B -c 'import core'"]),
                        dict(
                            name="all",
                            paths=["check.py"],
                            depends_on=["core"],
                            commands=["python3 -B check.py"],
                        ),
                    ],
                }
            )
        )

    def assert_scope(self, task, path, dependencies):
        schemas = {t["function"]["name"]: t["function"]["parameters"] for t in self.last_tools}
        for name in ("edit", "write"):
            assert schemas[name]["properties"]["path"]["enum"] == [path]
        assert "enum" not in schemas["read"]["properties"]["path"]
        props = schemas["todo"]["properties"]
        assert set(props) == {"id","action","status","note"}
        assert props["id"]["enum"] == [task] and props["action"]["enum"] == ["list","update"]
        system = "\n".join(m["content"] for m in self.last_messages if m["role"] == "system")
        evidence = system.partition("Direct dependency outputs")[2].splitlines()
        assert bool(evidence) == bool(dependencies)
        if dependencies:
            assert "read-only" in evidence[0]
            assert all(dep in evidence[0] for dep in dependencies)
            assert path not in evidence[0]

    async def reply(self, key, reader, writer):
        self.calls += 1
        if key == "Draft the specification for: pipeline":
            payload = tool("draft", "write", path=".baiji/specs/pipeline.md", content=DOC)
        elif key in ("staged", "escape", "drift"):
            payload = tool("draft", "write", path=f".baiji/specs/{key}.md", content=DOC)
        elif key == "implement":
            self.assert_scope(4, "core.py", [])
            payload = tool("too-early", "todo", action="update", id=1, status="done", note="skipped")
        elif key == "escape-stage":
            payload = batch(
                ("out1", "edit", dict(path="core.py", old_string="u < cap", new_string="True")),
                ("out2", "edit", dict(path="api.py", old_string="cap, 0", new_string="cap, n")),
            )
        elif key.startswith("Continue the saved task") or key.startswith("继续，按 todo"):
            system = "\n".join(m["content"] for m in self.last_messages if m["role"] == "system")
            assert "Active delivery stage" in system
            if "task IDs [2]" in system:
                self.assert_scope(2, "api.py", ['core.py'])
                payload = tool("api", "edit", path="api.py", old_string="cap, 0", new_string="cap, n")
            elif "task IDs [3]" in system:
                self.assert_scope(3, "report.py", ['core.py'])
                payload = tool("report", "write", path="report.py", content=REPORT)
            elif "task IDs [1]" in system:
                self.assert_scope(1, "check.py", ['api.py', 'report.py'])
                payload = tool("tests", "write", path="check.py", content=CHECK)
            else:
                raise AssertionError("wrong stage after resume")
        else:
            raise AssertionError("unexpected model request")
        writer.write(payload)

    def tool_step(self, m):
        uid = m["tool_call_id"]
        if uid == "too-early":
            assert "current stage" in m["content"]
            return tool("no-files", "todo", action="update", id=4, status="done", note="empty")
        if uid == "no-files":
            assert "net change" in m["content"] and "core.py" in m["content"]
            return tool("inspect", "read", path="core.py")
        if uid == "inspect":
            assert "u < cap" in m["content"]
            return tool("bad", "write", path="core.py", content="<<<<<<< broken\n")
        if uid == "bad":
            assert "Stage review" in m["content"] and (self.work / "core.py").read_text() == CORE
            return tool(
                "parse", "write", path="core.py", content="def fits(u, cap, n:\n    return True\n"
            )
        if uid == "parse":
            assert "syntax errors" in m["content"] and (self.work / "core.py").read_text() == CORE
            return tool("core", "write", path="core.py", content=CHANGED)
        if uid == "core":
            return tool("no-proof", "todo", action="update", id=4, status="done")
        if uid == "no-proof":
            assert "evidence" in m["content"]
            return tool(
                "closed", "todo", action="update", id=4, status="done", note="checked core predicate"
            )
        if uid in ("api", "report", "tests"):
            return tool(
                "closed",
                "todo",
                action="update",
                id={"api": 2, "report": 3, "tests": 1}[uid],
                status="done",
                note=f"reviewed {uid}",
            )
        if uid == "closed":
            system = "\n".join(msg["content"] for msg in self.last_messages if msg["role"] == "system")
            assert "task IDs [1]" in system, "unnecessary inference after an intermediate stage"
            schemas = {t["function"]["name"]: t["function"]["parameters"] for t in self.last_tools}
            assert "edit" not in schemas and "write" not in schemas
            assert schemas["todo"]["properties"]["action"]["enum"] == ["list"]
        return answer("stage complete")

    async def start(self, name, action="implement", code=0):
        draft = await self.cli("-e", name, "--design", "--stages", "--yes")
        check = await self.cli("spec", "check", name)
        assert [s["id"] for s in check["stages"]] == ["core", "api", "report", "tests"]
        session = draft["session_id"]
        result = await self.cli(
            "--session", session, "--approve-spec", check["digest"], "-e", action, "--yes", code=code
        )
        return session, result

    async def exercise(self):
        _, escape = await self.start("escape", "escape-stage", 2)
        assert escape["denied_tools"] > 0 and (self.work / "api.py").read_text() == API
        assert (self.work / "core.py").read_text() == CORE
        assert escape["usage"]["coding"]["edit_failures"]["denied"] >= 1
        sid, first = await self.start("staged")
        assert first["usage"]["coding"]["edit_failures"]["review"] == 2
        assert first["answer"] == "[Stage handoff] core (1/4)"
        d = first["task"]["delivery"]
        assert d["current"] == "api" and d["completed"] == 1 and d["ready"] == ["api", "report"], d
        assert first["task"]["next_id"] == 2 and d["reviewed_files"] == 1
        saved = await self.cli("session", "summary", sid)
        assert saved["task"]["delivery"] == d
        print(
            "Dependency order, batch isolation, premature closure, missing evidence and local review passed"
        )
        (self.work / "core.py").write_text(CHANGED + "# external\n")
        before = self.calls
        await self.cli("--session", sid, "-e", "/continue", "--yes", code=1)
        assert self.calls == before and (self.work / "core.py").read_text().endswith("# external\n")
        drift = await self.cli("session", "summary", sid)
        assert drift["task"]["blocker"] == "output_changed" and not drift["task"]["can_continue"]
        (self.work / "core.py").write_text(CHANGED)
        out = await self.cli(
            "--session", sid, "-e", "/continue", "--yes", "--verify", "--continue-until-done"
        )
        assert out["verification"]["coverage"] == dict(required=False,changed=4,matched=2,
                                                          direct_rules=2,downstream_rules=0)
        assert out["answer"] == "stage complete" and out["turns"] == 7
        assert out["runs"] == 3 and out["task"]["quality"] == "verified", out["task"]
        assert out["task"]["delivery"]["completed"] == 4
        assert out["verification"]["passed"] == 3 and out["verification"]["cases_passed"] == 4
        print(
            "External drift stopped before inference; resumed 3 stages, verified both consumers and 4 cases"
        )
        artifact = self.work / "task.json"
        artifact.write_text(json.dumps(out))
        evaluation = await self.cli("eval", "feature=task.json", "--require-delivery")
        assert evaluation["meets_delivery_gate"]
        out["task"]["delivery"]["reviewed_files"] -= 1
        artifact.write_text(json.dumps(out))
        incomplete = await self.cli("eval", "feature=task.json", "--require-delivery", code=3)
        assert not incomplete["meets_delivery_gate"]
        # A successful runner alone does not establish independent regression coverage.
        out["task"]["delivery"]["reviewed_files"] += 1
        for verification in (out["verification"], out["verification_history"][-1]):
            runner = verification["checks"][-1]
            runner["index"] = 1
            verification.update(checks=[runner], planned=1, passed=1)
        artifact.write_text(json.dumps(out))
        no_checks = await self.cli("eval", "feature=task.json", "--require-delivery", code=3)
        assert no_checks["meets_behavior_gate"] and not no_checks["meets_delivery_gate"]
        (self.work / "api.py").write_text(API)
        after = await self.cli("session", "summary", sid)
        assert after["task"]["status"] == "blocked" and after["task"]["quality"] != "verified"
        print(
            "Strict gate rejected incomplete reviews and missing independent checks; late drift revoked live status"
        )

    async def panel(self):
        async def keys(key, shown, raw):
            await key("/spec stages pipeline\r", 0.6)
            shown("write")
            await key("y", 0.65)
            await key("/spec check\r", 0.3)
            shown("Stage core")
            shown("Stage tests")
            shown("check.py")
            await key("/progress\r", 0.3)
            shown("edits 1 succeeded, 0 failed")

        await terminal(self, keys)
        print("Interactive stage planning and file ownership preview passed")


async def main():
    with tempfile.TemporaryDirectory(prefix="baiji-stages-") as tmp:
        fx = Stages(Path(tmp).resolve())
        async with await asyncio.start_server(fx.handle, "127.0.0.1", 0) as server:
            fx.setup(server.sockets[0].getsockname()[1])
            await fx.exercise()
            await fx.panel()


if __name__ == "__main__":
    if not __debug__ or os.name != "posix":
        raise SystemExit("requires unoptimized Python on Unix")
    asyncio.run(main())

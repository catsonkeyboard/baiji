#!/usr/bin/env python3
"""Exercise coordinated edits, reflection and verification on an isolated Python project."""
import asyncio
import json
from pathlib import Path
import tempfile

from stability import Fixture, delta, frame, response
from verify_automation import tool

BILLING = "def price(n):\n    return n\n"
SERVICE = "from billing import price\n\ndef quote(n):\n    return price(n)\n"


def answer(text):
    return response(delta(text) + b"data: [DONE]\n\n")


def edits(first, second, caller="service.py"):
    calls = []
    for i, (path, old, new) in enumerate([
        ("billing.py", "def price(n):", "def total(n):"),
        (caller, second, second.replace("price", "total")),
    ]):
        args = {"path": path, "old_string": old, "new_string": new}
        calls.append(dict(index=i, id=first + str(i), type="function",
                          function=dict(name="edit", arguments=json.dumps(args))))
    return response(frame({"tool_calls": calls}) + frame({}, "tool_calls") + b"data: [DONE]\n\n")


class Coding(Fixture):
    def setup(self, port):
        self.configure(port)
        config = self.data / "config.json"
        cfg = json.loads(config.read_text())
        cfg["max_turns"] = 16
        cfg["policy"].update(require_confirmation_tools=["write", "edit", "bash"],
                             max_tool_output_bytes=16384, verify_repair_attempts=2, auto_verify=False)
        config.write_text(json.dumps(cfg))
        folder = self.work / ".baiji"
        folder.mkdir()
        (folder / "verify.json").write_text(json.dumps({"commands": ["python3 -B check.py"]}))
        (self.work / "check.py").write_text(
            "from service import quote\n"
            "if quote(21) != 42:\n"
            "    print('building' * 300)\n"
            "    print('AssertionError: MIDDLE_CANARY expected 42 for quote(21)')\n"
            "    print('summary' * 400)\n"
            "    raise SystemExit(1)\n"
        )
        self.billing = self.work / "billing.py"
        self.service = self.work / "service.py"
        self.billing.write_text(BILLING)
        self.service.write_text(SERVICE)
        (self.work / "notes.txt").write_text("REAL_CONTEXT_MARK\n" + "".join(f"sample-{i} library callsite for related module\n" for i in range(70)))
        self.repairs = 0

    async def reply(self, key, reader, writer):
        if key == "implement":
            payload = tool("plan", "todo", action="plan", steps=["rename contract and caller"],
                           check="read back both names before verification")
        elif key.startswith("Fix the failed verification"):
            self.repairs += 1
            assert "MIDDLE_CANARY" in key and "Category: test" in key, key[:250]
            repeated = "true" if self.repairs == 2 else "false"
            assert "Repeated diagnostic: " + repeated in key
            assert "Investigation: " + ("reconsider" if self.repairs == 2 else "reproduce") in key
            if self.repairs == 1:
                payload = answer("First hypothesis did not fix the issue")
            else:
                payload = tool("fix", "edit", path="billing.py", old_string="return n", new_string="return n * 2")
        elif key in ("duplicate-read", "compression-off"):
            self.compressed = key == "duplicate-read"
            payload = tool("read1", "grep", path="notes.txt", pattern=".", structure=False)
        elif key in ("pages-on", "pages-off"):
            self.compact_pages = key == "pages-on"
            payload = tool("first-page", "read", path="notes.txt", mode="versioned", offset=1, limit=53)
        elif key == "bad-match":
            payload = edits("bad", "no_such_price")
        elif key == "alias":
            payload = edits("alias", "def price(n):", "./billing.py")
        else:
            assert key in ("allow", "deny", "conflict", "cancel")
            payload = edits("batch", SERVICE)
        writer.write(payload)

    def tool_step(self, message):
        uid = message["tool_call_id"]
        if uid == "plan":
            assert "rename contract" in message["content"]
            return edits("mismatch", "no_such_price")
        if uid == "mismatch1":
            assert self.billing.read_text() == BILLING and self.service.read_text() == SERVICE
            assert any("[Edit review]" in m.get("content", "") for m in self.last_messages[-2:])
            return edits("correct", SERVICE)
        if uid == "correct1":
            return tool("done1", "todo", action="update", id=1, status="done", note="renamed both files")
        if uid == "done1":
            return tool("inspect1", "read", path="billing.py")
        if uid == "inspect1":
            assert "def total" in message["content"]
            return tool("inspect2", "read", path="service.py")
        if uid == "inspect2":
            assert "return total" in message["content"]
            return tool("done2", "todo", action="update", id=2, status="done", note="read back")
        if uid == "first-page":
            return tool("second-page", "read", path="notes.txt", mode="versioned", offset=22, limit=50)
        if uid == "second-page":
            prior, latest = [m["content"] for m in self.last_messages if m["role"] == "tool"]
            assert ("Repeated lines omitted" in prior) == self.compact_pages
            assert "REAL_CONTEXT_MARK" in prior and "sample-19 " in prior
            assert ("sample-20 " in prior) != self.compact_pages
            assert "sample-20 " in latest and "sample-69 " in latest
            assert latest.startswith("[revision ") and prior.startswith("[revision ")
            self.page_bytes = len(prior.encode()) + len(latest.encode())
        if uid == "read1":
            return tool("read2", "grep", path="notes.txt", pattern=".", structure=False)
        if uid == "read2":
            results = [m["content"] for m in self.last_messages if m["role"] == "tool"]
            assert len(results) == 2 and "REAL_CONTEXT_MARK" in results[1]
            if self.compressed:
                assert "Repeated read" in results[0]
            else:
                assert results[0] == results[1]
            self.sizes = [len(r.encode()) for r in results]
        return answer("finished")

    async def run_cli(self, prompt, *args):
        async with self.process("-e", prompt, "--json", "--yes", *args) as proc:
            out, err = await asyncio.wait_for(proc.communicate(), 30)
        assert proc.returncode == 0, (proc.returncode, err[-300:], out[-700:])
        report = json.loads(out)
        log = (self.data / "sessions" / (report["session_id"] + ".jsonl")).read_text()
        assert "MIDDLE_CANARY" not in log and "[Edit review]" not in log and "Repeated read:" not in log
        return report, log

    async def exercise(self):
        report, log = await self.run_cli("duplicate-read")
        assert log.count("REAL_CONTEXT_MARK") == 2
        print("Repeated search bytes: previous copy / latest original", self.sizes)
        pages, log = await self.run_cli("pages-on")
        assert "Repeated lines omitted" not in log and log.count("sample-31 ") == 2
        compact = self.page_bytes
        saved = pages["usage"]["coding"]["read_tokens_saved"]
        assert saved > 0 and pages["usage"]["coding"]["repeated_reads"] == 0
        path = self.data / "config.json"
        settings = json.loads(path.read_text())
        settings["policy"]["compression_enabled"] = False
        path.write_text(json.dumps(settings))
        await self.run_cli("compression-off")
        pages, _ = await self.run_cli("pages-off")
        assert self.page_bytes > compact and pages["usage"]["coding"]["read_tokens_saved"] == 0
        print(f"Overlapping page bytes: {self.page_bytes} -> {compact}, estimated tokens saved: {saved}")
        settings["policy"]["compression_enabled"] = True
        path.write_text(json.dumps(settings))
        report, log = await self.run_cli("implement", "--verify")
        assert self.repairs == report["repairs"] == 2
        assert [v["strategy"] for v in report["verification_history"]] == ["reproduce","reconsider",None]
        assert [v["status"] for v in report["verification_history"]] == ["failed", "failed", "passed"]
        assert report["task"]["done"] == report["task"]["total"] == 2
        assert self.billing.read_text() == "def total(n):\n    return n * 2\n"
        assert self.service.read_text() == SERVICE.replace("price", "total")
        assert len(report["changes"]) == 2
        print("Plan, failed preflight, corrected pair, read-back, repeated failure and real Python recheck passed")
        print("Duplicate read reduced in request only. Both originals retained in the session.")

    async def approval(self, prompt):
        self.billing.write_text(BILLING)
        self.service.write_text(SERVICE)
        events, approvals = [], []
        async with self.process("serve") as proc:
            async def send(payload):
                proc.stdin.write(json.dumps(payload).encode() + b"\n")
                await proc.stdin.drain()
            params = dict(runId="r", prompt=prompt, cwd=str(self.work))
            if prompt != "deny":
                params["protocolVersion"] = 2
            await send(dict(id="new", method="run/start", params=params))
            while True:
                row = json.loads(await asyncio.wait_for(proc.stdout.readline(), 8))
                if row.get("method") == "approval/request":
                    info = row["params"]
                    assert info["fileChange"]["kind"] == "edit" and "def price" not in str(info)
                    assert self.billing.read_text() == BILLING and self.service.read_text() == SERVICE
                    approvals.append(info["summary"])
                    if prompt == "deny":
                        assert "editGroup" not in info
                    else:
                        assert info["editGroup"] == {"index": len(approvals), "total": 2}
                        assert f"{len(approvals)}/2" in info["summary"]
                    if len(approvals) == 2:
                        if prompt == "conflict":
                            self.service.write_text("external\n")
                        if prompt == "cancel":
                            await send(dict(id="cancel", method="run/cancel", params={"runId": "r"}))
                            continue
                    decision = "deny" if prompt == "deny" and len(approvals) == 2 else "allow"
                    await send(dict(id=row["id"], result=dict(decision=decision)))
                elif row.get("method") == "run/event":
                    event = row["params"]["event"]
                    events.append(event)
                    if event["type"] in ("completed", "failed", "cancelled"):
                        break
                else:
                    assert "result" in row, row
            expected = {"cancel": "cancelled", "deny": "completed", "allow": "completed"}.get(prompt, "failed")
            assert events[-1]["type"] == expected, events[-1]
            if expected == "failed":
                task = [e["task"] for e in events if e["type"] == "progress"][-1]
                assert task["quality"] == "incomplete" and task["nextAction"] == "inspect_edits"
                assert task["unresolvedEdits"] == (1 if prompt == "alias" else 2), task
            rest, _ = await asyncio.wait_for(proc.communicate(), 5)
            assert not rest and proc.returncode == 0
        assert len(approvals) == (0 if prompt in ("bad-match", "alias") else 2), approvals
        finished = [e for e in events if e["type"] == "tool_finished"]
        assert len(finished) == 2 and [e["callId"] for e in finished] == [
            e["callId"] for e in events if e["type"] == "tool_started"]
        assert all(e["ok"] == (prompt == "allow") for e in finished), finished
        assert self.billing.read_text() == (BILLING.replace("price","total") if prompt == "allow" else BILLING)
        expected = SERVICE.replace("price","total") if prompt == "allow" else SERVICE
        assert self.service.read_text() == ("external\n" if prompt == "conflict" else expected)
        print("File group", prompt, "passed")


async def main():
    with tempfile.TemporaryDirectory(prefix="baiji-coding-") as tmp:
        fx = Coding(Path(tmp).resolve())
        async with await asyncio.start_server(fx.handle, "127.0.0.1", 0) as server:
            fx.setup(server.sockets[0].getsockname()[1])
            for mode in ("bad-match", "alias", "deny", "conflict", "cancel", "allow"):
                await fx.approval(mode)
            fx.billing.write_text(BILLING)
            fx.service.write_text(SERVICE)
            await fx.exercise()


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("requires unoptimized Python")
    asyncio.run(main())

#!/usr/bin/env python3
"""Offline migrations, real PTY and synthetic provider. No external model."""
import asyncio
import json
from pathlib import Path
import tempfile

from stability import Fixture, delta, response
from terminal_fixture import terminal
from verify_automation import tool, check


def answer():
    return response(delta("done") + b"data: [DONE]\n\n")


class Core(Fixture):
    def setup(self, port):
        self.configure(port)
        for folder in ("domain", "channels", "archive", "tests"):
            (self.work / folder).mkdir()
        self.target = self.work / "domain/window.py"
        self.target.write_text("def accepts(a, b, t):\n    return a <= t < b\n")
        (self.work / "archive/window.py").write_text(self.target.read_text())
        (self.work / "archive/report.py").write_text(
            "from archive.window import accepts\ndef legacy():\n    return accepts(0, 2, 1)\n")
        self.clients = [self.work / f"channels/{name}.py" for name in ("preview", "submit")]
        for file in self.clients:
            file.write_text(f"from domain.window import accepts\ndef {file.stem}():\n    return accepts(0, 2, 1)\n")
        (self.work / "tests/test_entry.py").write_text(
            "from channels.preview import preview\ndef test_slot():\n    assert preview()\n")
        self.rename = ["migration", "domain/window.py#accepts", "within_slot"]
        self.effort = []

    async def query(self, *args, code=0):
        async with self.process("index", *args, "--json") as proc:
            raw, err = await asyncio.wait_for(proc.communicate(), 15)
        assert proc.returncode == code, (args, proc.returncode, err[-160:], raw[:180])
        if code == 1:
            return None
        return json.loads(raw)

    async def migration(self):
        before = await self.query(*self.rename)
        assert before["migration"]["old_users"] == 2
        assert before["migration"]["tests"] == ["tests/test_entry.py"]
        path = self.work / "before.json"
        path.write_text(json.dumps(before))
        gate = [*self.rename, "--baseline", path.name]
        keep = await self.query(*self.rename, "keep")
        (self.work / "keep.json").write_text(json.dumps(keep))
        keep_gate = [*self.rename, "keep", "--baseline", "keep.json"]
        await self.query("migration", "domain/window.py#accepts", "wrong", "--baseline", path.name, code=1)
        await self.query("migration", "../escape.py#accepts", "new", code=1)
        (self.work / "linked.json").symlink_to(path)
        await self.query(*self.rename, "--baseline", "linked.json", code=1)
        await self.query(*self.rename, "keep", "--baseline", path.name, code=1)
        self.target.write_text(self.target.read_text().replace("accepts", "within_slot"))
        first, second = self.clients
        first.write_text(first.read_text().replace("accepts", "within_slot"))
        partial = await self.query(*gate, code=3)
        assert partial["migration"]["status"] == "stale_candidates"
        assert partial["comparison"]["missing"] == ["channels/submit.py#submit"]
        assert all("archive" not in hit["anchor"]["path"] for hit in partial["hits"])
        second.write_text("def submit():\n    return True\n")
        missing = await self.query(*gate, code=3)
        assert missing["comparison"]["status"] == "missing_callers"
        second.write_text("from domain.window import within_slot\n\ndef submit():\n    return within_slot(0, 2, 1)\n")
        result = await self.query(*gate)
        assert result["comparison"] == dict(passed=True, migrated=2, expected=2, missing=[], status="matched")
        assert (await self.query(*keep_gate, code=3))["comparison"]["status"] == "check_compatibility"
        self.target.write_text(self.target.read_text() + "\ndef accepts(a, b, t):\n    return within_slot(a, b, t)\n")
        assert (await self.query(*keep_gate))["comparison"]["passed"]
        assert (await self.query(*gate, code=3))["comparison"]["status"] == "check_compatibility"
        limited = await self.query("migration", "in:domain", "in:channels", *keep_gate[1:], code=3)
        assert limited["comparison"]["status"] == "incomplete"
        assert not self.requests
        print("Two caller identities, stale and dropped consumers, compatibility, scope and baseline integrity passed")

    async def reply(self, key, reader, writer):
        self.effort.append(self.last_effort)
        if key == "investigate":
            payload = tool("first", "read", path="channels/preview.py")
        elif key == "repair case":
            payload = tool("failed", "edit", path="channels/preview.py", old_string="never", new_string="ok")
        elif key == "inspect migration":
            payload = tool("audit", "imports", direction="migration", target="domain/window.py#accepts within_slot keep")
        else:
            payload = answer()
        writer.write(payload)

    def tool_step(self, msg):
        self.effort.append(self.last_effort)
        uid = msg["tool_call_id"]
        if uid == "first":
            return tool("change", "edit", path="channels/preview.py", old_string="(0, 2, 1)", new_string="(0, 3, 1)")
        if uid == "change":
            return tool("second", "read", path="channels/submit.py")
        if uid == "audit":
            assert "review_compatibility" in msg["content"]
        return answer()

    async def adaptive(self):
        config = self.data / "config.json"
        cfg = json.loads(config.read_text())
        cfg["policy"]["adaptive_thinking"] = True
        cfg["thinking"] = "high"
        config.write_text(json.dumps(cfg))
        _, result = await check(self,"investigate","--yes")
        assert self.effort == ["low", "low", "medium", "high"], self.effort
        assert result["usage"]["effort"] == dict(minimal=0,low=2,medium=1,high=1,last_reason="multiple_files")
        self.effort.clear()
        _, result = await check(self,"repair case","--yes",code=2)
        assert self.effort == ["low","high"] and result["usage"]["effort"]["last_reason"] == "edit_failure"
        await check(self,"inspect migration")
        assert self.effort[-2:] == ["high","high"]
        cfg["thinking"] = "medium"
        config.write_text(json.dumps(cfg))
        await check(self,"refactor across modules")
        assert self.last_effort == "medium"
        cfg["thinking"] = None
        config.write_text(json.dumps(cfg))
        await check(self,"refactor across modules")
        assert self.last_effort is None
        cfg["thinking"] = "high"
        cfg["policy"]["adaptive_thinking"] = False
        config.write_text(json.dumps(cfg))
        await check(self,"plain")
        assert self.last_effort == "high"
        print("Adaptive request changes, ceiling, off switch, failure and fixed effort passed")

    async def panel(self):
        async def keys(key,shown,_raw):
            await key("/index migration domain/window.py#accepts within_slot keep\r", .55)
            shown("Review both contracts")
            await key("\x1b")
            await key("plain\r", .6)
            await key("/progress\r", .3)
            shown("Reasoning turns")
        await terminal(self,keys)
        print("PTY migration review and reasoning count passed")


async def main():
    with tempfile.TemporaryDirectory(prefix="baiji-core-") as tmp:
        fx = Core(Path(tmp).resolve())
        async with await asyncio.start_server(fx.handle,"127.0.0.1",0) as server:
            fx.setup(server.sockets[0].getsockname()[1])
            await fx.migration()
            await fx.adaptive()
            await fx.panel()


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("requires unoptimized Python")
    asyncio.run(main())

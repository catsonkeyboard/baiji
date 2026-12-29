#!/usr/bin/env python3
"""Skills, plugins and managed MCP acceptance with isolated HOME, PTY and loopback."""

import asyncio
import json
from pathlib import Path
import re
import sys
import tempfile

from stability import BINARY, Fixture, delta, response
from terminal_fixture import terminal
from verify_automation import tool


class Skills(Fixture):
    async def handle(self, reader, writer):
        try:
            headers = await reader.readuntil(b"\r\n\r\n")
            if headers.startswith(b"GET "):
                writer.write(
                    response(
                        b'{"data":[{"id":"fixture-1","context_length":8192}]}',
                        mime="application/json",
                    )
                )
            else:
                size = int(re.search(rb"(?im)^content-length:\s*(\d+)", headers)[1])
                payload = json.loads(await reader.readexactly(size))
                self.received.append(payload)
                last = payload["messages"][-1]
                if last["role"] == "user" and last["content"] == "read-checklist":
                    writer.write(tool("instructions", "skill", name="audit"))
                elif last["role"] == "tool" and last["tool_call_id"] == "instructions":
                    writer.write(tool("file", "skill", name="audit", file="helper.md"))
                else:
                    writer.write(
                        response(
                            delta(
                                "checked-"
                                + (
                                    "helper"
                                    if last["role"] == "tool"
                                    else last["content"]
                                )
                            )
                            + b"data: [DONE]\n\n"
                        )
                    )
            await writer.drain()
        finally:
            writer.close()


async def main():
    binary = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else BINARY
    mock = binary.with_name("mock-mcp-server")
    assert mock.is_file(), "Build the workspace including mock-mcp-server first"
    with tempfile.TemporaryDirectory() as temp:
        fx = Skills(Path(temp).resolve(), binary)
        fx.received = []
        user = fx.data / "skills" / "user-review"
        project = fx.work / ".baiji" / "skills" / "workspace-review"
        for folder in [user, project]:
            folder.mkdir(parents=True)
        user.joinpath("SKILL.md").write_text(
            "---\nname: audit\ndescription: SHADOWED\n---\nUSER-CANARY"
        )

        def manifest(label):
            project.joinpath("SKILL.md").write_text(
                f"---\nname: audit\ndescription: {label}\n---\nPROJECT-CANARY"
            )

        manifest("FIRST-DESCRIPTION")
        project.joinpath("helper.md").write_text("HELPER-CANARY")
        (project.parent / "broken").mkdir()
        (fx.work / "mcporter.json").write_text(
            json.dumps(
                {
                    "mcpServers": {
                        "fixture": {
                            "command": str(mock),
                            "env": {"SYNTHETIC": "SERVER-CANARY"},
                        },
                        "unavailable": {"command": str(fx.work / "no-such-server")},
                    }
                }
            )
        )
        async with fx.process("--trust-mcp") as proc:
            await asyncio.wait_for(proc.communicate(), 10)
            assert proc.returncode == 0
        async with await asyncio.start_server(fx.handle, "127.0.0.1", 0) as server:
            fx.configure(server.sockets[0].getsockname()[1])
            config = fx.data / "config.json"
            original = config.read_bytes()

            async def scenario(key, shown, raw):
                async def wait(label):
                    for _ in range(50):
                        try:
                            shown(label)
                            return
                        except AssertionError:
                            await key("", 0.1)
                    shown(label)

                await key("/skills\r")
                await wait("FIRST-DESCRIPTION")
                await key("3")
                await wait("safety")
                await wait("clock")
                await key("4")
                await wait("mcp__fixture__echo")
                await key("/echo\r")
                await wait("text*")
                await key("\x1b")
                await key("5")
                await wait("SKILL.md missing")
                await wait("Another folder")
                await wait("unavailable")
                assert not fx.received
                await key("1")
                await key(" ")
                await wait("Session off")
                manifest("UPDATED-DESCRIPTION")
                await key("r")
                await wait("Skills reloaded")
                await wait("UPDATED-DESCRIPTION")
                await wait("Session off")
                await key("\x1b")
                await key("/status\r")
                await wait("skills: on (1 disabled)")
                await key("while-off\r")
                await wait("checked-while-off")
                last = fx.received[-1]
                assert "skill" not in [t["function"]["name"] for t in last["tools"]]
                assert "UPDATED-DESCRIPTION" not in str(last)
                await key("/skills enable audit\r")
                await wait("Active 1/1")
                await key("\x1b")
                await key("read-checklist\r")
                await wait("checked-helper")
                request, body, extra = fx.received[-3:]
                assert "skill" in [t["function"]["name"] for t in request["tools"]]
                assert "UPDATED-DESCRIPTION" in str(
                    request["messages"]
                ) and "PROJECT-CANARY" not in str(request)
                assert "PROJECT-CANARY" in str(body["messages"][-1])
                assert "HELPER-CANARY" in str(extra["messages"][-1])
                assert all(
                    "SHADOWED" not in str(payload)
                    and "SERVER-CANARY" not in str(payload)
                    for payload in fx.received
                )
                await key("/skills history\r")
                await wait("Supporting file")
                await wait("Instructions")
                await wait("Calls 2")
                await key("\x1b")
                project_cfg = fx.work / ".baiji/config.json"
                project_cfg.write_text("{")
                await key("/skills reload\r")
                await wait("current skills were kept")
                await wait("Active 1/1")
                project_cfg.write_text(json.dumps({"skills": {"disabled": ["audit"]}}))
                await key("r")
                await wait("Disabled by configuration")
                await key(" ")
                await wait("Active 0/1")
                await key("\x1b")
                project_cfg.write_text("{}")
                await key("/skills reload\r")
                await wait("Active 1/1")
                await key("\x1b")
                assert len(fx.received) == 4
                assert b"SERVER-CANARY" not in raw

            await terminal(fx, scenario, BAIJI_SKILLS="on")
            assert config.read_bytes() == original
            saved = "".join(
                p.read_text(errors="replace")
                for p in fx.data.rglob("*")
                if p.is_file() and user not in p.parents
            )
            assert "/skills enable" not in saved and "/skills history" not in saved
            assert "SERVER-CANARY" not in saved
            print(
                "Skills PTY, reload rollback, session disable, schema and prompt consistency, calls, plugins, MCP tools and diagnostics passed"
            )

            async def chinese(key, shown, raw):
                await key("/skills\r", 0.4)
                shown("技能与扩展")
                shown("关闭技能")
                await key(" ")
                shown("持久设置")
                await key("\x1b")

            zh = json.loads(original)
            zh["ui"] = {"language": "zh"}
            config.write_text(json.dumps(zh))
            await terminal(fx, chinese)
            print("Chinese interface and BAIJI_SKILLS global override passed")


if __name__ == "__main__":
    asyncio.run(main())

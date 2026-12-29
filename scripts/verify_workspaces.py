#!/usr/bin/env python3
"""Isolated two-project CLI and PTY acceptance with a synthetic loopback provider."""

import asyncio
import json
from pathlib import Path
import sys
import tempfile

from stability import BINARY, Fixture, delta, response
from terminal_fixture import terminal
from verify_automation import tool


class Workspaces(Fixture):
    async def reply(self, key, reader, writer):
        self.contexts[key] = (self.last_model, self.last_messages)
        if key == "remember-A":
            payload = tool("note", "memory", action="add", fact="MEMORY-ONLY-ALPHA")
        elif key.startswith("read-"):
            payload = tool(key, "read", path="workspace.txt")
        elif key.startswith("extra-"):
            payload = tool(key, "read", path=str(self.extra / "neighbor.txt"))
        elif key.startswith("change-"):
            payload = tool(key, "write", path="changed.txt", content=key)
        elif key == "foreign-read":
            payload = tool(key, "recall", session=self.previous)
        elif key == "wait-here":
            self.waiting.set()
            await asyncio.wait_for(self.release.wait(), 15)
            payload = self.answer(key)
        else:
            payload = self.answer(key)
        writer.write(payload)

    def answer(self, key):
        return response(delta("DONE-" + key) + b"data: [DONE]\n\n")

    def tool_step(self, msg):
        key = msg["tool_call_id"]
        self.tool_outputs[key] = msg["content"]
        return self.answer(key)


async def main():
    binary = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else BINARY
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp).resolve()
        fx = Workspaces(root, binary)
        fx.work = root / "alpha" / "app"
        other = root / "beta area" / "app"
        fx.extra = root / "shared code"
        broken = root / "broken"
        fx.contexts = {}
        fx.waiting, fx.release = asyncio.Event(), asyncio.Event()
        for folder, label in [
            (fx.work, "alpha"),
            (other, "beta"),
            (fx.extra, "extra"),
            (broken, "broken"),
        ]:
            (folder / ".baiji").mkdir(parents=True)
            (folder / ".baiji/config.json").write_text(
                json.dumps({"model": label + "-model"})
            )
            (folder / "workspace.txt").write_text("SOURCE-" + label)
            (folder / ".baiji/system.md").write_text("INSTRUCTIONS-" + label)
        (fx.extra / "neighbor.txt").write_text("EXTRA-FILE")
        (broken / ".baiji/config.json").write_text("{")
        (fx.data / "prompt-history.jsonl").write_text('{"text":"LEGACY-SENSITIVE"}\n')
        async with await asyncio.start_server(fx.handle, "127.0.0.1", 0) as server:
            fx.configure(server.sockets[0].getsockname()[1])
            config = fx.data / "config.json"
            cfg = json.loads(config.read_text())
            cfg["policy"].update(
                auto_verify=False, require_confirmation_tools=["write"]
            )
            cfg["hooks"] = {"run_start": [{"command": "pwd > hook-root.txt"}]}
            config.write_text(json.dumps(cfg))
            original = config.read_bytes()

            async def cli(*args, code=0):
                async with fx.process(*args) as proc:
                    out, err = await asyncio.wait_for(proc.communicate(), 15)
                assert proc.returncode == code, (args[0], err[:180], out[:120])
                return json.loads(out) if out else None

            report = await cli(
                "-C",
                str(other),
                "--add-dir",
                "../../shared code",
                "-e",
                "extra-cli",
                "--json",
                "--output",
                "answer.json",
            )
            assert report["model"] == "beta-model"
            assert (other / "answer.json").exists() and not (
                fx.work / "answer.json"
            ).exists()
            assert "EXTRA-FILE" in fx.tool_outputs["extra-cli"]
            assert "INSTRUCTIONS-extra" not in str(fx.contexts["extra-cli"])
            await cli("-C", str(other), "-e", "extra-denied", "--json", code=2)
            assert "EXTRA-FILE" not in fx.tool_outputs["extra-denied"]
            await cli("-e", "remember-A", "--json")
            assert "MEMORY-ONLY-ALPHA" in fx.tool_outputs["note"]
            first = await cli("-e", "read-A", "--json")
            assert "SOURCE-alpha" in fx.tool_outputs["read-A"]
            fx.previous = first["session_id"]
            before = len(fx.contexts)
            await cli(
                "-C",
                str(other),
                "--session",
                fx.previous,
                "-e",
                "wrong",
                "--json",
                code=1,
            )
            assert len(fx.contexts) == before
            data = await cli("projects", "list", "--json")
            assert len(data) == 2 and data[0]["current"]
            print(
                "CLI workdir, relative output, additional roots, no inherited grant and cross-project resume refusal passed"
            )

            async def scenario(key, shown, raw):
                async def wait(label):
                    for _ in range(60):
                        try:
                            shown(label)
                            return
                        except AssertionError:
                            await key("", 0.1)
                    shown(label)

                async def switch(command, confirm, after):
                    await key(command + "\r")
                    await wait(confirm)
                    await key("y", 0.55)
                    await wait(after)

                await key("read-first\r", 0.7)
                await wait("DONE-read-first")
                await key("unsent-draft\x1b[19~")
                await wait("Projects")
                await key("\x1b[B\r")
                await wait("Finish the draft")
                await key("\x1b")
                await wait("unsent-draft")
                await key("\x15")
                await switch(
                    f"/projects open {broken}",
                    "Open the latest",
                    "Check target configuration",
                )
                await key("\x1b")
                await wait("DONE-read-first")
                await key("/projects open " + str(other) + "\r")
                await wait("Open the latest")
                await key("\x1b[200~y\x1b[201~")
                await wait("Open the latest")
                await key("n")
                await key("\x1b")
                await wait("DONE-read-first")
                await key("wait-here\r")
                await asyncio.wait_for(fx.waiting.wait(), 3)
                await key("\x1b[19~")
                await key("\x1b[B\r")
                await wait("Wait for the current task")
                await key("\x1b")
                fx.release.set()
                await wait("DONE-wait-here")
                await switch(
                    "/projects open " + str(other),
                    "Open the latest",
                    "DONE-extra-denied",
                )
                await key("read-second\r")
                await wait("DONE-read-second")
                assert "SOURCE-beta" in fx.tool_outputs["read-second"]
                model, messages = fx.contexts["read-second"]
                assert model == "beta-model" and "INSTRUCTIONS-beta" in str(messages)
                assert not any(
                    s in str(messages)
                    for s in [
                        "MEMORY-ONLY-ALPHA",
                        "INSTRUCTIONS-alpha",
                        "read-first",
                        "wait-here",
                    ]
                )
                assert (other / "hook-root.txt").read_text().strip() == str(other)
                await key("foreign-read\r")
                await wait("DONE-foreign-read")
                assert "SOURCE-alpha" not in fx.tool_outputs["foreign-read"]
                assert "not found" in fx.tool_outputs["foreign-read"]
                await key("change-B\r")
                await wait("change-B")
                await wait("changed.txt")
                assert not (other / "changed.txt").exists()
                await key("y", 0.5)
                await wait("DONE-change-B")
                assert (other / "changed.txt").read_text() == "change-B"
                assert not (fx.work / "changed.txt").exists()
                await switch(
                    "/projects add-dir " + str(fx.extra),
                    "Keep this session",
                    "DONE-change-B",
                )
                await key("extra-granted\r")
                await wait("DONE-extra-granted")
                assert "EXTRA-FILE" in fx.tool_outputs["extra-granted"]
                assert str(fx.extra) in str(fx.contexts["extra-granted"][1][0])
                await switch(
                    "/projects remove-dir " + str(fx.extra),
                    "Keep this session",
                    "DONE-extra-granted",
                )
                await key("extra-removed\r")
                await wait("DONE-extra-removed")
                assert "EXTRA-FILE" not in fx.tool_outputs["extra-removed"]
                await key("\x1b[19~")
                await wait("Projects")
                await key("/alpha\r")
                await key("\r")
                await wait("Open the latest")
                await key("y", 0.5)
                await wait("DONE-wait-here")
                await key("\x1b[A")
                await wait("wait-here")
                await key("\x15")
                await key("back-again\r")
                await wait("DONE-back-again")
                model, messages = fx.contexts["back-again"]
                assert model == "alpha-model" and "MEMORY-ONLY-ALPHA" in str(messages)
                assert "read-first" in str(messages) and "read-second" not in str(
                    messages
                )
                assert (fx.work / "hook-root.txt").read_text().strip() == str(fx.work)
                assert b"LEGACY-SENSITIVE" not in raw and b"fixture-only" not in raw

            await terminal(fx, scenario, BAIJI_HOOKS="on")
            assert original == config.read_bytes()
            history = [
                p.read_text() for p in (fx.data / "prompt-history").glob("*.jsonl")
            ]
            assert len(history) == 2 and all("/projects " not in s for s in history)
            assert any("back-again" in s and "read-second" not in s for s in history)
            assert any("read-second" in s and "back-again" not in s for s in history)
            recent = (fx.data / "projects.json").read_text()
            assert not any(
                v in recent
                for v in [
                    "fixture-only",
                    "read-first",
                    "shared code",
                    "MEMORY-ONLY-ALPHA",
                    "broken",
                ]
            )
            print(
                "TUI switch, failed setup rollback, drafts, busy guard, prompt isolation, hooks, approvals, memory, recall and temporary grants passed"
            )

            # Reopening a new project picks up its local UI settings.
            (other / ".baiji/config.json").write_text(
                json.dumps({"model": "beta-model", "ui": {"language": "zh"}})
            )

            async def chinese(key, shown, raw):
                await key("/projects pin " + str(other) + "\r")
                shown("Pin this project")
                await key("y")
                shown("Project list updated")
                await key("\x1b")
                await key("/projects new " + str(other) + "\r")
                shown("Start a new session")
                await key("y", 0.75)
                await key("\x1b[19~")
                shown("项目管理")
                shown("当前项目")
                await key("\x1b")
                await key("read-fresh\r", 0.8)
                shown("DONE-read-fresh")
                first = fx.contexts["read-fresh"]
                assert first[0] == "beta-model"
                assert "read-second" not in str(first[1]) and "read-first" not in str(
                    first[1]
                )
                await key("/projects forget " + str(fx.work) + "\r")
                shown("从最近项目中移除此项")
                await key("y")
                shown("项目列表已更新")
                await key("\x1b")

            await terminal(fx, chinese)
            rows = await cli("projects", "--json")
            assert (
                len(rows) == 1 and rows[0]["pinned"] and rows[0]["path"] == str(other)
            )
            assert (fx.work / "workspace.txt").exists() and len(fx.sessions()) >= 4
            print(
                "Pinned projects, new sessions, project language and forgetting metadata only passed"
            )

            # The two projects have identical names AND identical MCP bytes.
            # Inspection must never launch the configured command.
            mcp = json.dumps({"mcpServers": {"sample": {"command": "DO-NOT-RUN"}}})
            for folder in [fx.work, other]:
                (folder / "mcporter.json").write_text(mcp)
            async with fx.process("--trust-mcp") as proc:
                await asyncio.wait_for(proc.communicate(), 5)
                assert proc.returncode == 0
            first = await cli("skills", "doctor", "--json")
            second = await cli("-C", str(other), "skills", "doctor", "--json")
            assert first["mcp"]["state"] == "trusted"
            assert second["mcp"]["state"] == "untrusted"
            assert await cli("projects", "--json") == rows
            print(
                "Identical MCP configuration remains independently trusted per canonical root"
            )


if __name__ == "__main__":
    asyncio.run(main())

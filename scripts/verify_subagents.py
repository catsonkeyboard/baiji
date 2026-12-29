#!/usr/bin/env python3
"""Loopback acceptance of parallel subagent execution, per-task control and isolated output."""

import asyncio
import json
from pathlib import Path
import re
import sys
import tempfile

from stability import BINARY, Fixture, delta, frame, response
from terminal_fixture import terminal
from verify_automation import validator

USAGE = b'data: {"choices":[],"usage":{"prompt_tokens":31,"completion_tokens":9,"total_tokens":40}}\n\ndata: [DONE]\n\n'


def children(prompts):
    calls = []
    for i, prompt in enumerate(prompts):
        args = {"prompt": prompt}
        if prompt != "fast":
            args["agent"] = "inspect"
        calls.append(
            dict(
                index=i,
                id=f"child-{i}",
                type="function",
                function=dict(name="task", arguments=json.dumps(args)),
            )
        )
    return response(frame({"tool_calls": calls}) + frame({}, "tool_calls") + USAGE)


def answer(text):
    return response(delta(text) + USAGE)


class Subtasks(Fixture):
    async def handle(self, reader, writer):
        try:
            headers = await reader.readuntil(b"\r\n\r\n")
            if headers.startswith(b"GET "):
                payload = response(
                    b'{"data":[{"id":"fixture-1","context_length":64000}]}',
                    mime="application/json",
                )
            else:
                size = int(re.search(rb"(?im)^content-length:\s*(\d+)", headers)[1])
                req = json.loads(await reader.readexactly(size))
                self.received.append(req)
                last = req["messages"][-1]
                prompt = last["content"]
                if last["role"] == "tool":
                    self.parent_result = req
                    payload = answer("PARENT-DONE")
                elif prompt == "delegate":
                    payload = children(["slow", "fast", "unstable"])
                elif prompt == "serial":
                    payload = children(["slow", "fast"])
                elif prompt == "cli":
                    payload = children(["fast", "steady"])
                elif prompt == "slow":
                    head = frame({"reasoning_content": "PRIVATE-REASONING"}) + delta(
                        "LIVE-CHILD"
                    )
                    writer.write(response(head, missing=500))
                    await writer.drain()
                    await asyncio.wait_for(reader.read(1), 30)
                    self.closed.set()
                    return
                elif prompt == "unstable":
                    self.failed += 1
                    payload = (
                        response(b"{}", 400)
                        if self.failed == 1
                        else answer("RECOVERED-CHILD")
                    )
                else:
                    payload = answer("SUCCESS-" + prompt)
            writer.write(payload)
            await writer.drain()
        except (ConnectionError, asyncio.IncompleteReadError):
            pass
        finally:
            writer.close()


async def main():
    binary = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else BINARY
    with tempfile.TemporaryDirectory() as tmp:
        fx = Subtasks(Path(tmp).resolve(), binary)
        fx.failed = 0
        fx.closed = asyncio.Event()
        fx.received = []
        fx.parent_result = None
        roles = fx.work / ".baiji" / "agents"
        roles.mkdir(parents=True)
        (roles / "inspect.md").write_text(
            "---\nname: inspect\nmodel: role-base\ntools: [read, grep, write]\nmax_turns: 3\n---\nSynthetic role instructions"
        )
        async with await asyncio.start_server(fx.handle, "127.0.0.1", 0) as server:
            fx.configure(server.sockets[0].getsockname()[1])
            cfg = fx.data / "config.json"
            config = json.loads(cfg.read_text())
            config["policy"]["auto_verify"] = False
            config["retry"]["max_retries"] = 0
            config["compaction"]["enabled"] = False
            cfg.write_text(json.dumps(config))
            original = cfg.read_bytes()

            async def scenario(key, shown, raw):
                async def expect(needle):
                    for _ in range(35):
                        try:
                            shown(needle)
                            return
                        except AssertionError:
                            await key("", 0.1)
                    shown(needle)

                await key("/subagents model inspect custom-model\r")
                await expect("custom-model")
                await key("\x1b")
                await key("delegate\r", 0.6)
                await key("\x1b[18~")
                await expect("Subagents")
                await expect("failed")
                await key("\x1b[H")
                await expect("LIVE-CHILD")
                await expect("custom-model")
                assert b"PRIVATE-REASONING" not in raw
                assert fx.parent_result is None
                assert {req["messages"][-1]["content"] for req in fx.received} == {
                    "delegate",
                    "slow",
                    "fast",
                    "unstable",
                }
                slow = next(
                    req
                    for req in fx.received
                    if req["messages"][-1]["content"] == "slow"
                )
                assert slow["model"] == "custom-model"
                assert {item["function"]["name"] for item in slow["tools"]} == {
                    "read",
                    "grep",
                }
                await key("x")
                await expect("Cancel only this subtask?")
                await key("\x1b[200~y\x1b[201~")
                await expect("Cancel only this subtask?")
                await key("y", 0.6)
                await expect("cancelled")
                await asyncio.wait_for(fx.closed.wait(), 5)
                assert fx.parent_result is not None
                results = [
                    m for m in fx.parent_result["messages"] if m["role"] == "tool"
                ]
                assert [r["tool_call_id"] for r in results] == [
                    "child-0",
                    "child-1",
                    "child-2",
                ]
                assert (
                    "cancelled" in results[0]["content"]
                    and "SUCCESS-fast" in results[1]["content"]
                )
                assert "LIVE-CHILD" not in str(results)
                await key("3")
                await expect("SUCCESS-fast")
                await key("\x1b")
                await expect("PARENT-DONE")
                await key("/subagents retry 3\r")
                await expect("Retry with the current model")
                await key("y", 0.6)
                await expect("RECOVERED-CHILD")
                await expect("Retry of #3")
                await expect("31/9")
                await key("3")
                await expect("completed 2")
                await expect("failed 0")
                await expect("SUCCESS-fast")
                await expect("RECOVERED-CHILD")
                await key("\x1b")
                assert fx.failed == 2
                await key("/new\r", 0.5)
                await key("/subagents jobs\r")
                await expect("No subagent tasks")
                await key("2")
                await expect("role-base")
                await key("\x1b")

            await terminal(fx, scenario)
            saved = "".join(
                p.read_text(errors="replace") for p in fx.data.rglob("*") if p.is_file()
            )
            for secret in [
                "LIVE-CHILD",
                "PRIVATE-REASONING",
                "RECOVERED-CHILD",
                "/subagents model",
                "/subagents retry",
            ]:
                assert secret not in saved, secret
            assert cfg.read_bytes() == original
            print(
                "Live PTY, role model, parallel results, cancellation, retry, session reset and isolation passed"
            )
            config["ui"] = {"language": "zh"}
            cfg.write_text(json.dumps(config))
            fx.received.clear()
            fx.closed.clear()
            fx.parent_result = None

            async def queued(key, shown, raw):
                async def wait_for(label):
                    for _ in range(40):
                        try:
                            shown(label)
                            return
                        except AssertionError:
                            await key("", 0.1)
                    shown(label)

                await key("/subagents limit 1\r")
                await wait_for("会话并发上限 1")
                await key("\x1b")
                await key("serial\r", 0.5)
                await key("/subagents jobs\r")
                await wait_for("排队中")
                await wait_for("运行中")
                await key("x")
                await wait_for("仅取消此子任务")
                await key("y")
                await wait_for("已取消")
                await key("\x1b[H")
                await wait_for("LIVE-CHILD")
                await key("x")
                await wait_for("仅取消此子任务")
                await key("y", 0.4)
                await key("\x1b")
                await wait_for("PARENT-DONE")
                await asyncio.wait_for(fx.closed.wait(), 5)
                assert not any(
                    r["messages"][-1]["content"] == "fast" for r in fx.received
                )
                results = [
                    m for m in fx.parent_result["messages"] if m["role"] == "tool"
                ]
                assert len(results) == 2 and all(
                    "cancelled" in m["content"] for m in results
                )

            await terminal(fx, queued)
            print(
                "Chinese PTY, live commands, concurrency limit and cancellation before admission passed"
            )
            cfg.write_bytes(original)
            async with fx.process("-e", "cli", "--stream-json") as proc:
                out, err = await asyncio.wait_for(proc.communicate(), 18)
            assert proc.returncode == 0, err[:200]
            rows = [json.loads(line) for line in out.splitlines()]
            if validator:
                for row in rows:
                    validator.validate(row)
            final = rows[-1]
            report = final["subagents"]
            assert report["completed"] == 2 and report["failed"] == 0
            assert report["input_tokens"] == 62 and report["output_tokens"] == 18
            assert [j["model"] for j in report["attempts"]] == [
                "fixture-1",
                "role-base",
            ]
            assert final["usage"]["total_tokens"] == 80
            assert final["accounting"]["totals"]["total_tokens"] == 160
            assert final["accounting"]["totals"]["requests"] == 4
            assert not any(
                x in str(report)
                for x in ["SUCCESS-", "fixture-only", "Synthetic role instructions"]
            )
            print(
                "Headless subagent metadata, separate usage and structured output passed"
            )


if __name__ == "__main__":
    asyncio.run(main())

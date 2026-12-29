#!/usr/bin/env python3
"""Release routing acceptance. Both providers and every credential are synthetic."""

import asyncio
import json
from pathlib import Path
import re
import tempfile
import subprocess

from stability import Fixture, delta, frame, response
from terminal_fixture import terminal
from verify_automation import tool, validator
from verify_images import swatch


class Server:
    def __init__(self, secret):
        self.secret = secret
        self.calls = []
        self.wrong_key = False
        self.recovered = False
        self.initial = 0

    async def handle(self, reader, writer):
        try:
            headers = await reader.readuntil(b"\r\n\r\n")
            if (
                b"authorization: bearer " + self.secret
                not in headers.lower().splitlines()
            ):
                self.wrong_key = True
                return
            if headers.startswith(b"GET /v1/models "):
                self.initial += 1
                reply = response(
                    b'{"data":[{"id":"fixture-1","context_length":65536}]}',
                    mime="application/json",
                )
            else:
                size = int(re.search(rb"(?im)^content-length:\s*(\d+)", headers)[1])
                body = json.loads(await reader.readexactly(size))
                self.calls.append(body)
                name = body["model"]
                if name == "offline" and not self.recovered:
                    reply = response(self.secret, 429)
                elif name == "broken":
                    reply = response(self.secret, 503)
                elif name == "tool-switch":
                    if body["messages"][-1]["role"] == "user":

                        item = dict(
                            index=0,
                            id="tool1",
                            type="function",
                            function=dict(
                                name="read", arguments=json.dumps({"path": "probe.txt"})
                            ),
                        )
                        reply = response(
                            frame({"reasoning_content": "private-reasoning"})
                            + frame({"tool_calls": [item]})
                            + frame({}, "tool_calls")
                            + b"data: [DONE]\n\n"
                        )
                    else:
                        reply = response(self.secret, 429)
                elif name == "invalid":
                    reply = response(self.secret, 401)
                elif name == "partial":
                    reply = response(delta("partial-output"), missing=200)
                elif name == "hang":
                    await asyncio.wait_for(reader.read(1), 8)
                    return
                elif name == "delegate" and body["messages"][-1]["role"] == "user":
                    reply = tool("job", "task", prompt="test-child")
                elif name == "echo":
                    reply = response(
                        delta("ok second-") + delta("private end") + b"data: [DONE]\n\n"
                    )
                elif name == "critic":
                    reply = response(delta('{"findings":[]}') + b"data: [DONE]\n\n")
                elif not body.get("stream"):
                    reply = response(
                        b'{"choices":[{"message":{"role":"assistant","content":"summary"}}]}',
                        mime="application/json",
                    )
                else:
                    reply = response(delta("via-" + name) + b"data: [DONE]\n\n")
            writer.write(reply)
            await writer.drain()
        finally:
            writer.close()


def target(model):
    return {"model": model}


async def main():
    with tempfile.TemporaryDirectory() as root:
        fx = Fixture(Path(root))
        first = Server(b"fixture-only")
        second = Server(b"second-private")
        async with await asyncio.start_server(
            first.handle, "127.0.0.1", 0
        ) as a, await asyncio.start_server(second.handle, "127.0.0.1", 0) as b:
            fx.configure(a.sockets[0].getsockname()[1])
            cfg = fx.data / "config.json"
            data = json.loads(cfg.read_text())
            data["policy"]["auto_verify"] = False
            data["policy"]["require_confirmation_tools"] = []
            data["model_profiles"] = {
                "active": "main",
                "saved": {
                    "alt": {
                        "vendor": "openai",
                        "base_url": f"http://127.0.0.1:{b.sockets[0].getsockname()[1]}/v1",
                        "api_key": "second-private",
                        "model": "rescue",
                    }
                },
            }
            rules = {
                "coding": {
                    "primary": target("offline"),
                    "fallbacks": [target("broken"), {"profile": "alt"}],
                },
                "chat": {"primary": target("quick"), "max_output_tokens": 57},
                "architecture": {"primary": target("planner")},
                "subagent": {"primary": target("worker")},
                "summary": {"primary": target("summarizer")},
                "vision": {"primary": target("eyes")},
                "review": {"primary": target("critic")},
            }
            routing = {
                "routes": rules,
                "cooldown_secs": 3,
                "max_output_tokens": 180,
                "max_requests_per_task": 4,
            }
            data["routing"] = routing

            def write():
                cfg.write_text(json.dumps(data))

            async def run(*args, code=0, prompt="synthetic"):
                original = cfg.read_bytes()
                async with fx.process("-e", prompt, "--stream-json", *args) as proc:
                    raw, err = await asyncio.wait_for(proc.communicate(), 25)
                assert proc.returncode == code, (proc.returncode, code, err[-160:])
                assert all(
                    key not in raw + err for key in (first.secret, second.secret)
                )
                assert cfg.read_bytes() == original
                rows = [json.loads(line) for line in raw.splitlines()]
                if validator:
                    for row in rows:
                        validator.validate(row)
                assert sum(row["type"] == "result" for row in rows) == 1
                return rows[-1]

            write()
            denied = await run(code=1)
            assert (
                denied["error"]["code"] == "config"
                and not first.calls
                and not second.calls
            )
            project = fx.work / ".baiji"
            project.mkdir()
            (project / "config.json").write_text(
                json.dumps(
                    {
                        "routing": {
                            "allow_cross_provider": True,
                            "routes": {"coding": {"primary": target("hijack")}},
                        }
                    }
                )
            )
            await run(code=1)
            assert not first.calls and not second.calls
            routing["allow_cross_provider"] = True
            write()
            res = await run()
            assert [req["model"] for req in first.calls] == ["offline", "broken"]
            assert res["model"] == "rescue" and res["answer"] == "via-rescue"
            assert res["routing"]["fallbacks"] == 2 and res["routing"]["requests"] == 3
            assert second.calls[-1]["max_tokens"] == 180
            assert (await run("--plan"))["model"] == "planner"
            assert (await run("--route", "chat"))["model"] == "quick"
            assert first.calls[-1]["max_tokens"] == 57
            assert (await run("--model", "manual"))["model"] == "manual"
            (fx.work / "test.png").write_bytes(swatch(0))
            assert (await run("--image", "test.png"))["model"] == "eyes"
            assert "data:image/" in str(first.calls[-1]["messages"][-1])
            print(
                "Global-only consent, isolated credentials, route overrides, image routing and output caps passed"
            )
            rules["chat"] = {"primary": {"profile": "alt", "model": "echo"}}
            write()
            assert (await run("--route", "chat"))["answer"] == "ok [REDACTED] end"
            rules["chat"] = {"primary": target("quick"), "max_output_tokens": 57}
            for model in ["invalid", "partial", "hang"]:
                routing["first_response_timeout_secs"] = 1
                rules["coding"]["primary"] = target(model)
                write()
                start = len(first.calls)
                backups = len(second.calls)
                result = await run(code=0 if model == "hang" else 1)
                if model == "hang":
                    assert (
                        result["routing"]["requests"] == 3
                        and result["model"] == "rescue"
                    )
                else:
                    assert (
                        len(first.calls) == start + 1 and len(second.calls) == backups
                    )
                    assert result["retries"] == 0
            print(
                "Authentication refusal, no replay after content, bounded first response timeout passed"
            )
            (fx.work / "probe.txt").write_text("read only")
            rules["coding"] = {
                "primary": target("tool-switch"),
                "fallbacks": [{"profile": "alt"}],
            }
            write()
            switched = await run()
            assert switched["model"] == "rescue" and switched["tool_count"] == 1
            assert "private-reasoning" in str(first.calls[-1]["messages"])
            assert "private-reasoning" not in str(second.calls[-1]["messages"])
            assert second.calls[-1]["messages"][-1]["role"] == "tool"
            rules["coding"] = {"primary": target("delegate")}
            write()
            report = await run()
            assert [req["model"] for req in first.calls[-3:]] == [
                "delegate",
                "worker",
                "delegate",
            ]
            assert report["routing"]["requests"] == 3
            assert report["routing"]["by_purpose"] == {"coding": 2, "subagent": 1}
            children = report["subagents"]
            assert (
                children["completed"] == 1
                and children["attempts"][0]["model"] == "worker"
            )
            assert "test-child" not in str(children)
            rules["subagent"] = {
                "primary": target("broken"),
                "fallbacks": [target("worker-backup")],
            }
            write()
            backup = await run()
            assert backup["subagents"]["attempts"][0]["model"] == "worker-backup"
            assert backup["model"] == "delegate" and backup["routing"]["requests"] == 4
            assert backup["accounting"]["totals"]["requests"] == 3
            async with fx.process(
                "usage", "model", "--session", backup["session_id"], "--json"
            ) as proc:
                out, err = await asyncio.wait_for(proc.communicate(), 10)
            assert proc.returncode == 0, err[:80]
            grouped = json.loads(out)
            assert {r["key"]: r["requests"] for r in grouped["rows"]} == {
                "openai / delegate": 2,
                "openai / worker-backup": 1,
            }
            rules["subagent"] = {"primary": target("worker")}
            routing["max_requests_per_task"] = 1
            rules["coding"] = {
                "primary": target("broken"),
                "fallbacks": [{"profile": "alt"}],
            }
            write()
            backups = len(second.calls)
            report = await run(code=1)
            assert (
                report["error"]["code"] == "request_budget"
                and len(second.calls) == backups
            )
            print(
                "Subagent routing, shared physical request budget and fallback hard stop passed"
            )
            routing.update(
                max_requests_per_task=5, first_response_timeout_secs=0, cooldown_secs=3
            )
            rules["coding"] = {
                "primary": target("offline"),
                "fallbacks": [{"profile": "alt"}],
            }
            write()

            data["llm_compaction"] = True
            data["compaction"].update(keep_recent_turns=1, max_estimated_tokens=16000)
            write()
            subprocess.run(["git", "init", "-q"], cwd=fx.work, check=True)
            (fx.work / "change.py").write_text("print('synthetic')\n")
            subprocess.run(["git", "add", "change.py"], cwd=fx.work, check=True)

            async def scenario(key, shown, raw):
                async def expect(value):
                    for _ in range(30):
                        try:
                            shown(value)
                            return
                        except AssertionError:
                            await key("", 0.1)
                    shown(value)

                await key("/route\r")
                await expect("Cross-provider enabled")
                await key("first\r", 0.6)
                await expect("via-rescue")
                count = len(first.calls)
                first.recovered = True
                await key("/route\r")
                await expect("cooldown")
                await key("second\r", 0.6)
                assert len(first.calls) == count
                assert second.calls[-1]["messages"][-1]["content"] == "second"
                await key("", 3.1)
                await key("third\r", 0.6)
                await expect("via-offline")
                await key("/route chat\r")
                await key("fourth\r", 0.6)
                await expect("via-quick")
                assert first.calls[-1]["model"] == "quick"
                await key("/compact\r", 0.8)
                assert first.calls[-1]["model"] == "summarizer" and not first.calls[
                    -1
                ].get("stream")
                await key("/btw hello\r", 0.75)
                assert first.calls[-1]["model"] == "quick"
                await key("\x1b")
                await key("/review staged\r", 0.8)
                await expect("Code review")
                await key("y", 0.9)
                assert first.calls[-1]["model"] == "critic"
                await key("\x1b")
                assert all(key not in raw for key in [first.secret, second.secret])

            await terminal(fx, scenario)
            async with fx.process("usage", "source", "--json") as proc:
                out, err = await asyncio.wait_for(proc.communicate(), 10)
            assert proc.returncode == 0, err[:80]
            sources = {r["key"]: r["requests"] for r in json.loads(out)["rows"]}
            assert all(
                sources.get(name, 0) > 0
                for name in ["main", "side", "review", "summary", "subagent"]
            ), sources
            assert not first.wrong_key and not second.wrong_key
            print(
                "Terminal selection, cooldown recovery, summary, side question and staged review passed"
            )


if __name__ == "__main__":
    asyncio.run(main())

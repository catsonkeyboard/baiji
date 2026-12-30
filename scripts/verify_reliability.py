#!/usr/bin/env python3
"""Provider wait limits, partial tool safety and explicit recovery. Loopback only."""
import asyncio
import json
import os
from pathlib import Path
import tempfile

from stability import Fixture, delta, frame, response
from terminal_fixture import terminal
from verify_automation import check, tool
from repeat_coding import phase_timings

DONE = b"data: [DONE]\n\n"


class Reliability(Fixture):
    def limits(self, idle=1, total=0):
        path = self.data / "config.json"
        cfg = json.loads(path.read_text())
        cfg["policy"].update(model_idle_timeout_secs=idle, model_response_timeout_secs=total,
                             require_confirmation_tools=["write", "edit", "bash"])
        path.write_text(json.dumps(cfg))

    async def stream(self, writer, parts, interval):
        writer.write(response(b"", missing=sum(map(len,parts))))
        await writer.drain()
        for part in parts:
            writer.write(part)
            await writer.drain()
            await asyncio.sleep(interval)

    async def reply(self, key, reader, writer):
        if key == "first":
            await asyncio.sleep(1.8)
            writer.write(response(delta("late") + DONE))
        elif key == "observe":
            await self.stream(writer, [frame({"reasoning_content": "thinking"})] * 10 + [delta("completed"), DONE], .18)
        elif key == "heartbeat":
            await self.stream(writer, [b": keepalive\n\n"] * 8 + [DONE], .2)
        elif key == "repeat":
            writer.write(tool("same1", "read", path="source.txt"))
        elif key == "slow-tool":
            # Longer than the idle limit in total, with real argument progress.
            fields = ['{"path":"', "source", ".", "txt", '"', "}"]
            parts = []
            for i, value in enumerate(fields):
                fragment = dict(index=0, function=dict(arguments=value))
                if i == 0:
                    fragment.update(id="complete", type="function")
                    fragment["function"]["name"] = "read"
                parts.append(frame(dict(tool_calls=[fragment])))
            await self.stream(writer, parts+[frame({}, "tool_calls"), DONE], .2)
        elif key == "partial":
            call = dict(index=0, id="partial-call", type="function", function=dict(
                name="write", arguments=json.dumps(dict(path="bad.txt", content="PRIVATE-DATA"))))
            await self.stream(writer, [frame({"tool_calls": [call]}), frame({}, "tool_calls"), DONE], 1.6)
        elif key in ("reasoning", "healthy"):
            await self.stream(writer, [frame({"reasoning_content": "PRIVATE-REASONING"})] * 7 +
                              [delta("ok"), DONE], .2)
        elif key == "checkpoint":
            writer.write(tool("written", "write", path="saved.txt", content="saved"))
        elif key.startswith("Continue the saved task after a model timeout"):
            assert (self.work / "saved.txt").read_text() == "saved"
            writer.write(response(delta("resumed") + DONE))
        else:
            raise AssertionError("unexpected request")

    async def tool_reply(self, last, writer):
        uid = last["tool_call_id"]
        if uid == "complete":
            assert "saved content" in last["content"]
            writer.write(response(delta("received") + DONE))
            return
        if uid == "same1":
            writer.write(tool("same2","read",path="source.txt"))
            return
        if uid == "same2":
            assert "[Read review]" in last["content"]
            writer.write(response(delta("stop reading") + DONE))
            return
        assert uid == "written"
        # The provider stops after a complete write in a previous turn.
        # The next answer must never become a durable assistant message.
        writer.write(response(delta("unfinished"), missing=1000))
        await writer.drain()
        await asyncio.sleep(1.6)
        writer.write(DONE)

    async def exercise(self):
        self.limits()
        (self.work / "source.txt").write_text("saved content")
        _, result = await check(self, "repeat")
        assert result["answer"] == "stop reading" and result["usage"]["coding"]["repeated_reads"] == 1
        transcript = (self.data / "sessions" / (result["session_id"] + ".jsonl")).read_text()
        assert "[Read review]" not in transcript
        _, result = await check(self,"slow-tool")
        assert result["answer"] == "received" and result["tool_count"] == 1
        assert result["usage"]["model_timing"]["tool_input_ms"] >= 1000
        print("Read loop warning stayed transient, slow argument fragments were received exactly once")
        for case in ("first", "heartbeat", "partial"):
            _, out = await check(self, case, "--yes", code=1, stream=True)
            stats = out["usage"]["model_timing"]
            assert out["error"]["code"] == "timeout" and out["task"]["blocker"] == "model_timeout", out
            assert stats["attempts"] == stats["timeouts"] == 1 and stats["last_timeout"] == "idle", stats
            assert stats["timeout_phase"] == ("tool_input" if case == "partial" else "first"), stats
            assert stats["max_gap_ms"] >= 900 and len(self.requests[case]) == 1
            assert not (self.work / "bad.txt").exists() and out["tool_count"] == 0
        print("Pre-response stall, keepalive-only stream and partial tool stopped without retry or write")

        self.limits(idle=1, total=1)
        _, out = await check(self, "reasoning", code=1)
        stats = out["usage"]["model_timing"]
        assert stats["last_timeout"] == "response" and stats["timeout_phase"] == "reasoning", stats
        assert stats["reasoning_ms"] >= 650 and stats["timeouts"] == 1, stats
        self.limits()
        _, out = await check(self, "healthy")
        stats = out["usage"]["model_timing"]
        assert out["answer"] == "ok" and stats["wait_ms"] >= 1200 and stats["timeouts"] == 0
        assert stats["reasoning_ms"] > 900 and stats["max_gap_ms"] < 1000
        print("Bounded continuous reasoning and preserved long healthy response passed")

        _, out = await check(self, "checkpoint", "--yes", code=1)
        assert out["task"]["can_continue"] and out["error"]["code"] == "timeout", out
        assert out["usage"]["model_timing"]["timeout_phase"] == "text"
        (self.work / "slow.json").write_text(json.dumps(out))
        async with self.process("eval","stall=slow.json","--json") as proc:
            raw, _ = await proc.communicate()
        assert proc.returncode == 0
        timing = json.loads(raw)["models"][0]["model_timing"]
        assert timing["timeout_inputs"] == [1] and timing["max_gap_ms"] >= 900
        sid = out["session_id"]
        saved = (self.data / "sessions" / (sid + ".jsonl")).read_text()
        assert "unfinished" not in saved and "saved.txt" in saved
        _, resumed = await check(self, "/continue", "--session", sid)
        assert resumed["answer"] == "resumed" and resumed["tool_count"] == 0
        assert resumed["usage"]["model_timing"]["timeouts"] == 0
        assert (self.work / "saved.txt").read_text() == "saved"
        print("Committed write retained, partial text discarded, explicit resume without replay passed")

        async def keys(key, shown, _raw):
            await key("observe\r", .45)
            await key("/progress\r", .25)
            shown("Receiving reasoning")
            await key("", 1.65)
            await key("/progress\r", .25)
            shown("Model wait")
            shown("longest gap")

        await terminal(self,keys)
        print("PTY showed current reasoning phase and completed request timing")


async def main():
    with tempfile.TemporaryDirectory(prefix="baiji-waits-") as tmp:
        fx = Reliability(Path(tmp).resolve())
        async with await asyncio.start_server(fx.handle, "127.0.0.1", 0) as server:
            fx.configure(server.sockets[0].getsockname()[1])
            await fx.exercise()
    safe = phase_timings(b'Decision phase draft\nFixture timing '
                         b'{"secret":"PRIVATE","tokens":1,"timing":{"first_ms":25,"last_timeout":"PRIVATE"}}')
    assert safe == {"draft": {"tokens": 1, "first_ms": 25}}


if __name__ == "__main__":
    if not __debug__ or os.name != "posix":
        raise SystemExit("requires unoptimized Python on Unix")
    asyncio.run(main())

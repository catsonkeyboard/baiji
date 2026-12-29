"""Opt-in CLI contract tests. Temporary HOME, repository and loopback provider only."""
import asyncio
import json
import os
import signal
import tempfile
from pathlib import Path

from stability import BINARY, Fixture, RecoveryFixture, VerificationFixture, delta, frame, response

validator = None
if os.getenv("BAIJI_VALIDATE_SCHEMA") == "1":
    from jsonschema import Draft202012Validator
    schema = json.loads((Path(__file__).resolve().parents[1] / "docs/cli-output.schema.json").read_text())
    Draft202012Validator.check_schema(schema)
    validator = Draft202012Validator(schema)


def validate(raw, code, stream):
    rows = [json.loads(line) for line in raw.splitlines()]
    assert rows and (stream or len(rows) == 1), raw[:300]
    final = rows[-1]
    assert final["type"] == "result" and final["exit_code"] == code, final
    assert sum(r["type"] == "result" for r in rows) == 1
    assert bool(final["error"]) == bool(code), final
    for seq, row in enumerate(rows, start=1):
        if validator:
            validator.validate(row)
        assert row["schema_version"] == 1 and row["seq"] == seq
        assert row["task_id"] == final["task_id"] and row["session_id"] == final["session_id"]
    assert final["task_id"] and final["session_id"]
    assert all(value not in raw for value in [b"fixture-only", b"PRIVATE-DATA", b"PRIVATE-REASONING",
                                               b"SECRET-COMMAND", b"SECRET-DIAGNOSTIC"])
    usage = final["usage"]
    assert usage["input_tokens"] + usage["output_tokens"] == usage["total_tokens"]
    return rows, final


async def check(fx, prompt, *args, code=0, stream=False):
    fmt = "--stream-json" if stream else "--json"
    async with fx.process("-e", prompt, fmt, *args) as proc:
        raw, err = await asyncio.wait_for(proc.communicate(), 20)
    assert proc.returncode == code, (prompt, proc.returncode, err[-400:], raw[-400:])
    assert b"PRIVATE-DATA" not in err and b"fixture-only" not in err
    return validate(raw, code, stream)


def tool(uid, name, /, **args):
    item = dict(index=0, id=uid, type="function",
                function=dict(name=name, arguments=json.dumps(args)))
    return response(frame({"tool_calls": [item]}) + frame({}, "tool_calls") + b"data: [DONE]\n\n")


class Automation(Fixture):
    async def reply(self, key, reader, writer):
        if key.startswith("[system notice]"):
            writer.write(response(delta("wrapped up") + b"data: [DONE]\n\n"))
        elif key in ["create", "deny", "late"]:
            writer.write(tool("save", "write", path=key + ".txt", content="PRIVATE-DATA\n"))
        elif key == "relay":
            writer.write(tool("todo1", "todo", action="add", content="pending"))
        elif self.continuing:
            writer.write(tool("todo2", "todo", action="clear"))
        elif key == "usage":
            usage = {"prompt_tokens": 21, "completion_tokens": 4, "total_tokens": 25}
            writer.write(response(frame({"reasoning_content": "PRIVATE-REASONING"}) +
                                  delta("回答\n") + delta("fixture-") + delta("only") +
                                  b'data: ' + json.dumps({"choices": [], "usage": usage}).encode() +
                                  b'\n\ndata: [DONE]\n\n'))
        elif key == "private-error":
            writer.write(response(b'{"message":"fixture-only PRIVATE-DATA"}', 401))
        elif key == "exceed":
            usage = {"prompt_tokens": 700000, "completion_tokens": 13, "total_tokens": 700013}
            writer.write(response(delta("not final") + b'data: ' +
                                  json.dumps({"choices": [], "usage": usage}).encode() +
                                  b'\n\ndata: [DONE]\n\n'))
        else:
            await super().reply(key, reader, writer)

    def tool_step(self, msg):
        uid = msg["tool_call_id"]
        self.continuing = uid == "todo1"
        return response(delta("answer-" + uid) + b"data: [DONE]\n\n")

    async def run_cases(self):
        self.continuing = False
        cfg = self.data / "config.json"
        config = json.loads(cfg.read_text())
        config["policy"].update(require_confirmation_tools=["write"], max_task_tokens=100000)
        cfg.write_text(json.dumps(config))
        project = self.work / ".baiji"
        project.mkdir()
        settings = project / "config.json"
        settings.write_text('{"model":"project-default"}')
        original = cfg.read_bytes(), settings.read_bytes()
        _, one = await check(self, "single", "--model", "override", "--output", "first.json")
        assert one["model"] == self.last_model == "override"
        assert one["answer"] == "OK-single" and one["usage"]["estimated"]
        f = self.work / "first.json"
        assert json.loads(f.read_bytes()) == one and f.stat().st_mode & 0o077 == 0
        _, two = await check(self, "resume", "--session", one["session_id"])
        assert two["task_id"] != one["task_id"] and two["session_id"] == one["session_id"]
        assert two["model"] == self.last_model == "project-default"
        assert original == (cfg.read_bytes(), settings.read_bytes())
        print("model override, session resume, private file and settings isolation passed")

        events, result = await check(self, "truncated", "--output", "last.json", stream=True)
        assert result["retries"] == result["stream_resets"] == 1, result
        assert result["answer"] == "OK-truncated"
        assert json.loads((self.work / "last.json").read_bytes()) == result
        types = [e["type"] for e in events]
        assert types.index("text_delta") < types.index("text_reset") < types.index("retry")
        assert any(e.get("text") == "DISCARD" for e in events)
        assert "DISCARD" not in (self.work / "last.json").read_text()
        self.requests["truncated"].clear()
        async with self.process("--output", "text.txt", "-e", "truncated") as proc:
            out, _ = await asyncio.wait_for(proc.communicate(), 20)
        assert proc.returncode == 0 and not out and (self.work / "text.txt").read_bytes() == b"OK-truncated"
        _, retried = await check(self, "retry")
        assert retried["retries"] == 2 and retried["answer"] == "OK-retry"
        _, exhausted = await check(self, "exhaust", code=1, stream=True)
        assert exhausted["retries"] == 2 and exhausted["answer"] is None
        assert exhausted["error"]["code"] == "server" and exhausted["error"]["http_status"] == 503
        _, auth = await check(self, "private-error", code=1)
        assert auth["error"]["code"] == "authentication" and auth["error"]["http_status"] == 401
        print("retry, provisional reset, single final result and provider error isolation passed")

        events, report = await check(self, "usage", stream=True)
        assert report["usage"]["input_tokens"] == 21 and report["usage"]["output_tokens"] == 4
        assert not report["usage"]["estimated"] and report["answer"] == "回答\n[REDACTED]"
        assert "".join(e.get("text", "") for e in events) == report["answer"]
        _, failed = await check(self, "exceed", code=1)
        assert failed["error"]["code"] == "token_limit" and failed["answer"] is None
        events, saved = await check(self, "create", "--yes", stream=True)
        assert saved["changes"] == [dict(path="create.txt", kind="created", added=1,
                                          deleted=0, operations=1, conflict=False)], saved
        assert saved["tools"][0]["status"] == "success" and saved["tool_count"] == 1
        assert {e["type"] for e in events} >= {"tool_started", "tool_finished"}
        _, denied = await check(self, "deny", code=2)
        assert denied["status"] == "blocked" and denied["denied_tools"] == 1
        assert not denied["changes"] and not (self.work / "deny.txt").exists()
        _, late = await check(self, "late", "--yes", "--output", "late.txt", code=1)
        assert late["error"]["code"] == "output"
        assert (self.work / "late.txt").read_text() == "PRIVATE-DATA\n"
        print("usage, split-key redaction, tool metadata, changes, denial and late destination passed")

        events, chain = await check(self, "relay", "--continue-until-done", stream=True)
        assert chain["runs"] == 2 and chain["turns"] == 4 and chain["answer"] == "answer-todo2", chain
        assert [e["phase"] for e in events if e["type"] == "run_started"] == ["prompt", "continue"]
        _, empty = await check(self, "no-checks", "--verify", code=3)
        assert empty["verification"]["status"] == "unverified"
        (project / "verify.json").write_text(json.dumps({
            "commands": ["printf SECRET-COMMAND; printf SECRET-DIAGNOSTIC; exit 8"]}))
        _, bad = await check(self, "fail-check", "--verify", "--yes", code=1)
        assert bad["verification"]["failure_kind"] == "command"
        assert bad["verification"]["checks"][0]["command"] is None
        _, blocked = await check(self, "refuse-check", "--verify", code=2)
        assert blocked["error"]["code"] == "verification_blocked"
        print("auto-continuation, verification failure, blocked and unverified passed")

        # Read a real flushed event before cancellation, without waiting for EOF.
        async with self.process("-e", "idle", "--stream-json") as proc:
            lines = []
            while True:
                line = await asyncio.wait_for(proc.stdout.readline(), 12)
                assert line
                lines.append(line)
                if json.loads(line)["type"] == "text_delta":
                    break
            active_id = json.loads(lines[0])["session_id"]
            async with self.process("-e", "compete", "--json", "--session", active_id) as other:
                raw, _ = await asyncio.wait_for(other.communicate(), 10)
                error = json.loads(raw)
                assert other.returncode == 1 and error["error"]["code"] == "session_busy", error
                assert "compete" not in self.requests
            proc.send_signal(signal.SIGINT)
            rest, _ = await asyncio.wait_for(proc.communicate(), 8)
            assert proc.returncode == 130
            _, stopped = validate(b"".join(lines) + rest, 130, True)
            assert stopped["answer"] is None and stopped["status"] == "cancelled"
        print("incremental stdout, concurrent session lock and graceful SIGINT passed")

        config["policy"]["auto_continue_max_turns"] = 3
        cfg.write_text(json.dumps(config))
        _, capped = await check(self, "relay", "--continue-until-done", code=1)
        assert capped["error"]["code"] == "turn_limit" and capped["turns"] == 3, capped
        assert capped["task"]["blocker"] == "turn_limit"
        print("turn cap is not a successful automation result")


async def main():
    if not __debug__ or os.name != "posix" or not BINARY.is_file():
        raise SystemExit("requires a release build and unoptimized Python on Unix")
    with tempfile.TemporaryDirectory(prefix="baiji-automation-") as tmp:
        for kind in [Automation, RecoveryFixture, VerificationFixture]:
            fx = kind(Path(tmp) / kind.__name__)
            async with await asyncio.start_server(fx.handle, "127.0.0.1", 0) as server:
                fx.configure(server.sockets[0].getsockname()[1])
                if kind is Automation:
                    await fx.run_cases()
                elif kind is RecoveryFixture:
                    _, first = await check(fx, "start-task")
                    assert first["task"]["status"] == "pending" and first["task"]["total"] == 1
                    _, second = await check(fx, "/continue", "--continue", stream=True)
                    assert second["task"]["status"] == "completed" and second["task"]["done"] == 1
                    assert second["session_id"] == first["session_id"] and second["task_id"] != first["task_id"]
                    before = sum(map(len, fx.requests.values()))
                    _, blocked = await check(fx, "/continue", "--session", first["session_id"], code=1)
                    assert blocked["error"]["code"] == "resume"
                    assert sum(map(len, fx.requests.values())) == before
                    print("explicit continuation and completed-task refusal passed")
                else:
                    fx.prepare_checks()
                    events, final = await check(fx, "start", "--verify", "--yes", stream=True)
                    assert final["repairs"] == 1 and final["runs"] == 2
                    assert final["verification"]["status"] == "passed"
                    assert [v["status"] for v in final["verification_history"]] == ["failed", "passed"]
                    assert final["changes"][0]["operations"] == 2
                    assert final["answer"] == "ANSWER-DONE"
                    assert any(e.get("phase") == "repair" for e in events)
                    print("automatic repair, recheck, cumulative file operations and single answer passed")


if __name__ == "__main__":
    asyncio.run(main())

#!/usr/bin/env python3
"""Accounting and warning acceptance with an isolated HOME, PTY and loopback models."""

import asyncio
import json
from pathlib import Path
import sys
import tempfile

from stability import BINARY, Fixture, delta, frame, response
from terminal_fixture import terminal
from verify_automation import validator

USAGE = b'data: {"choices":[],"usage":{"prompt_tokens":70,"completion_tokens":10,"prompt_tokens_details":{"cached_tokens":20}}}\n\n'
DONE = b"data: [DONE]\n\n"


def answer():
    # Duplicate cumulative counters in the stream still describe one call.
    return response(delta("SYNTHETIC-ANSWER") + USAGE + USAGE + DONE)


class Meter(Fixture):
    async def reply(self, key, reader, writer):
        if key == "retry-once" and len(self.requests[key]) == 1:
            writer.write(response(b"{}", 429))
        elif key == "compressed":
            call = dict(
                index=0,
                id="read-one",
                type="function",
                function=dict(name="read", arguments=json.dumps({"path": "large.txt"})),
            )
            writer.write(
                response(
                    frame({"tool_calls": [call]})
                    + frame({}, "tool_calls")
                    + USAGE
                    + DONE
                )
            )
        elif key == "estimate":
            writer.write(response(delta("ESTIMATED-ANSWER") + DONE))
        else:
            writer.write(answer())

    def tool_step(self, msg):
        return answer()


async def main():
    binary = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else BINARY
    with tempfile.TemporaryDirectory() as tmp:
        fx = Meter(Path(tmp).resolve(), binary)
        folder = fx.data / "usage"

        async def run(*args, code=0):
            async with fx.process(*args) as proc:
                out, err = await asyncio.wait_for(proc.communicate(), 20)
            assert proc.returncode == code, (args[:2], proc.returncode, err[:120])
            return out, err

        async def inspect(*args):
            raw, err = await run("usage", *args, "--json")
            assert not err
            return json.loads(raw)

        assert (await inspect())["totals"]["requests"] == 0 and not folder.exists()
        async with await asyncio.start_server(fx.handle, "127.0.0.1", 0) as server:
            fx.configure(server.sockets[0].getsockname()[1])
            path = fx.data / "config.json"
            cfg = json.loads(path.read_text())
            cfg["policy"].update(auto_verify=False, require_confirmation_tools=[])
            cfg["usage"] = dict(
                currency="CNY",
                prices=[
                    dict(
                        vendor="openai",
                        model="fixture-1",
                        input=2,
                        output=4,
                        cache_read=0.5,
                    )
                ],
                daily_tokens=100,
                monthly_tokens=2000,
                monthly_cost=0.002,
                warn_percent=75,
            )
            path.write_text(json.dumps(cfg))
            (fx.work / ".baiji").mkdir()
            (fx.work / ".baiji/config.json").write_text(
                json.dumps(
                    {"usage": {"enabled": False, "prices": [], "daily_tokens": 1}}
                )
            )
            (fx.work / "large.txt").write_text("SYNTHETIC-FILE-CONTENT\n" * 2800)
            original = path.read_bytes()

            async def scenario(key, shown, raw):
                async def wait(text):
                    for _ in range(50):
                        try:
                            shown(text)
                            return
                        except AssertionError:
                            await key("", 0.08)
                    shown(text)

                await key("first-private-prompt\r", 0.5)
                await wait("Budget warning")
                await key("\x1b[20~", 0.4)
                await wait("0.00015 CNY")
                await wait("Cache reads 20")
                await key("4")
                await wait("openai / fixture-1")
                await key("8")
                await wait("75%")
                await key("\x1b")
                await key("second-private-prompt\r", 0.5)
                await wait("Budget reached")
                await key("/btw --no-context private-question\r", 0.5)
                await wait("SYNTHETIC-ANSWER")
                await key("\x1b")
                await key("/usage source today\r", 0.4)
                await wait("side")
                await wait("240 tok")
                await key("c")
                await wait("This session")
                await key("\x1b")
                assert b"fixture-only" not in raw

            await terminal(fx, scenario)
            assert path.read_bytes() == original
            summary = await inspect("summary")
            assert summary["totals"]["requests"] == 3, summary
            assert summary["totals"]["estimated_cost"] == 0.00045
            assert summary["budgets"][0]["level"] == "exceeded"
            rows = (await inspect("source"))["rows"]
            assert {r["key"]: r["total_tokens"] for r in rows} == {
                "main": 160,
                "side": 80,
            }
            print(
                "PTY budgets, F9, session filters, side calls, cache pricing, duplicate usage and global-only settings passed"
            )

            result, _ = await run("-e", "compressed", "--stream-json")
            events = [json.loads(s) for s in result.splitlines()]
            if validator:
                for row in events:
                    validator.validate(row)
            final = events[-1]
            sid = final["session_id"]
            costs = final["accounting"]
            assert (
                costs["totals"]["total_tokens"] == final["usage"]["total_tokens"] == 160
            )
            assert costs["totals"]["tool_calls"] == 1
            assert (
                costs["totals"]["bytes_saved"] > 0
                and costs["totals"]["tool_tokens_saved"] > 0
            ), costs
            assert (await inspect("session", "--session", sid))["totals"] == costs[
                "totals"
            ]
            result, _ = await run("-e", "retry-once", "--json", "--session", sid)
            assert json.loads(result)["accounting"]["totals"]["requests"] == 1
            assert len(fx.requests["retry-once"]) == 2
            assert (await inspect("session", "--session", sid))["totals"][
                "requests"
            ] == 3
            result, err = await run("-e", "estimate", "--model", "unpriced")
            assert b"Budget" in err and b"Budget" not in result
            unknown = (await inspect("model", "--model", "unpriced"))["totals"]
            assert unknown["unpriced_requests"] == unknown["estimated_requests"] == 1
            assert unknown["estimated_cost"] is None
            assert (await inspect("vendor", "--vendor", "openai"))["totals"][
                "requests"
            ] == 7
            other = fx.work.parent / "other" / fx.work.name
            other.mkdir(parents=True)
            await run("-C", str(other), "-e", "other-project", "--json")
            assert (await inspect("date", "--period", "week"))["totals"][
                "requests"
            ] == 7
            assert (await inspect("vendor", "--all-projects"))["totals"][
                "requests"
            ] == 8
            assert len((await inspect("project"))["rows"]) == 2
            cfg["usage"]["prices"][0]["input"] = 3
            path.write_text(json.dumps(cfg))
            assert (await inspect("session", "--session", sid))["totals"][
                "estimated_cost"
            ] == 0.00045
            ledger = "".join(p.read_text() for p in folder.glob("*.jsonl"))
            assert all(
                secret not in ledger
                for secret in [
                    "private-question",
                    "private-prompt",
                    "SYNTHETIC",
                    "large.txt",
                    "fixture-only",
                    "http://",
                    "127.0.0.1",
                    str(fx.work),
                ]
            )
            saved = "".join(p.read_text() for p in fx.sessions())
            assert "/usage source" not in saved and "Budget warning" not in saved
            cfg["usage"]["enabled"] = False
            cfg["ui"] = {"language": "zh"}
            path.write_text(json.dumps(cfg))

            async def disabled(key, shown, raw):
                await key("no-ledger\r", 0.6)
                await key("/usage\r", 0.5)
                shown("使用量与成本")
                shown("记录已关闭")
                await key("\x1b")

            await terminal(fx, disabled)
            assert ledger == "".join(p.read_text() for p in folder.glob("*.jsonl"))
            print(
                "CLI metadata, per-session resume, retry, tool savings, unpriced estimates, cross-project opt-in, price snapshots and recording off passed"
            )

            # A broken usage directory must never break the agent.
            cfg["usage"]["enabled"] = True
            path.write_text(json.dumps(cfg))
            folder.rename(fx.data / "saved-usage")
            folder.write_text("DO-NOT-OVERWRITE")
            out, _ = await run("-e", "storage-failure", "--json")
            result = json.loads(out)
            assert result["answer"] == "SYNTHETIC-ANSWER"
            assert result["accounting"]["dropped_records"] == 1
            assert result["accounting"]["budget_unavailable"]
            assert folder.read_text() == "DO-NOT-OVERWRITE"
            print(
                "Storage failure preserves the completed model response and existing file"
            )


if __name__ == "__main__":
    asyncio.run(main())

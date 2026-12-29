#!/usr/bin/env python3
"""Opt-in POSIX terminal acceptance for /settings with isolated data and a loopback provider."""

import asyncio
import json
from pathlib import Path
import tempfile

from stability import Fixture
from terminal_fixture import terminal


class CheckedRequest:
    """Pass the fixture its usual reader, recording only a key match for POSTs."""

    def __init__(self, reader, matches):
        self.reader = reader
        self.matches = matches
        self.readexactly = reader.readexactly

    async def readuntil(self, separator):
        header = await self.reader.readuntil(separator)
        if header.startswith(b"POST "):
            self.matches.append(
                b"authorization: bearer private-token" in header.lower().splitlines()
            )
        return header


async def main():
    with tempfile.TemporaryDirectory() as directory:
        fx = Fixture(Path(directory))
        matches = []

        async def handle(reader, writer):
            await fx.handle(CheckedRequest(reader, matches), writer)

        async with await asyncio.start_server(handle, "127.0.0.1", 0) as server:
            fx.configure(server.sockets[0].getsockname()[1])
            cfg = fx.data / "config.json"
            data = json.loads(cfg.read_text())
            data["policy"]["auto_verify"] = False
            data["preserve"] = "$UNRELATED"
            cfg.write_text(json.dumps(data))
            for restart in (False, True):
                await interact(fx, cfg, restart)
            assert matches == [True, True]
            assert len(fx.requests) == 2
            saved = "".join(
                f.read_text()
                for f in [*fx.sessions(), *(fx.data / "prompt-history").glob("*.jsonl")]
                if f.is_file()
            )
            for marker in (
                "/settings",
                "new-secret",
                "private-token",
                "BAIJI_TEST_REF",
            ):
                assert marker not in saved, marker
            print(
                "PASS settings PTY · scoped edits, masking, provider, restart, history"
            )


async def interact(fx, cfg, restart):
    local = fx.work / ".baiji/config.json"

    async def scenario(key, shown, raw):
        esc = "\x1b"
        if not restart:
            await key("/settings project usage.warn_percent\r\r")
            shown("Global only")
            assert not local.exists()
            await key(esc)
            await key("/settings usage.daily_cost\r\r\x150.75\ry", 0.55)
            shown("Saved")
            assert json.loads(cfg.read_text())["usage"]["daily_cost"] == 0.75
            await key(esc)
            await key("/settings project api_key\r\r")
            shown("Global only")
            assert not local.exists()
            await key(esc)
            await key("/settings api_key\r\r")
            await key("\x1b[200~new-secret\x1b[201~")
            shown("••••")
            await key("\r")
            shown("y save")
            await key("\x1b[200~y\x1b[201~")
            assert json.loads(cfg.read_text())["api_key"] == "fixture-only"
            await key("n")
            await key("e\x15BAIJI_TEST_REF\r")
            shown("$BAIJI_TEST_REF")
            await key("y", 0.55)
            shown("Saved")
            saved = json.loads(cfg.read_text())
            assert saved["api_key"] == "$BAIJI_TEST_REF"
            assert saved["preserve"] == "$UNRELATED"
            await key(esc)
            await key("/settings project model\r\r\x15fixture-2\ry", 0.55)
            shown("Saved")
            assert json.loads(local.read_text()) == {"model": "fixture-2"}
            assert json.loads(cfg.read_text())["model"] == "fixture-1"
            await key(esc)
            await key("/settings project max_turns\r\r\x150")
            shown("integer in range")
            await key("\x157\ry")
            shown("Running value differs")
            assert json.loads(local.read_text())["max_turns"] == 7
            await key(esc)
            await key("/settings project ui.language\r\r\x15zh\ry")
            shown("配置中心")
            assert not fx.requests
        else:
            await key("/settings project max_turns\r")
            shown("当前运行 7")
            shown("生效来源 项目")
        await key(esc)
        message = "second" if restart else "first"
        await key(message + "\r", 0.85)
        shown("OK-" + message)
        assert fx.last_model == "fixture-2"
        assert "$BAIJI_TEST_REF" not in str(fx.last_messages)
        assert all(
            marker not in raw
            for marker in [b"fixture-only", b"new-secret", b"private-token"]
        )

    await terminal(fx, scenario, BAIJI_TEST_REF="private-token")


if __name__ == "__main__":
    asyncio.run(main())

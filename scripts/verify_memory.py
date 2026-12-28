#!/usr/bin/env python3
"""Release project-memory acceptance using an isolated HOME, two workspaces and one loopback provider."""

import asyncio
import json
import tempfile
from pathlib import Path

from stability import Fixture
from terminal_fixture import terminal


async def main():
    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        fx = Fixture(root)
        async with await asyncio.start_server(fx.handle, "127.0.0.1", 0) as server:
            fx.configure(server.sockets[0].getsockname()[1])
            cfg = fx.data / "config.json"
            config = json.loads(cfg.read_text())
            config["policy"]["auto_verify"] = False
            cfg.write_text(json.dumps(config))
            original = cfg.read_bytes()
            export = fx.work / "shared notes.json"
            incoming = fx.work / "patch.jsonl"
            memory = fx.data / "memory"

            def files():
                return list(memory.glob("*.jsonl"))

            def snapshot():
                assert len(files()) == 1
                return [json.loads(s) for s in files()[0].read_text().splitlines()]

            async def manage(key, shown, raw):
                esc = "\x1b"

                async def expect(needle):
                    for _ in range(24):
                        try:
                            shown(needle)
                            return
                        except AssertionError:
                            await key("", 0.1)
                    shown(needle)

                await key("/memory add decision\r")
                await expect("Project memory")
                await key("SHARED-ONE\x10\r30\r")
                await expect("y confirm all")
                await key("\x1b[200~y\x1b[201~")
                assert not files()
                await key("y")
                await expect("Completed")
                shared = snapshot()[0]
                assert (
                    shared["pinned"]
                    and shared["kind"] == "decision"
                    and shared["valid_until"]
                )
                await key("nLOCAL-HIDDEN\x0c\r\ry")
                assert snapshot()[1]["local_only"]
                await key("/local-hidden\r")
                await expect("Local only")
                await key(esc)
                await key(esc)
                await key("/memory export shared notes.json\r")
                await expect("plain-text workspace file")
                assert not export.exists()
                await key("y")
                shared_export = json.loads(export.read_text())
                assert (
                    len(shared_export["entries"]) == 1
                    and shared_export["entries"][0]["id"] == shared["id"]
                )
                assert "LOCAL-HIDDEN" not in export.read_text()
                assert export.stat().st_mode & 0o777 == 0o600
                await key(esc)
                update = dict(shared, fact="SHARED-TWO", pinned=False)
                expired = {
                    "fact": "EXPIRED-ITEM",
                    "kind": "gotcha",
                    "learned_at": "2019-01-01T00:00:00Z",
                    "valid_until": "2020-01-01T00:00:00Z",
                }
                incoming.write_text(
                    json.dumps(update) + "\n" + json.dumps(expired) + "\n"
                )
                await key("/memory import patch.jsonl\r")
                await expect("Conflict")
                await key("y")
                await expect("Resolve each conflict")
                assert len(snapshot()) == 2
                incoming.write_text("changed after preview")
                await key("uy")
                await expect("Completed")
                notes = snapshot()
                assert len(notes) == 3
                changed = next(e for e in notes if e["id"] == shared["id"])
                assert changed["fact"] == "SHARED-TWO" and changed["pinned"]
                await key(esc)
                await key("/memory search SHARED-TWO\r")
                await expect("SHARED-TWO")
                await key("d")
                await expect("Delete")
                await key("n")
                assert snapshot() == notes
                await key(esc)
                await key(esc)
                assert not fx.requests
                await key("first\r", 0.8)
                await expect("OK-first")
                check_capture(True)

            def check_capture(included):
                request = json.dumps(fx.last_messages, ensure_ascii=False)
                assert ("SHARED-TWO" in request) == included
                assert all(
                    word not in request
                    for word in [
                        "SHARED-ONE",
                        "LOCAL-HIDDEN",
                        "EXPIRED-ITEM",
                        "/memory",
                        "patch.jsonl",
                    ]
                )
                if included:
                    assert "SHARED-TWO" in fx.last_messages[0]["content"]
                    assert all("SHARED-TWO" not in str(m) for m in fx.last_messages[1:])

            async def fresh(prompt, included):
                async with fx.process("-e", prompt, "--plan", "--json") as proc:
                    raw, err = await asyncio.wait_for(proc.communicate(), 20)
                assert proc.returncode == 0
                assert json.loads(raw)["answer"] == "OK-" + prompt
                check_capture(included)

            await terminal(fx, manage)
            await fresh("second", True)
            saved = "".join(
                p.read_text(errors="replace")
                for p in fx.data.rglob("*")
                if p.is_file() and memory not in p.parents
            )
            assert all(
                tag not in saved
                for tag in [
                    "SHARED-ONE",
                    "SHARED-TWO",
                    "LOCAL-HIDDEN",
                    "EXPIRED-ITEM",
                    "/memory",
                    "patch.jsonl",
                ]
            )
            print(
                "PASS memory PTY · review, pin, local notes, expiry, portable export, conflict resolution and fresh session"
            )
            fx.work = root / "other" / fx.work.name
            fx.work.mkdir(parents=True)
            await fresh("third", False)
            assert cfg.read_bytes() == original and len(files()) == 1
            print(
                "PASS memory isolation · separate workspace with the same basename, private history, unchanged configuration"
            )


if __name__ == "__main__":
    asyncio.run(main())

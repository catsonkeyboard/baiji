#!/usr/bin/env python3
"""Test reading, customization and mouse protocol in a private PTY. Never access the OS clipboard."""

import asyncio
import base64
import json
from pathlib import Path
import re
import sys
import tempfile

from stability import BINARY, Fixture, delta, response
from terminal_fixture import terminal
from verify_automation import tool

CODE = 'fn demo() {\n\tprintln!("你好");\n}\n'
ANSWER = "SEARCH-ENTRY\n\n```rust\n" + CODE + "```\n\nEND-ANSWER"
ESC = "\x1b"


class ReaderFixture(Fixture):
    async def reply(self, key, reader, writer):
        if key == "read-example":
            writer.write(tool("read1", "read", path="example.txt"))
        else:
            writer.write(response(delta("OK-" + key) + b"data: [DONE]\n\n"))

    def tool_step(self, message):
        assert "LAST-PAGE-TAG" in message["content"]
        return response(delta(ANSWER) + b"data: [DONE]\n\n")


async def main():
    binary = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else BINARY
    with tempfile.TemporaryDirectory() as tmp:
        fx = ReaderFixture(Path(tmp).resolve(), binary)
        (fx.work / "example.txt").write_text(
            "".join(f"example record {n}\n" for n in range(200)) + "LAST-PAGE-TAG\n"
        )
        async with await asyncio.start_server(fx.handle, "127.0.0.1", 0) as server:
            fx.configure(server.sockets[0].getsockname()[1])
            path = fx.data / "config.json"
            cfg = json.loads(path.read_text())
            cfg["policy"].update(auto_verify=False, max_tool_output_bytes=8192)
            cfg["ui"] = dict(
                theme="forest",
                layout="compact",
                mouse=True,
                clipboard="terminal",
                colors={"accent": "#15C9AF"},
                shortcuts={"chat": "f11"},
            )
            path.write_text(json.dumps(cfg))
            (fx.work / ".baiji").mkdir()
            (fx.work / ".baiji/config.json").write_text(
                json.dumps(
                    {
                        "ui": {
                            "mouse": False,
                            "clipboard": "system",
                            "shortcuts": {"chat": "f12"},
                        }
                    }
                )
            )

            async def scenario(key, shown, raw):
                async def wait(text):
                    for _ in range(40):
                        try:
                            shown(text)
                            return
                        except AssertionError:
                            await key("", 0.08)
                    shown(text)

                assert b"?1000h" in raw
                await key("read-example\r", 0.7)
                await wait("END-ANSWER")
                assert b"38;2;21;201;175" in raw
                await key("/keys\r")
                await wait("F11")
                await key(ESC)
                await key("draft-kept\x1b[23~")
                await wait("Conversation reader")
                await key(" ")
                await wait("Folded")
                await key(ESC)
                await wait("draft-kept")
                await wait("▸")
                await key("\x1b[23~ ")
                await wait("SEARCH-ENTRY")
                await key("2")
                await wait("example record 0")
                await key("\r\x1b[F")
                await wait("LAST-PAGE-TAG")
                await key("\x1b[H")
                await wait("example record 0")
                await key("\x1b[<65;80;13M")
                await wait("example record 3")
                try:
                    shown("example record 0")
                except AssertionError:
                    pass
                else:
                    raise AssertionError("Wheel did not change the visible lines")
                await key("\x1b[15~")
                await wait("example record 3")
                # In full-screen mode the code tab is on row two.
                await key("\x1b[<0;22;2M\x1b[<0;22;2m")
                await wait("fn demo()")
                await key("2\r")
                await key(ESC)
                await key("/LAST-PAGE-TAG\r")
                await wait("LAST-PAGE-TAG")
                await wait("n/N 1/1")
                await key("f")
                await wait("Folded")
                await key(ESC)
                await key("\x1bOR")
                await wait("Type to filter")
                await key("search-entry\r")
                await wait("SEARCH-ENTRY")
                await key("j")
                await wait("END-ANSWER")
                await key("\x12")
                await wait("Prompts")
                await key("read-example\r\r")
                await wait("> read-example")
                assert len(fx.requests["read-example"]) == 1
                await key("\x1b[B")
                await wait("draft-kept")
                await key("\x15")
                await key("/copy\r")
                await wait("fn demo()")
                await key("c")
                await wait("OSC 52")
                await key("\x1b[200~y\x1b[201~")
                assert b"\x1b]52;" not in raw
                await key("n")
                await key("cy")
                encoded = re.findall(rb"\x1b\]52;c;([A-Za-z0-9+/=]+)\x07", bytes(raw))
                assert (
                    len(encoded) == 1 and base64.b64decode(encoded[0]).decode() == CODE
                ), encoded
                await key(ESC)
                await key("/ui layout\r\r\x1b[B\ry", 0.4)
                await wait("Saved")
                assert json.loads(path.read_text())["ui"]["layout"] == "focus"
                await key(ESC)
                await key("/ui mouse\r\ry", 0.4)
                assert b"?1000l" in raw
                assert json.loads(path.read_text())["ui"]["mouse"] is False
                await key(ESC)
                assert b"fixture-only" not in raw

            await terminal(fx, scenario)
            saved = "".join(
                p.read_text()
                for p in [*fx.sessions(), *(fx.data / "prompt-history").glob("*.jsonl")]
            )
            assert all(
                fragment not in saved
                for fragment in ["/ui layout", "/copy", "/keys", "draft-kept"]
            )
            assert sum(len(t) for t in fx.requests.values()) == 1
            print(
                "PTY theme, shortcut remap, folding, long results, wheel, prompt recall and exact OSC 52 copy passed"
            )

            cfg = json.loads(path.read_text())
            cfg["ui"].update(
                language="zh", fold_tools=True, clipboard="disabled", mouse=True
            )
            path.write_text(json.dumps(cfg))

            async def chinese(key, shown, raw):
                await key("read-example\r", 0.7)
                shown("▸")
                await key("/chat\r")
                shown("会话阅读器")
                await key("2")
                shown("已折叠")
                await key("3c")
                shown("剪贴板已在")
                assert b"\x1b]52;" not in raw
                await key(ESC)
                await key("\x1b[21~")
                shown("配置中心")
                await key(ESC)

            await terminal(fx, chinese)
            print(
                "Chinese PTY, startup folding, disabled clipboard and F10 settings passed"
            )


if __name__ == "__main__":
    asyncio.run(main())

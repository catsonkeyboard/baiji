#!/usr/bin/env python3
"""Exercise CLI and terminal image input with synthetic PNGs and one local provider."""

import asyncio
import base64
import json
import re
import struct
import tempfile
import zlib
from pathlib import Path

from stability import Fixture, delta, response
from terminal_fixture import terminal
from verify_automation import tool


def swatch(red):
    def chunk(kind, payload):
        return (
            struct.pack(">I", len(payload))
            + kind
            + payload
            + struct.pack(">I", zlib.crc32(kind + payload))
        )

    rows = (b"\0" + bytes([red, 125, 230]) * 96) * 64
    return (
        b"\x89PNG\r\n\x1a\n"
        + chunk(b"IHDR", struct.pack(">IIBBBBB", 96, 64, 8, 2, 0, 0, 0))
        + chunk(b"IDAT", zlib.compress(rows))
        + chunk(b"IEND", b"")
    )


def parts(req):
    return [
        item["image_url"]["url"]
        for msg in req["messages"]
        if isinstance(msg.get("content"), list)
        for item in msg["content"]
        if item["type"] == "image_url"
    ]


async def main():
    with tempfile.TemporaryDirectory() as directory:
        fx = Fixture(Path(directory))
        pictures = [swatch(20), swatch(200)]
        urls = [
            "data:image/png;base64," + base64.b64encode(raw).decode()
            for raw in pictures
        ]
        calls = []

        async def gateway(reader, writer):
            try:
                header = await reader.readuntil(b"\r\n\r\n")
                if header.startswith(b"GET /v1/models "):
                    data = response(
                        b'{"data":[{"id":"fixture-1","context_length":8192},{"id":"vision","context_length":65536}]}',
                        mime="application/json",
                    )
                else:
                    n = int(re.search(rb"(?im)^content-length:\s*(\d+)", header)[1])
                    req = json.loads(await reader.readexactly(n))
                    calls.append(req)
                    model = req["model"]
                    if model == "reject":
                        data = response(
                            json.dumps({"error": {"message": urls[0]}}).encode(),
                            400,
                            mime="application/json",
                        )
                    elif model == "wait":
                        await asyncio.wait_for(reader.read(1), 15)
                        return
                    elif model == "vision" and req["messages"][-1]["role"] == "user":
                        data = tool("inspect", "read", path="notes.txt")
                    else:
                        data = response(
                            delta("answered-" + model) + b"data: [DONE]\n\n"
                        )
                writer.write(data)
                await writer.drain()
            finally:
                writer.close()

        async with await asyncio.start_server(gateway, "127.0.0.1", 0) as server:
            fx.configure(server.sockets[0].getsockname()[1])
            cfg = fx.data / "config.json"
            config = json.loads(cfg.read_text())
            config["vision_model"] = "vision"
            config["policy"]["auto_verify"] = False
            cfg.write_text(json.dumps(config))
            original = cfg.read_bytes()
            (fx.work / "notes.txt").write_text("test attachment")
            folder = fx.work / "private-dir"
            folder.mkdir()
            first = folder / "one a.png"
            first.write_bytes(pictures[0])
            (folder / "two.png").write_bytes(pictures[1])

            async def cli(*args, code=0):
                async with fx.process(*args) as proc:
                    out, err = await asyncio.wait_for(proc.communicate(), 20)
                assert proc.returncode == code, (proc.returncode, err[:160])
                assert all(url.encode() not in out + err for url in urls)
                return out

            request = [
                "-e",
                "compare @notes.txt",
                "--image",
                "private-dir/one a.png",
                "--image",
                "private-dir/two.png",
            ]
            metadata = json.loads(await cli(*request, "--preview-refs"))
            assert (
                metadata[1]["name"] == "one a.png"
                and metadata[2]["width"] == 96
                and not calls
            )
            result = json.loads(await cli(*request, "--refs", "--json"))
            assert result["model"] == "vision" and result["answer"] == "answered-vision"
            assert len(calls) == 2 and all(
                parts(req) == urls and req["model"] == "vision" for req in calls
            )
            assert "test attachment" in str(calls[0]["messages"][-1])
            await cli("--session", result["session_id"], "-e", "after")
            assert calls[-1]["model"] == "fixture-1" and not parts(calls[-1])
            rows = (
                await cli(
                    "-e",
                    "one",
                    "--image",
                    "private-dir/two.png",
                    "--model",
                    "explicit",
                    "--stream-json",
                )
            ).splitlines()
            assert json.loads(rows[-1])["model"] == "explicit" and parts(calls[-1]) == [
                urls[1]
            ]
            failed = await cli(
                "-e",
                "one",
                "--image",
                "private-dir/one a.png",
                "--model",
                "reject",
                "--json",
                code=1,
            )
            assert json.loads(failed)["error"]["http_status"] == 400
            await cli(
                "-e",
                "one",
                "--image",
                "private-dir/one a.png",
                "--model",
                "reject",
                code=1,
            )
            print(
                "CLI image ordering, offline preview, mixed references, tool loop, override, errors and resume passed"
            )

            async def scenario(key, shown, raw):
                # Wait for the actual terminal state. Expensive redraws and
                # asynchronous image decoding can outlast a single key delay.
                async def expect(needle):
                    for _ in range(24):
                        try:
                            shown(needle)
                            return
                        except AssertionError:
                            await key("", 0.1)
                    shown(needle)

                esc = "\x1b"
                before = len(calls)
                await key(
                    'inspect @"private-dir/one a.png" @private-dir/two.png\r', 0.65
                )
                await expect("Review before sending")
                await expect("1/2")
                await expect("one a.png")
                assert "▀".encode() in raw
                await key("\x1b[C")
                await expect("two.png")
                await key("d")
                await expect("1/1")
                first.write_bytes(pictures[1])
                await key("\x1b[200~y\x1b[201~")
                assert len(calls) == before
                await key("y", 1.2)
                await expect("answered-vision")
                assert len(calls) == before + 2 and all(
                    parts(req) == [urls[0]] for req in calls[-2:]
                )
                await key("followup\r", 0.65)
                await expect("answered-fixture-1")
                assert not parts(calls[-1]) and calls[-1]["model"] == "fixture-1"
                for model in ["manual", "reject", "wait"]:
                    await key("/image add private-dir/two.png\r", 0.5)
                    await expect("Attached images")
                    await key("m\x15" + model + "\r")
                    await key(esc)
                    await key("check\r")
                    await expect("y send all")
                    await key("y", 0.85)
                    assert calls[-1]["model"] == model and parts(calls[-1]) == [urls[1]]
                    if model == "wait":
                        await key(esc, 0.65)
                    await key("text-only\r", 0.85)
                    assert calls[-1]["model"] == "fixture-1" and not parts(calls[-1])
                assert all(url.encode() not in raw for url in urls)

            await terminal(fx, scenario)
            assert cfg.read_bytes() == original
            stored = "".join(
                p.read_text(errors="replace") for p in fx.data.rglob("*") if p.is_file()
            )
            assert "[图片：one a.png]" in stored
            assert "private-dir/" not in stored and "data:image/" not in stored
            assert all(url.split(",")[1] not in stored for url in urls)
            print(
                "TUI preview, removal, byte snapshot, cancellation, error, model restoration and private history passed"
            )


if __name__ == "__main__":
    asyncio.run(main())

#!/usr/bin/env python3
"""Release acceptance for /models with two isolated loopback gateways."""

import asyncio
import json
from pathlib import Path
import re
import tempfile

from stability import Fixture, delta, response
from terminal_fixture import terminal


class Gateway:
    def __init__(self, key):
        self.key = key
        self.calls = []
        self.wrong_key = False
        self.deny = False

    async def handle(self, reader, writer):
        try:
            headers = await reader.readuntil(b"\r\n\r\n")
            if b"authorization: bearer " + self.key not in headers.lower().splitlines():
                self.wrong_key = True
                return
            if headers.startswith(b"GET /v1/models "):
                self.calls.append("list")
                payload = {
                    "data": [
                        {"id": "beta-basic"},
                        {
                            "id": "beta-power",
                            "name": "Powerful",
                            "owned_by": "Lab",
                            "context_length": 192000,
                            "max_output_tokens": 2048,
                            "architecture": {"input_modalities": ["text", "image"]},
                            "supported_parameters": ["tools", "reasoning"],
                        },
                        {"id": "bad\nid"},
                        {"id": self.key.decode()},
                    ]
                }
                writer.write(
                    response(json.dumps(payload).encode(), mime="application/json")
                )
            elif headers.startswith(b"POST /v1/chat/completions "):
                n = int(re.search(rb"(?im)^content-length:\s*(\d+)", headers)[1])
                data = json.loads(await reader.readexactly(n))
                self.calls.append(data)
                if self.deny:
                    writer.write(
                        response(
                            b'{"error":{"message":"private-token"}}',
                            401,
                            mime="application/json",
                        )
                    )
                elif data.get("stream"):
                    writer.write(
                        response(
                            delta("Accepted-" + data["model"]) + b"data: [DONE]\n\n"
                        )
                    )
                else:
                    writer.write(
                        response(
                            b'{"choices":[{"index":0,"message":{"role":"assistant","content":"OK"},"finish_reason":"stop"}]}',
                            mime="application/json",
                        )
                    )
            await writer.drain()
        finally:
            writer.close()


async def main():
    with tempfile.TemporaryDirectory() as temp:
        fx = Fixture(Path(temp))
        primary, lab = Gateway(b"fixture-only"), Gateway(b"private-token")
        async with await asyncio.start_server(
            primary.handle, "127.0.0.1", 0
        ) as first, await asyncio.start_server(lab.handle, "127.0.0.1", 0) as second:
            fx.configure(first.sockets[0].getsockname()[1])
            url = f"http://127.0.0.1:{second.sockets[0].getsockname()[1]}/v1"
            cfg = fx.data / "config.json"
            data = json.loads(cfg.read_text())
            data["policy"]["auto_verify"] = False
            data["other"] = "$RAW"
            cfg.write_text(json.dumps(data))

            def saved():
                return json.loads(cfg.read_text())

            esc = "\x1b"

            async def configure(key, shown, raw):
                await key("/models add\r")
                shown("Profile name")
                await key(f"lab\r\r\r{url}\rchat\r$BAIJI_TEST_REF\r")
                await key("beta-basic\r\r")
                shown("Save new profile")
                assert saved() == data and not lab.calls
                await key("y")
                assert (
                    saved()["model_profiles"]["saved"]["lab"]["api_key"]
                    == "$BAIJI_TEST_REF"
                )
                assert saved()["model"] == "fixture-1" and not lab.calls
                await key("r")
                shown("Fetch catalog")
                await key("\x1b[200~y\x1b[201~")
                assert not lab.calls
                await key("y", 0.8)
                shown("Connected")
                assert lab.calls == ["list"]
                await key("/power\r")
                shown("192000")
                shown("reported")
                shown("Image input  yes")
                shown("Tools  yes")
                shown("Reasoning  yes")
                await key("fy")
                assert saved()["model_profiles"]["favorites"]["lab"] == ["beta-power"]
                await key(esc)
                await key("s")
                shown("Favorites")
                shown("beta-power")
                await key("tn")
                assert lab.calls == ["list"]
                lab.deny = True
                await key("ty", 0.85)
                shown("authentication")
                assert saved()["model_profiles"]["active"] == "main"
                lab.deny = False
                await key("ty", 0.85)
                shown("Connected")
                shown("ms")
                for request in lab.calls[1:]:
                    assert request["max_tokens"] == 256
                    assert request["messages"] == [
                        {"role": "user", "content": "Reply with OK."}
                    ]
                    assert not request.get("tools") and request["model"] == "beta-power"
                await key("\r")
                shown("Switch globally")
                await key("y", 0.6)
                shown("Active for the next request")
                assert saved()["api_key"] == "$BAIJI_TEST_REF"
                assert saved()["base_url"] == url and saved()["model"] == "beta-power"
                assert (
                    saved()["other"] == "$RAW"
                    and "private-token" not in cfg.read_text()
                )
                await key(esc)
                await key("actual\r", 0.85)
                shown("Accepted-beta-power")
                assert b"private-token" not in raw and b"fixture-only" not in raw

            async def restart(key, shown, raw):
                await key("/models\r")
                shown("lab / beta-power")
                await key("s")
                shown("Favorites")
                shown("beta-power")
                await key(esc)
                await key(esc)
                await key("/models use main\r")
                shown("Switch model")
                await key("y", 0.6)
                assert saved()["api_key"] == "fixture-only"
                assert (
                    saved()["model_profiles"]["saved"]["lab"]["api_key"]
                    == "$BAIJI_TEST_REF"
                )
                await key(esc)
                await key("again\r", 0.85)
                shown("Accepted-fixture-1")
                assert b"private-token" not in raw and b"fixture-only" not in raw

            for scenario in (configure, restart):
                await terminal(fx, scenario, BAIJI_TEST_REF="private-token")
            assert not primary.wrong_key and not lab.wrong_key
            assert primary.calls[-1]["model"] == "fixture-1"
            assert any(
                isinstance(c, dict) and c.get("stream") and c["model"] == "beta-power"
                for c in lab.calls
            )
            stored = "".join(
                p.read_text()
                for p in [*fx.sessions(), *(fx.data / "prompt-history").glob("*.jsonl")]
                if p.is_file()
            )
            assert all(
                s not in stored
                for s in [
                    "/models",
                    "Reply with OK.",
                    "private-token",
                    "BAIJI_TEST_REF",
                    "fixture-only",
                ]
            )
            print(
                "PASS models PTY · two gateways, discovery, filtering, favorites, 401, probe, switching, restart and isolation"
            )


if __name__ == "__main__":
    asyncio.run(main())

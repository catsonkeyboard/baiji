#!/usr/bin/env python3
"""Release acceptance for the local code index and opt-in context selection."""

import asyncio
import json
import os
from pathlib import Path
import tempfile
from stability import Fixture
from terminal_fixture import terminal


async def main():
    with tempfile.TemporaryDirectory() as temp:
        fx = Fixture(Path(temp))
        project = fx.work
        (project / "app").mkdir()
        (project / "billing").mkdir()
        (project / ".baiji").mkdir()
        (project / ".baiji/flows.json").write_text(
            json.dumps({"invoice processing": "app/api.ts#submitInvoice"})
        )
        entry = project / "app/api.ts"
        entry.write_text(
            "import { postInvoice } from '../billing/ledger';\nexport function submitInvoice(){return postInvoice();}\nconst extra='OUTSIDE-RANGE';"
        )
        ledger = project / "billing/ledger.ts"
        ledger.write_text("export function postInvoice(){return 'TRANSIENT-CODE';}\n")
        (project / "ignored.ts").write_text("function forbiddenSource(){}")
        (project / ".ignore").write_text("ignored.ts\n")

        async def invoke(*args, code=0):
            async with fx.process(*args) as proc:
                out, err = await asyncio.wait_for(proc.communicate(), 15)
            assert proc.returncode == code, (args[:2], proc.returncode, err[:160])
            if code:
                return
            return json.loads(out)

        async def query(*args):
            return await invoke("index", *args, "--json")

        assert not (await query("status"))["stats"]["persisted"]
        assert not (fx.data / "index").exists()
        built = await query("build")
        assert built["stats"]["files"] == built["stats"]["parsed"] == 2
        assert (
            built["overview"]["entries"]["invoice processing"]["symbol"]
            == "submitInvoice"
        )
        cache = next((fx.data / "index").glob("*.json"))
        saved = cache.read_text()
        assert cache.stat().st_mode & 0o777 == 0o600
        assert all(
            s not in saved
            for s in [
                "OUTSIDE-RANGE",
                "TRANSIENT-CODE",
                "forbiddenSource",
                str(project),
            ]
        )
        unchanged = await query("refresh")
        assert unchanged["stats"]["reused"] == 2 and not unchanged["stats"]["parsed"]
        assert cache.read_text() == saved
        flow = await query("flow", "invoice processing")
        assert [s["symbol"] for s in flow["flows"][0]] == [
            "submitInvoice",
            "postInvoice",
        ]
        assert (await query("related", "postInvoice"))["links"][0]["line"] == 2
        old = ledger.stat()
        ledger.write_text(
            ledger.read_text().replace("TRANSIENT-CODE", "SNAPSHOT-CHUNK")
        )
        os.utime(ledger, ns=(old.st_atime_ns, old.st_mtime_ns))
        update = await query("build")
        assert update["stats"]["changed"] == update["stats"]["reused"] == 1
        preview = await invoke(
            "-e", "fix invoice processing", "--auto-refs", "--preview-refs"
        )
        assert [item["path"] for item in preview] == ["app/api.ts", "billing/ledger.ts"]
        assert "OUTSIDE-RANGE" not in str(preview) and "SNAPSHOT-CHUNK" in str(preview)
        assert not (fx.data / "config.json").exists() and not fx.sessions()
        print(
            "Offline status, cold build, incremental refresh, named flow, cross-file callers and range preview passed"
        )

        async with await asyncio.start_server(fx.handle, "127.0.0.1", 0) as server:
            fx.configure(server.sockets[0].getsockname()[1])
            cfg = fx.data / "config.json"
            data = json.loads(cfg.read_text())
            data["policy"]["auto_verify"] = False
            cfg.write_text(json.dumps(data))
            original = cfg.read_bytes()
            prompt = "fix invoice processing"

            # The fixture echoes user text. Never echo the transient attachment.
            async def reply(key, reader, writer):
                from stability import response, delta

                writer.write(response(delta("index-verified") + b"data: [DONE]\n\n"))

            fx.reply = reply
            result = await invoke("-e", prompt, "--json", "--auto-refs", "--plan")
            sent = str(fx.last_messages[-1])
            assert (
                "SNAPSHOT-CHUNK" in sent
                and "OUTSIDE-RANGE" not in sent
                and "forbiddenSource" not in sent
            )
            await invoke("-e", "follow up", "--json", "--session", result["session_id"])
            assert "SNAPSHOT-CHUNK" not in str(fx.last_messages)
            before = sum(len(calls) for calls in fx.requests.values())

            async def scenario(key, shown, raw):
                async def expect(needle):
                    for _ in range(30):
                        try:
                            shown(needle)
                            return
                        except AssertionError:
                            await key("", 0.1)
                    shown(needle)

                await key("/index overview\r", 0.5)
                await expect("Module dependencies")
                await expect("invoice processing")
                await key("\x1b")
                await key("fix invoice processing\x1b[17~", 0.5)
                await expect("Code index")
                await expect("submitInvoice")
                await key("\r", 0.5)
                await expect("Review 2 references")
                assert sum(len(calls) for calls in fx.requests.values()) == before
                ledger.write_text("export function postInvoice(){return 'TOO-LATE';}")
                await key("y", 0.9)
                await expect("index-verified")
                sent = str(fx.last_messages[-1])
                assert "SNAPSHOT-CHUNK" in sent and "TOO-LATE" not in sent
                assert "OUTSIDE-RANGE" not in sent and "forbiddenSource" not in sent

            await terminal(fx, scenario)
            assert cfg.read_bytes() == original
            saved = "".join(
                p.read_text(errors="replace") for p in fx.data.rglob("*") if p.is_file()
            )
            assert (
                "SNAPSHOT-CHUNK" not in saved
                and "/index overview" not in saved
                and "OUTSIDE-RANGE" not in saved
            )
            assert not (await query("search", "forbiddenSource"))["hits"]
            print(
                "CLI request isolation, F6 terminal selection, approval, immutable snapshot and clean history passed"
            )


if __name__ == "__main__":
    asyncio.run(main())

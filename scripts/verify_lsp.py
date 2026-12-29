#!/usr/bin/env python3
"""Opt-in LSP stdio, lifecycle, TUI and edit loop acceptance. Isolated HOME and sources."""

import asyncio
import json
import os
from pathlib import Path
import sys
import tempfile
import time


def send(**packet):
    payload = json.dumps({"jsonrpc": "2.0", **packet}).encode()
    sys.stdout.buffer.write(
        f"Content-Length: {len(payload)}\r\n\r\n".encode() + payload
    )
    sys.stdout.buffer.flush()


def receive():
    header = sys.stdin.buffer.readline()
    if not header:
        raise SystemExit()
    length = int(header.split(b":")[1])
    assert sys.stdin.buffer.readline() == b"\r\n"
    return json.loads(sys.stdin.buffer.read(length))


def fixture(mode):
    assert "ZHIPU_API_KEY" not in os.environ
    root = Path.cwd()
    target = root / "demo.py"
    uri = target.as_uri()
    span = {"start": {"line": 0, "character": 2}, "end": {"line": 0, "character": 3}}
    item = {"uri": uri, "range": span}
    diagnostic = {
        "range": span,
        "severity": 1,
        "code": "E_FIX",
        "message": "Replace BROKEN",
    }
    with (root / "audit").open("a") as audit:

        def record(text):
            print(os.getpid(), text, file=audit, flush=True)

        record("spawn")
        while True:
            msg = receive()
            method, params = msg["method"], msg["params"]
            record(method)
            if method == "exit":
                return
            if method in ("textDocument/didOpen", "textDocument/didChange"):
                doc = params["textDocument"]
                assert doc["uri"] == uri
                if method.endswith("Change"):
                    patch = params["contentChanges"][0]
                    assert patch["range"]["end"] == {"line": 1, "character": 0}
                    assert patch["text"] == target.read_text()
                else:
                    assert doc["text"] == target.read_text()
                if mode == "crash":
                    return
                if mode != "pull":

                    def publish(version, data):
                        send(
                            method="textDocument/publishDiagnostics",
                            params=dict(uri=uri, version=version, diagnostics=data),
                        )

                    publish(doc["version"] - 1, [{**diagnostic, "message": "OUTDATED"}])
                    if mode != "stale":
                        publish(
                            doc["version"],
                            [diagnostic] if "BROKEN" in target.read_text() else [],
                        )
                continue
            if "id" not in msg:
                continue
            if method == "initialize":
                if mode == "hang":
                    time.sleep(12)
                send(
                    id="config",
                    method="workspace/configuration",
                    params={"items": [{"section": "private"}]},
                )
                assert receive()["result"] == [None]
                send(id="edit", method="workspace/applyEdit", params={"edit": {}})
                assert not receive()["result"]["applied"]
                caps = {
                    "textDocumentSync": {"change": 2, "save": {"includeText": True}}
                }
                if mode == "pull":
                    caps["diagnosticProvider"] = {"identifier": "fixture"}
                result = {"capabilities": caps}
            elif method == "shutdown":
                result = None
            elif method == "textDocument/diagnostic":
                assert params["identifier"] == "fixture"
                result = {"kind": "full", "items": [diagnostic]}
            else:
                assert params["position"] == span["start"]
                if method == "textDocument/references":
                    assert params["context"]["includeDeclaration"]
                    result = [
                        item,
                        item,
                        {**item, "uri": (root.parent / "outside.py").as_uri()},
                    ]
                elif method == "textDocument/definition":
                    result = [{"targetUri": uri, "targetSelectionRange": span}]
                elif method == "textDocument/typeDefinition":
                    result = item
                elif method == "textDocument/hover":
                    result = {"contents": {"kind": "markdown", "value": "DOC-CANARY"}}
                elif method == "textDocument/signatureHelp":
                    result = {"signatures": [{"label": "hello(x)"}]}
                else:
                    raise AssertionError(method)
            send(id=msg["id"], result=result)


if __name__ == "__main__" and sys.argv[1:2] == ["--fixture"]:
    fixture(sys.argv[2])
    raise SystemExit()


async def main():
    from stability import Fixture, BINARY, delta, response
    from terminal_fixture import terminal
    from verify_automation import tool

    class Agent(Fixture):
        async def reply(self, key, reader, writer):
            writer.write(tool("bad", "write", path="demo.py", content="# BROKEN\n"))

        def tool_step(self, msg):
            uid = msg["tool_call_id"]
            self.tool_outputs[uid] = msg["content"]
            if uid == "bad" and "E_FIX" in msg["content"]:
                return tool(
                    "fixed",
                    "edit",
                    path="demo.py",
                    old_string="BROKEN",
                    new_string="FIXED",
                )
            if uid == "fixed":
                return tool("check", "lsp", action="diagnostics", path="demo.py")
            return response(delta("verified") + b"data: [DONE]\n\n")

    with tempfile.TemporaryDirectory() as tmp:
        fx = Agent(
            Path(tmp).resolve(),
            Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else BINARY,
        )
        (fx.work.parent / "outside.py").write_text("OUTSIDE\n")
        source, audit, cfg = (
            fx.work / "demo.py",
            fx.work / "audit",
            fx.data / "config.json",
        )
        source.write_text("😀SOURCE-CANARY\n")
        audit.write_text("")
        fx.configure(1)

        def configure(mode="normal", trusted=False):
            config = json.loads(cfg.read_text())
            config["policy"]["auto_verify"] = False
            config["policy"]["require_confirmation_tools"] = ["write", "edit"]
            config["lsp"] = dict(
                servers={
                    "python": {
                        "command": sys.executable,
                        "args": [
                            "-I",
                            "-B",
                            str(Path(__file__).resolve()),
                            "--fixture",
                            mode,
                        ],
                    }
                },
                trusted_projects=[str(fx.work)] if trusted else [],
                diagnostics_wait_ms=550,
                timeout_secs=1 if mode == "hang" else 5,
            )
            cfg.write_text(json.dumps(config))
            return cfg.read_bytes()

        async def invoke(*args, code=0):
            async with fx.process(*args, "--json") as proc:
                out, err = await asyncio.wait_for(proc.communicate(), 18)
            assert proc.returncode == code, (
                args,
                proc.returncode,
                out[:300],
                err[:200],
            )
            assert b"OUTDATED" not in out and b"OUTSIDE" not in out
            return json.loads(out)

        configure()
        await invoke("lsp", "status")
        await invoke("lsp", "hover", "../outside.py:1:2", code=1)
        assert not audit.read_text()
        for action in ["definition", "references", "type", "hover", "signature"]:
            report = await invoke("lsp", action, "demo.py:1:2")
            if action in ["hover", "signature"]:
                assert report["text"] == (
                    "DOC-CANARY" if action == "hover" else "hello(x)"
                )
            else:
                assert (
                    len(report["locations"]) == 1
                    and report["locations"][0]["column"] == 2
                )
                assert report["omitted"] == int(action == "references")
        assert audit.read_text().count(" exit") == 5
        for mode in ["pull", "stale", "crash", "hang"]:
            configure(mode)
            failure = mode in ("hang", "crash")
            report = await invoke("lsp", "diagnostics", "demo.py", code=int(failure))
            if failure:
                assert report["error"] == (
                    "timeout" if mode == "hang" else "stopped"
                ), report
            elif mode == "stale":
                assert report["pending"] and not report["diagnostics"]
            else:
                assert report["diagnostics"][0]["code"] == "E_FIX"
        import signal

        before = audit.read_text()
        async with fx.process("lsp", "hover", "demo.py:1:2", "--json") as proc:
            for _ in range(80):
                if " initialize" in audit.read_text()[len(before) :]:
                    break
                await asyncio.sleep(0.01)
            assert " initialize" in audit.read_text()[len(before) :]
            proc.send_signal(signal.SIGINT)
            out, _ = await asyncio.wait_for(proc.communicate(), 5)
            assert proc.returncode == 1 and json.loads(out)["error"] == "stopped"
        print(
            "CLI navigation, Unicode positions, server requests, push/pull, stale versions, crash, cancellation and timeout passed"
        )
        async with await asyncio.start_server(fx.handle, "127.0.0.1", 0) as server:
            fx.configure(server.sockets[0].getsockname()[1])
            original = configure()
            before = audit.read_text()

            async def scenario(key, shown, raw):
                async def expect(needle):
                    for _ in range(25):
                        try:
                            shown(needle)
                            return
                        except AssertionError:
                            await key("", 0.1)
                    shown(needle)

                await key("/lsp definition demo.py:1:2\r")
                await expect("Start this server?")
                await key("\x1b[200~y\x1b[201~")
                await expect("Start this server?")
                assert audit.read_text() == before
                await key("y")
                await expect("demo.py:1:2")
                await key("\r")
                await expect("SOURCE-CANARY")
                await key("\x1b")
                await key("\x1b")
                await key("/lsp hover demo.py:1:2\r")
                await expect("DOC-CANARY")
                await key("\x1b")
                await key("/lsp restart python\r")
                await expect("running")
                await key("s")
                await expect("manual")
                await key("\x1b")
                await key("/lsp start python\r")
                await expect("Start this server?")
                await key("n")

            await terminal(fx, scenario, ZHIPU_API_KEY="TEST-ENV-CANARY")
            changes = audit.read_text()[len(before) :]
            assert changes.count("spawn") == changes.count(" exit") == 2, changes
            assert cfg.read_bytes() == original and not fx.requests
            saved = "".join(
                p.read_text(errors="replace") for p in fx.data.rglob("*") if p.is_file()
            )
            assert not any(
                s in saved for s in ["/lsp definition", "DOC-CANARY", "SOURCE-CANARY"]
            )
            print(
                "TUI confirmation, preview, server reuse, restart, stop and local history isolation passed"
            )
            before = audit.read_text()
            (fx.work / ".baiji").mkdir(exist_ok=True)
            (fx.work / ".baiji/config.json").write_text(
                cfg.read_text().replace(
                    '"trusted_projects": []',
                    '"trusted_projects": ' + json.dumps([str(fx.work)]),
                )
            )
            await invoke("-e", "untrusted", "--yes")
            assert "[LSP]" not in fx.tool_outputs["bad"] and audit.read_text() == before
            configure(trusted=True)
            source.write_text("# original\n")
            await invoke("-e", "deny", code=2)
            assert source.read_text() == "# original\n" and audit.read_text() == before
            assert "[LSP]" not in fx.tool_outputs["bad"]
            await invoke("-e", "repair", "--yes")
            assert "E_FIX" in fx.tool_outputs["bad"], fx.tool_outputs
            assert "OUTDATED" not in str(fx.tool_outputs)
            assert (
                "0 errors" in fx.tool_outputs["fixed"]
                and "0 errors" in fx.tool_outputs["check"]
            )
            assert source.read_text() == "# FIXED\n"
            changes = audit.read_text()[len(before) :]
            assert changes.count("spawn") == changes.count(" exit") == 1, changes
            assert "didChange" in changes and "didSave" in changes
            print(
                "Workspace trust, write diagnostics, agent repair, incremental sync and recheck passed"
            )
            before = audit.read_text()
            fx.tool_outputs.clear()
            source.write_text("# before approval\n")

            async def preview(key, shown, raw):
                async def wait_for(label):
                    for _ in range(50):
                        try:
                            shown(label)
                            return
                        except AssertionError:
                            await key("", 0.1)
                    shown(label)

                await key("review edits\r")
                await wait_for("BROKEN")
                assert source.read_text() == "# before approval\n"
                assert audit.read_text() == before
                await key("y")
                await wait_for("FIXED")
                assert "E_FIX" in fx.tool_outputs["bad"]
                assert source.read_text() == "# BROKEN\n"
                await key("y")
                await wait_for("verified")
                assert "0 errors" in fx.tool_outputs["fixed"]
                assert "0 errors" in fx.tool_outputs["check"]
                assert source.read_text() == "# FIXED\n"

            await terminal(fx, preview)
            changes = audit.read_text()[len(before) :]
            assert changes.count("spawn") == changes.count(" exit") == 1, changes
            print(
                "TUI diff approval before write, diagnostic feedback and separately approved repair passed"
            )
        for line in audit.read_text().splitlines():
            if line.endswith(" spawn"):
                try:
                    os.kill(int(line.split()[0]), 0)
                except ProcessLookupError:
                    continue
                raise AssertionError("language server left running")


if __name__ == "__main__":
    asyncio.run(main())

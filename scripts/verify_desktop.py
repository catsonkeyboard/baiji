"""Run Pet's real queue, approval broker and adapter against an isolated baiji serve.

Usage: python3 -B scripts/verify_desktop.py --pet ../pet
Requires Bun and an already bootstrapped Pet checkout. No personal keys or app data.
"""
import argparse
import asyncio
import json
from contextlib import asynccontextmanager
from pathlib import Path
import shutil
import tempfile

from stability import BINARY, Fixture, delta, frame, response


class Desktop(Fixture):
    async def reply(self, key, reader, writer):
        if key in {"pause", "write", "disconnect"}:
            change = {"path": f"{key}.txt", "content": "synthetic-only"}
            call = {"index": 0, "id": key, "type": "function",
                    "function": {"name": "write", "arguments": json.dumps(change)}}
            body = frame({"tool_calls": [call]}) + frame({}, "tool_calls") + b"data: [DONE]\n\n"
        else:
            body = delta("served-by-" + self.last_model)
        writer.write(response(body))

    def tool_step(self, message):
        return response(delta("write-finished"))


@asynccontextmanager
async def host(bun, source, binary, fx, env):
    """Launch the real sidecar with an isolated persistent store outside the project."""
    process = await asyncio.create_subprocess_exec(
        bun, source / "main.ts", cwd=fx.home, stdin=asyncio.subprocess.PIPE,
        stdout=asyncio.subprocess.PIPE,
        env=dict(env, PET_DATA_DIR=str(fx.home / "pet-data"), PET_BAIJI_BIN=str(binary)))
    seq = 0

    async def call(method, **params):
        nonlocal seq
        seq += 1
        uid = f"panel:fixture-{seq}"
        request = dict(id=uid, jsonrpc="2.0", method=method, params=params)
        process.stdin.write(json.dumps(request).encode() + b"\n")
        await process.stdin.drain()
        while True:
            line = await asyncio.wait_for(process.stdout.readline(), 10)
            assert line, method
            reply = json.loads(line)
            if reply.get("id") == uid:
                assert "error" not in reply, (method, reply["error"])
                return reply["result"]

    try:
        yield call
    finally:
        process.stdin.close()
        try:
            await asyncio.wait_for(process.wait(), 5)
        except TimeoutError:
            process.kill()
            await process.wait()
            raise
        assert process.returncode == 0, process.returncode


async def wait_run(call, run, status):
    for _ in range(200):
        snap = await call("task.snapshot")
        if status == "approval":
            if any(card["runId"] == run["runId"] for card in snap["permissions"]):
                return
        elif any(row["runId"] == run["runId"] and row["status"] == status for row in snap["runs"]):
            return
        await asyncio.sleep(0.04)
    raise AssertionError(("missing Host state", status, snap["runs"]))


async def host_handoff(bun, source, binary, fx, env):
    async with host(bun, source, binary, fx, env) as call:
        run = await call("task.run", prompt="pause", agent="baiji", cwd=str(fx.work))
        await wait_run(call, run, "approval")
        acknowledgement = await call("task.pause", runId=run["runId"])
        assert acknowledgement["accepted"]
        await wait_run(call, run, "cancelled")
    async with host(bun, source, binary, fx, env) as call:
        sid = run["sessionId"]
        state = await call("baiji.state", sessionId=sid)
        assert state["canResume"] and Path(state["directory"]).samefile(fx.work)
        resumed = await call("task.run", sessionId=sid, prompt="continue",
                             baiji={"action": "resume"}, cwd=state["directory"])
        await wait_run(call, resumed, "done")
        finished = await call("baiji.state", sessionId=sid)
        assert not finished["canResume"]
        assert Path(finished["directory"]).samefile(fx.work)
    assert not (fx.work / "pause.txt").exists()
    print("Real Pet Host: working directory, SQLite restart, recovery and isolated approvals passed.")


async def check(args):
    bun = shutil.which("bun")
    if not bun:
        raise SystemExit("Bun required")
    source = args.pet.resolve() / "packages/agent-host/src"
    if not (source / "agents/baiji/adapter.ts").is_file():
        raise SystemExit("Pass --pet with the path to a Pet checkout")
    with tempfile.TemporaryDirectory(prefix="baiji-desktop-") as root:
        fx = Desktop(Path(root))
        async with await asyncio.start_server(fx.handle, "127.0.0.1", 0) as server:
            fx.configure(server.sockets[0].getsockname()[1])
            settings = fx.data / "config.json"
            cfg = json.loads(settings.read_text())
            cfg["model_profiles"] = {"active": "main", "favorites": {
                "main": ["fixture-2"], "other": ["unrelated-model"]}}
            cfg["policy"].update(require_confirmation_tools=["write", "edit", "bash"], auto_verify=True)
            settings.write_text(json.dumps(cfg))
            verify = fx.work / ".baiji"
            verify.mkdir()
            (verify / "verify.json").write_text(json.dumps({"commands": ["grep -q synthetic write.txt"]}))
            env = dict(HOME=str(fx.home), PATH="/usr/bin:/bin", NO_PROXY="*", no_proxy="*",
                       BAIJI_AGENTS_MD="off", BAIJI_WEB="off", BAIJI_HOOKS="off", BAIJI_SKILLS="off")
            proc = await asyncio.create_subprocess_exec(
                bun, Path(__file__).with_name("verify_pet.ts").resolve(), source, args.binary.resolve(),
                cwd=fx.work, env=env)
            try:
                exit_code = await asyncio.wait_for(proc.wait(), timeout=60)
                assert exit_code == 0, exit_code
            finally:
                if proc.returncode is None:
                    proc.kill()
                    await proc.wait()
            assert json.loads(settings.read_text()) == cfg
            assert not (fx.work / "pause.txt").exists() and not (fx.work / "disconnect.txt").exists()
            assert (fx.work / "write.txt").read_text() == "synthetic-only"
            assert {key: len(fx.requests[key]) for key in ("pause", "disconnect", "write")} == {
                "pause": 1, "disconnect": 1, "write": 1}
            assert sum(len(v) for v in fx.requests.values()) == 6, list(fx.requests)
            print("Desktop integration passed. No prompt replay, model config mutation or unapproved file writes.")
            await host_handoff(bun, source, args.binary.resolve(), fx, env)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--pet", type=Path, required=True)
    parser.add_argument("--binary", type=Path, default=BINARY)
    if not __debug__:
        parser.error("requires unoptimized Python")
    asyncio.run(check(parser.parse_args()))

#!/usr/bin/env python3
"""Offline acceptance for the subscription transport. Never calls a real Codex binary."""
import asyncio
import json
import os
from pathlib import Path
import sys
import tempfile

from stability import BINARY
from terminal_fixture import terminal
from verify_automation import validate, validator
from verify_images import swatch

STUB = r"""
import json
import os
from pathlib import Path
import sys
import time
import re
args = sys.argv[1:]
home = Path.home()
assert "OPENAI_API_KEY" not in os.environ and "CODEX_API_KEY" not in os.environ
assert "ZHIPU_API_KEY" not in os.environ and "OPENAI_BASE_URL" not in os.environ
assert Path.cwd() != home / "project"
if args == ["login","status"]:
    print("Logged in using " + (home / "login").read_text(), file=sys.stderr)
    sys.exit(0)
assert args[:3] == ["-a","never","exec"] and args[-1] == "-"
assert "--ignore-user-config" in args and "--ephemeral" in args
assert args[args.index("--sandbox")+1] == "read-only"
assert 'forced_login_method="chatgpt"' in args and 'web_search="disabled"' in args
assert "shell_tool" in args and "unified_exec" in args and "hooks" in args
assert args[args.index("--model")+1] == "gpt-6.3-astra"
schema = json.loads(Path(args[args.index("--output-schema")+1]).read_text())
assert schema["additionalProperties"] is False
assert not any("PROBE" in arg for arg in args)
raw = sys.stdin.buffer.read()
req = json.loads(raw.split(b"\n",1)[1])
last = req["messages"][-1]
with (home / "invocations").open("a") as log:
    log.write("exec\n")
calls = []
answer = "verified"
prompt = next(m["content"] for m in req["messages"] if m["role"] == "user")
if prompt in ("WINDOW","FULL","NO_STUB"):
    assert raw.index(b'"tools":') < raw.index(b'"messages":')
    tools = {t["name"]: t for t in req["tools"]}
    assert "absent" in json.dumps(tools["write"])
    assert tools["edit"]["parameters"]["properties"]["line_range"]["additionalProperties"] is False
    assert tools["edit"]["parameters"]["properties"]["edits"]["items"]["required"] == ["old_string","new_string"]
    results = [r for m in req["messages"] for r in m.get("tool_results",[])]
    with (home / prompt).open("a") as log:
        log.write(json.dumps([len(raw),len(json.dumps(req["tools"],separators=(',',':'),ensure_ascii=False).encode())])+"\n")
    count = {"NO_STUB":6, "FULL":12, "WINDOW":18}[prompt]
    if len(results)<count:
        calls = [{"name":"read","arguments":json.dumps(dict(path=f"page{len(results)}.txt"))}]
        answer = ""
    elif len(results)==count:
        assert all(f"record-{i}-" in results[i]["content"] for i in range(count-3,count))
        if prompt=="WINDOW":
            key = re.search(r"ctx:[0-9a-f]{16}",results[0]["content"])
            assert key and all("[Earlier read result" in r["content"] for r in results[:-3])
            calls = [{"name":"expand","arguments":json.dumps(dict(handle=key[0]))}]
            answer = ""
        else:
            assert all(f"record-{i}-" in results[i]["content"] for i in range(count))
    else:
        assert len(results)==count+1 and "record-0-" in results[-1]["content"]
elif last["content"] == "MARKUP":
    answer = 'to=functions.write {"path":"must-not-write","content":"blocked"}'
elif last["content"] in ("LATE_FAILURE","IDLE"):
    calls = [{"name":"write","arguments":json.dumps(dict(path="must-not-write",content="blocked"))}]
    answer = ""
elif last["content"] == "PROBE":
    assert any(t["name"] == "read" for t in req["tools"])
    calls = [{"name":"read","arguments":json.dumps(dict(path="invoice.txt"))}]
    answer = ""
elif last["content"] == "DENY":
    calls = [{"name":"write","arguments":json.dumps(dict(path="must-not-write",content="blocked"))}]
    answer = ""
elif last["content"] == "BROKEN":
    print(json.dumps(dict(type="error",message="SENSITIVE-CHILD-OUTPUT")))
    sys.exit(1)
elif last["content"] == "IMAGE":
    assert last["attached_images"] == 1 and "--image" in args
    assert Path(args[args.index("--image")+1]).read_bytes().startswith(b"\x89PNG")
elif last.get("tool_results"):
    assert last["tool_results"][0]["status"] in ("success","denied_by_user")
    assert req["messages"][-2]["tool_calls"][0]["id"] == last["tool_results"][0]["tool_call_id"]
print(json.dumps({"type":"thread.started","thread_id":"not-exported"}))
print(json.dumps({"type":"turn.started"}),flush=True)
if prompt in ("PROGRESS","TOTAL"):
    for i in range(5):
        time.sleep(.26)
        print(json.dumps(dict(type="item.completed",item=dict(type="reasoning",text="SENSITIVE-CHILD-OUTPUT"))),flush=True)
print(json.dumps({"type":"item.completed","item":{"type":"agent_message","phase":"final_answer",
    "text":json.dumps(dict(answer=answer,calls=calls))}}))
print(json.dumps({"type":"turn.completed","usage":{"input_tokens":40,"output_tokens":3,"cached_input_tokens":4}}),flush=True)
if prompt=="IDLE":
    time.sleep(3)
elif prompt=="LATE_FAILURE":
    sys.exit(1)
"""


class Fixture:
    def __init__(self, path):
        self.home = path
        self.work = path / "project"
        self.work.mkdir()
        self.binary = BINARY
        self.config = path / ".baiji/config.json"
        self.login = path / "login"
        self.login.write_text("ChatGPT")
        self.bin = path / "bin"
        self.bin.mkdir()
        self.script = self.bin / "codex"
        self.script.write_text(f"#!{sys.executable}\n" + STUB)
        self.script.chmod(0o700)
        self.env = dict(PATH=f"{self.bin}{os.pathsep}{os.defpath}", HOME=str(path),
                        CODEX_API_KEY="SECRET-CODEX", OPENAI_API_KEY="SECRET-API",
                        ZHIPU_API_KEY="SECRET-OLD", OPENAI_BASE_URL="https://invalid.example",
                        BAIJI_HOOKS="off", BAIJI_WEB="off", BAIJI_AGENTS_MD="off", BAIJI_SKILLS="off")

    async def cli(self, *args, code=0, stream=False):
        proc = await asyncio.create_subprocess_exec(self.binary, *args, "--stream-json" if stream else "--json",
                    cwd=self.work, env=self.env, stdin=asyncio.subprocess.DEVNULL,
                    stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE)
        out, err = await asyncio.wait_for(proc.communicate(), 20)
        assert proc.returncode == code, (args, proc.returncode, err[-160:], out[:160])
        for secret in (b"SECRET-",b"SENSITIVE-CHILD-OUTPUT", b"not-exported"):
            assert secret not in out + err
        if "-e" in args:
            if code == 1 and not stream and json.loads(out)["session_id"] is None:
                # Route and login failures precede any session.
                if validator:
                    validator.validate(json.loads(out))
                return json.loads(out)
            return validate(out,code,stream)[1]
        return json.loads(out)

    async def run(self):
        (self.work / "invoice.txt").write_text("invoice value")
        result = await self.cli("-e","PROBE","--plan",stream=True)
        assert result["vendor"]=="chatgpt" and result["model"]=="gpt-6.3-astra"
        assert result["answer"]=="verified" and result["tools"][0]["name"]=="read"
        assert result["usage"]["total_tokens"]==86 and result["usage"]["cache_read_tokens"]==8
        (self.work/"sample.png").write_bytes(swatch(130))
        image = await self.cli("-e","IMAGE","--image","sample.png")
        assert image["answer"]=="verified"
        original = json.loads(self.config.read_bytes())
        assert original["api_key"] is None and original["vendor"]=="chatgpt"
        assert (await self.cli("--doctor"))["ready"]
        result = await self.cli("-e","DENY",code=2)
        assert result["denied_tools"]==1 and not (self.work/"must-not-write").exists()
        failed = await self.cli("-e","BROKEN",code=1)
        assert failed["failed_tools"]==0
        count=(self.home/"invocations").read_text()
        for patch in ({"api_key":"SECRET-KEY"},{"protocol":"chat"},{"base_url":"https://invalid.example"},
                      {"endpoint":"coding"},{"model":"--unsafe"}):
            self.config.write_text(json.dumps(original | patch))
            assert (await self.cli("-e","PROBE",code=1))["error"]["code"]=="config"
        self.config.write_text(json.dumps(original))
        self.login.write_text("an API key: SECRET-API")
        assert not (await self.cli("--doctor",code=1))["ready"]
        assert (await self.cli("-e","PROBE",code=1))["error"]["code"]=="subscription"
        assert (self.home/"invocations").read_text()==count
        print("Subscription defaults, key isolation, tool pairing, usage, denial and invalid login passed")

    async def efficiency(self):
        # Keep the same directory and file sizes for both measurements.
        for n in range(18):
            (self.work/f"page{n}.txt").write_text((f"record-{n}-"+"a"*100+"\n")*108)
        self.env["BAIJI_COMPRESSION"]="off"
        full = await self.cli("-e","FULL")
        self.env["BAIJI_COMPRESSION"]="on"
        short = await self.cli("-e","WINDOW")
        assert short["answer"] == "verified" and short["tools"][-1]["name"] == "expand"
        saved = short["usage"]["coding"]["read_tokens_saved"]
        assert saved > 0 and full["usage"]["coding"]["read_tokens_saved"] == 0
        history = (self.home/".baiji/sessions"/(short["session_id"]+".jsonl")).read_text()
        assert "[Earlier read result" not in history and "record-0-" in history
        def sizes(name):
            return [json.loads(line) for line in (self.home/name).read_text().splitlines()]
        a,b = sizes("FULL"),sizes("WINDOW")
        assert len(a)==13 and len(b)==20
        assert b[0][1]<a[0][1]*.75 and b[6][0]<a[6][0]*.65
        print(f"Tools {a[0][1]} -> {b[0][1]} bytes, after six reads {a[6][0]} -> {b[6][0]} bytes, saved {saved} estimated read tokens")
        # Compare equal lengths below the independent emergency trim. Then
        # grow the compact chain beyond the raw ceiling and retrieve page 0.
        total, compact = sum(v[0] for v in a), sum(v[0] for v in b[:len(a)])
        assert b[12][0]<a[12][0]*.35 and compact<total*.50
        assert b[18][0]<b[6][0]*1.15 and b[19][0]<b[18][0]*1.30
        print(f"After 12 reads {a[12][0]} -> {b[12][0]} bytes, cumulative {total} -> {compact}. After 18 reads {b[18][0]}, expansion {b[19][0]}")
        cfg=json.loads(self.config.read_bytes())
        cfg["compaction"]["enabled"]=False
        self.config.write_text(json.dumps(cfg))
        disabled = await self.cli("-e","NO_STUB")
        assert disabled["usage"]["coding"]["read_tokens_saved"] == 0
        assert sizes("NO_STUB")[6][0] > b[6][0]
        cfg["policy"].update(model_idle_timeout_secs=1,model_response_timeout_secs=0)
        self.config.write_text(json.dumps(cfg))
        for case,code in [("PROGRESS",0),("IDLE",1),("TOTAL",1),("LATE_FAILURE",1),("MARKUP",0)]:
            if case=="TOTAL":
                cfg["policy"]["model_response_timeout_secs"]=1
                self.config.write_text(json.dumps(cfg))
            result = await self.cli("-e",case,"--yes",code=code,stream=True)
            timing=result["usage"]["model_timing"]
            assert not result["tool_count"] and not (self.work/"must-not-write").exists()
            if case=="PROGRESS":
                assert timing["reasoning_ms"]>=1200 and timing["max_gap_ms"]<1000
            if case in ("IDLE","TOTAL"):
                assert timing["attempts"]==timing["timeouts"]==1 and timing["timeout_phase"]=="reasoning"
                assert timing["last_timeout"]==("idle" if case=="IDLE" else "response")
            if case=="MARKUP":
                assert result["answer"].startswith("to=functions.write")
        print("Progress, idle/total deadlines, nonzero exit and quoted calls passed")

    async def wizard(self):
        async def keys(key,shown,_raw):
            shown("Language")
            await key("\r")
            shown("ChatGPT")
            await key("\r")
            shown("codex login")
            await key("\r")
            shown("gpt-6.3-astra")
            await key("s",.4)
        await terminal(self,keys,args=("init",),quit_command=False,PATH=self.env["PATH"])
        assert json.loads(self.config.read_bytes())["api_key"] is None
        assert not (self.home/"invocations").exists()
        print("First-run subscription setup without an API key or model request passed")


async def main():
    with tempfile.TemporaryDirectory(prefix="baiji-sub-") as tmp:
        await Fixture(Path(tmp).resolve()).run()
    with tempfile.TemporaryDirectory(prefix="baiji-sub-") as tmp:
        await Fixture(Path(tmp).resolve()).wizard()
    with tempfile.TemporaryDirectory(prefix="baiji-window-") as tmp:
        await Fixture(Path(tmp).resolve()).efficiency()


if __name__ == "__main__":
    if not __debug__ or os.name != "posix":
        raise SystemExit("requires unoptimized Python on Unix")
    asyncio.run(main())

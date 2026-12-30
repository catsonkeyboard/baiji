#!/usr/bin/env python3
"""Exercise Baiji edits on an isolated Rust workspace, with an offline Cargo cache.

The loopback model follows reviewed fault/repair scripts. Every pass must be
earned by compiled code. No repository source is sent to a remote provider.
"""
import argparse
import asyncio
import json
import os
import re
from pathlib import Path
import tempfile
from verify_daily import Daily, ROOT, LIB, snapshot
from verify_automation import tool, validate
from verify_collaboration import batch
from verify_subagents import answer

BUDGET = "crates/baiji-context/src/budget.rs"
TYPES = "crates/baiji-ai/src/types.rs"
TEST = "crates/baiji-context/tests/field_regression.rs"
EXAMPLE = "crates/baiji-context/examples/field_behavior.rs"
# case => source, original fragment, deliberate fault, expected diagnosis
FAULTS = {
    "turn-boundary": (LIB, "keep_recent_turns.max(1)", "keep_recent_turns.max(0)", "test"),
    "token-rounding": (BUDGET, "self.non_ascii / 2 + 1", "self.non_ascii / 3 + 1", "test"),
    "context-floor": (BUDGET, ".max(16_000)", ".max(8_000)", "test"),
    "reserve": (BUDGET, "max_output, 0.85", "max_output, 0.75", "test"),
    "stale-anchor": (BUDGET, "anchor_len > messages.len()", "anchor_len >= messages.len()", "test"),
    "thinking": (TYPES, "Self::High => 16384", "Self::High => 8192", "test"),
    "tool-status": (TYPES, 'Self::TimedOut => "timed_out"', 'Self::TimedOut => "failed"', "test"),
    "compiler": (BUDGET, "let mut estimate = TextEstimate::default();",
                 "let mut estimate = MissingEstimate::default();", "build"),
}
TEST_SOURCE = r'''
use baiji_ai::{Message, ThinkingLevel, ToolStatus};
use baiji_context::{anchored_estimate, estimate_text_tokens, in_run_budget, old_region_cutoff};

#[test]
fn turns_and_usage() {
    let history = [Message::user("before"), Message::assistant("ok"), Message::user("now")];
    assert_eq!(old_region_cutoff(&history, 0), Some(2));
    assert!(anchored_estimate(&history, 80, 3).is_some());
    assert!(anchored_estimate(&history, 80, 4).is_none());
    assert_eq!(estimate_text_tokens("ABCD中文"), 3);
}

#[test]
fn window_contract() {
    assert_eq!(in_run_budget(8_000, 4_096), 16_000);
    assert_eq!(in_run_budget(100_000, 4_096), 80_904);
}

#[test]
fn provider_contract() {
    assert_eq!(ThinkingLevel::High.budget_tokens(), 16_384);
    assert_eq!(ToolStatus::TimedOut.as_str(), "timed_out");
}
'''
EXAMPLE_SOURCE = r'''
fn main() {
    println!("[{}, {}, {}]", baiji_context::estimate_text_tokens("ABCD中文"),
             baiji_context::in_run_budget(8_000, 4_096), baiji_ai::ThinkingLevel::High.budget_tokens());
}
'''
COMMAND = "cargo test --locked --offline -q -p baiji-context --test field_regression"
BEHAVIOR = "cargo run --locked --offline -q -p baiji-context --example field_behavior"


class Field(Daily):
    def setup(self, port):
        self.configure(port)
        self.prepare_cargo()
        self.config = self.data / "config.json"
        self.cargo_env.update(CARGO_PROFILE_DEV_DEBUG="0", CARGO_TERM_COLOR="never")
        cfg = json.loads(self.config.read_text())
        cfg.update(max_turns=14, model="field-script", compaction=dict(enabled=False))
        cfg["policy"].update(require_confirmation_tools=["bash", "write", "edit"],
                             verify_repair_attempts=1, bash_timeout_secs=240, max_tool_output_bytes=24576)
        self.config.write_text(json.dumps(cfg))
        for name, content in [(TEST, TEST_SOURCE), (EXAMPLE, EXAMPLE_SOURCE)]:
            (self.work / name).parent.mkdir(parents=True, exist_ok=True)
            assert not (self.work / name).exists()
            (self.work / name).write_text(content)
        self.relays = 0
        self.fixes = 0

    def install_plan(self):
        (self.work / ".baiji").mkdir()
        (self.work / ".baiji/verify.json").write_text(json.dumps(dict(commands=[
            COMMAND, dict(command=BEHAVIOR, expect_json=[3, 16000, 16384])])))

    async def cli(self, *args, code=0):
        proc = await asyncio.create_subprocess_exec(
            self.binary, *args, "--json", cwd=self.work, env=self.cargo_env,
            stdin=asyncio.subprocess.DEVNULL, stdout=asyncio.subprocess.PIPE, stderr=asyncio.subprocess.PIPE)
        try:
            raw, err = await asyncio.wait_for(proc.communicate(), 420)
        finally:
            if proc.returncode is None:
                proc.kill()
                await proc.wait()
        assert proc.returncode == code, (args[:2], proc.returncode, err[-180:], raw[-500:])
        if "-e" in args:
            return validate(raw, code, False)[1]
        return json.loads(raw)

    async def reply(self, key, reader, writer):
        if key in FAULTS:
            self.case = key
            path, old, bad, _ = FAULTS[key]
            payload = tool("inject", "edit", path=path, old_string=old, new_string=bad)
        elif key == "downstream":
            self.case = key
            payload = tool("change-lib", "edit", path="core/src/lib.rs",
                           old_string="n <= 4", new_string="n < 4")
        elif key.startswith("Fix the failed verification") and self.case == "downstream":
            assert "checkout/src/lib.rs:" in key and "Category: test" in key
            payload = tool("fix-lib", "edit", path="core/src/lib.rs",
                           old_string="n < 4", new_string="n <= 4")
        elif key.startswith("Fix the failed verification"):
            path, old, bad, category = FAULTS[self.case]
            assert f"Category: {category}" in key, (self.case, key[:260])
            assert "Workspace source candidate:" in key, (self.case, key[:240])
            assert (BUDGET if category == "build" else TEST) in key
            self.fixes += 1
            payload = tool("repair", "edit", path=path, old_string=bad, new_string=old)
        elif key == "stream-estimate":
            payload = tool("page", "read", path=BUDGET, mode="versioned", offset=1, limit=45)
        elif key == "move-api":
            payload = tool("plan", "todo", action="plan", steps=["move token counter"], check="accept public API")
        elif key.startswith("Continue the saved task"):
            payload = batch(
                ("rename", "edit", dict(path=BUDGET, old_string="pub fn estimate_text_tokens(",
                                        new_string="pub fn count_text_tokens(")),
                ("export", "edit", dict(path=LIB, old_string="estimate_text_tokens,",
                                        new_string="count_text_tokens as estimate_text_tokens,")))
        elif key.startswith("继续，按 todo"):
            self.relays += 1
            payload = tool("mark", "todo", action="update", id=1, status="done", note="public API preserved")
        else:
            raise AssertionError(key[:80])
        writer.write(payload)

    def tool_step(self, m):
        uid = m["tool_call_id"]
        if uid == "page":
            return tool("more", "read", path=BUDGET, mode="versioned", offset=16, limit=44)
        if uid == "more":
            page = next(x for x in self.last_messages if x.get("tool_call_id") == "page")
            assert "Repeated lines omitted" in page["content"] and "window_budget" in page["content"]
            assert "pub fn count_text_tokens" in m["content"]
            return tool("again", "read", path=BUDGET, mode="versioned", offset=16, limit=44)
        if uid == "again":
            prior = next(x for x in self.last_messages if x.get("tool_call_id") == "more")
            assert "Repeated read" in prior["content"]
            assert "pub fn count_text_tokens" in m["content"]
            rev = re.search(r"\[revision (r1_[0-9a-f]+)\]", m["content"])[1]
            start = int(re.search(r"(\d+)\tpub fn count_text_tokens", m["content"])[1])
            # Only the disposable copy is compiled. All proposed lines are fixed by this fixture.
            lines = [
                "pub fn count_text_tokens(s: &str) -> usize {", "    estimate_chunks(&[s])", "}", "",
                "pub fn estimate_chunks(parts: &[&str]) -> usize {", "    let mut total = TextEstimate::default();",
                "    for part in parts { total.push(part); }", "    total.tokens()", "}"]
            return batch(
                ("add-stream", "edit", dict(path=BUDGET, expected_revision=rev,
                     line_range=dict(start=start, end=start+4, lines=lines))),
                ("public", "edit", dict(path=LIB, old_string="count_text_tokens as estimate_text_tokens,",
                      new_string="count_text_tokens as estimate_text_tokens, estimate_chunks,")),
                # Counting each fragment independently yields 6 instead of 3.
                ("example", "edit", dict(path=EXAMPLE, old_string='estimate_text_tokens("ABCD中文")',
                      new_string='estimate_chunks(&["A", "B", "C", "D", "中", "文"])')))
        if uid == "plan":
            return tool("split", "todo", action="split", id=1, steps=["inspect public API", "rename and re-export"])
        if uid == "split":
            return tool("early", "todo", action="update", id=1, status="done")
        if uid == "early":
            assert "dependency order" in m["content"]
            return tool("inspect", "read", path=LIB)
        if uid == "inspect":
            assert "estimate_text_tokens" in m["content"]
            return tool("inspected", "todo", action="update", id=3, status="done", note="found old export")
        if uid == "export":
            # The same module also uses the function locally.
            return tool("local", "edit", path=BUDGET, old_string="estimate_text_tokens(",
                        new_string="count_text_tokens(", replace_all=True)
        if uid == "local":
            return tool("moved", "todo", action="update", id=4, status="done", note="public alias in lib.rs")
        if uid == "mark":
            return tool("accept", "todo", action="update", id=2, status="done", note="ready for independent checks")
        return answer("Stage finished")

    async def downstream(self):
        root = self.home / "multi"
        root.mkdir()
        (root / "Cargo.toml").write_text(
            '[workspace]\nresolver="2"\nmembers=["core","api","checkout","other"]\n')
        for name, dep, source in [
            ("core", "", "pub fn fits(n: u32) -> bool {\n    n <= 4\n}\n"),
            ("api", 'capacity-core = {path="../core"}', "pub use capacity_core::fits;\n"),
            ("checkout", 'capacity-api = {path="../api"}',
             "#[test]\nfn at_capacity() {\n    assert!(capacity_api::fits(4));\n}\n"),
            ("other", "", 'compile_error!("unrelated package selected");\n'),
        ]:
            (root / name / "src").mkdir(parents=True)
            (root / name / "Cargo.toml").write_text(
                f'[package]\nname="capacity-{name}"\nversion="0.1.0"\nedition="2024"\n[dependencies]\n{dep}\n')
            (root / name / "src/lib.rs").write_text(source)
        result = await self.cli("-C", str(root), "-e", "downstream", "--yes", "--verify")
        original, repaired = result["verification_history"]
        assert original["passed"] == 3 and original["failure_kind"] == "test", original
        assert original["checks"][-1]["location"]["path"] == "checkout/src/lib.rs"
        assert repaired["passed"] == 4 and repaired["status"] == "passed"
        for check in repaired["checks"]:
            assert "-p capacity-checkout" in check["command"] and "capacity-other" not in check["command"]
        print("4-package workspace: transitive consumer caught regression, 4 checks passed after repair")

    async def exercise(self, dest):
        scope = await self.cli("--verify-plan", "--changed", BUDGET)
        cmd = scope["checks"][-1]["command"]
        assert "-p baiji-context" in cmd and "-p baiji-harness" in cmd and "-p baiji-ai" not in cmd
        scoped = await self.cli("--verify-plan", "--changed", TEST)
        assert scoped["checks"][-1]["command"] == "cargo test -p baiji-context"
        self.install_plan()
        inputs = []
        for name, (path, old, _bad, category) in FAULTS.items():
            assert (self.work / path).read_text().count(old) == 1, name
            result = await self.cli("-e", name, "--yes", "--verify")
            before, after = result["verification_history"]
            assert before["failure_kind"] == category, (name, before)
            where = before["checks"][0]["location"]
            assert where["path"] == (BUDGET if category == "build" else TEST), where
            assert after["status"] == "passed" and result["task"]["quality"] == "verified"
            assert (self.work / path).read_bytes() == (ROOT / path).read_bytes()
            print(name, "→", category, f"{where['path']}:{where['line']}", "→ passed")
            artifact = dest / (name + ".json")
            artifact.write_text(json.dumps(result))
            inputs.append(name + "=" + str(artifact))
        assert self.fixes == len(FAULTS)
        rename = ["index","migration", BUDGET + "#estimate_text_tokens","count_text_tokens"]
        base = await self.cli(*rename)
        assert base["migration"]["old_users"] >= 1 and not base["migration"]["limited"], base["migration"]
        (self.home / "original.json").write_text(json.dumps(base))
        first = await self.cli("-e", "move-api")
        sid = first["session_id"]
        progress = (await self.cli("session", "summary", sid))["task"]
        assert progress["next_parent_id"] == 1 and progress["next_id"] == 4
        final = await self.cli("--session", sid, "-e", "/continue", "--continue-until-done", "--verify", "--yes")
        assert self.relays == 1 and final["task"]["done"] == final["task"]["total"] == 4
        assert final["task"]["quality"] == "verified" and final["verification"]["behavior_passed"] == 1
        assert "count_text_tokens as estimate_text_tokens" in (self.work / LIB).read_text()
        renamed = await self.cli(*rename,"--baseline",str(self.home / "original.json"))
        assert renamed["comparison"]["passed"] and renamed["comparison"]["expected"] >= 1
        assert renamed["migration"]["old_users"] == 0
        print("Static migration caller check", renamed["comparison"])
        print("API rename, stable child IDs, explicit resume, automatic relay and downstream behavior passed")
        artifact = dest / "move-api.json"
        artifact.write_text(json.dumps(final))
        inputs.append("move-api=" + str(artifact))
        streaming = await self.cli("-e", "stream-estimate", "--yes", "--verify")
        counters = streaming["usage"]["coding"]
        assert counters["reads"] == 3 and counters["repeated_reads"] == 1
        assert counters["read_tokens_saved"] > 0 and counters["successful_edits"] == 3, counters
        assert streaming["repairs"] == 0 and streaming["verification"]["behavior_passed"] == 1
        assert {f["path"] for f in streaming["changes"]} == {BUDGET, LIB, EXAMPLE}
        session = (self.data / "sessions" / (streaming["session_id"] + ".jsonl")).read_text()
        assert "Repeated lines omitted" not in session and "Repeated read:" not in session
        artifact = dest / "stream-estimate.json"
        artifact.write_text(json.dumps(streaming))
        inputs.append("stream-estimate=" + str(artifact))
        gate = await self.cli("eval", inputs[-1], "--require-first-pass")
        assert gate["meets_first_pass_gate"]
        print("Guarded streaming API, re-export and example passed", counters)
        report = await self.cli("eval", *inputs, "--require-behavior")
        assert report["models"][0]["behavior_verified"] == len(inputs)
        (dest / "report.json").write_text(json.dumps(report, indent=2) + "\n")
        print("Verified engineering tasks:", len(inputs), "repairs:", self.fixes)


async def main(args):
    with tempfile.TemporaryDirectory(prefix="baiji-field-") as tmp:
        dest = (args.results or Path(tmp) / "artifacts").resolve()
        dest.mkdir()
        actor = Field(Path(tmp).resolve())
        snapshot(actor.work)
        async with await asyncio.start_server(actor.handle, "127.0.0.1", 0) as server:
            actor.setup(server.sockets[0].getsockname()[1])
            await actor.downstream()
            await actor.exercise(dest)


if __name__ == "__main__":
    if not __debug__ or os.name != "posix":
        raise SystemExit("requires unoptimized Python on Unix")
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--results", type=Path, help="new directory for local result files and report.json")
    asyncio.run(main(parser.parse_args()))

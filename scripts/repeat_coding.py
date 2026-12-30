#!/usr/bin/env python3
"""Repeat a fixed set of isolated ChatGPT subscription tests, or select failed cases from a local report."""
import argparse
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import time

ROOT = Path(__file__).resolve().parents[1]
CASES = {
    "replan": "replan_with_new_prerequisite",
    "delivery": "design_and_deliver_a_feature_with_independent_tests",
    "stages": "staged_delivery_respects_dependencies_across_automatic_runs",
    "clarify": "resolve_ambiguous_capacity_before_approval",
    "freight": "engineering::freight",
    "slot": "engineering::slot",
    "rust": "migration::guarded_rust_migration",
    "typescript": "migration::guarded_typescript_migration",
}


def select_failed(path):
    if path.is_symlink() or not path.is_file():
        raise ValueError("expected a regular report")
    with path.open("rb") as stream:
        raw = stream.read(65537)
    if len(raw) > 65536:
        raise ValueError("report too large")
    data = json.loads(raw)
    if not isinstance(data, dict) or data.get("suite") != "baiji-coding-1":
        raise ValueError("unexpected suite")
    rows = data.get("attempts")
    if not isinstance(rows, list) or not 1 <= len(rows) <= 5 * len(CASES):
        raise ValueError("invalid attempt list")
    failed = set()
    for row in rows:
        if (not isinstance(row, dict) or not isinstance(row.get("case"), str)
                or row["case"] not in CASES or row.get("status") not in ("passed", "failed", "timeout")):
            raise ValueError("unknown case or status")
        if row["status"] != "passed":
            failed.add(row["case"])
    return [case for case in CASES if case in failed]


# Map failures only to stable labels. Never export API bodies, assertions or commands.
FAILURES = {
    b"could not compile": "build",
    b"expected a single replan call": "replan_call",
    b"incorrect dependency order": "replan_order",
    b"replanning lost prior progress": "replan_evidence",
    b"missing clarification": "questions_missing",
    b"unfinished spec became reviewable": "approval",
    b"incomplete fixture operation": "restricted_operation",
    b"fixture run failed": "runtime",
    b"clarification not reflected": "decision_mismatch",
    b"invalid revised design": "revised_design",
    b"missing updated draft": "missing_draft",
    b"invalid fixture cases": "case_format",
    b"malformed boundary": "input_shape",
    b"invalid count": "input_number",
    b"incomplete boundaries or changed implementation": "boundary_coverage",
    b"protected fixture changed": "scope",
    b"engineering contract failed": "behavior",
    b"incomplete guarded migration": "migration",
    b"deadline has elapsed": "timeout",
}


def diagnosis(raw):
    phase = "run"
    for marker in ("draft", "review", "revise", "validate"):
        if ("Decision phase " + marker).encode() in raw:
            phase = marker
    kind = next((reason for marker, reason in FAILURES.items() if marker in raw), "unclassified")
    result = dict(phase=phase, failure_kind=kind)
    if m := re.search(rb"fixture run failed \((turn_limit|token_limit|repeated_tools|no_progress|empty_response|hook|protocol|authentication|permission|rate_limit|timeout|transport|server|request|other)\)", raw):
        result["runtime_kind"] = m[1].decode("ascii")
    targets = re.findall(rb"Fixture target (draft|implementation|absolute|other|missing)\b", raw)
    if targets:
        result["target_kinds"] = sorted({t.decode("ascii") for t in targets})
    rejected = re.findall(rb"Fixture operation (read|write|edit|todo|bash|other) (failed|denied_by_policy|denied_by_user|denied_by_hook|cancelled|timed_out|skipped)\b", raw)
    if rejected:
        result["unsuccessful"] = [(name.decode("ascii"), status.decode("ascii")) for name, status in rejected[:16]]
    return result


def phase_timings(raw):
    """Accept only known labels and counters, even for malformed test output."""
    phases = {}
    phase = None
    for line in raw.splitlines():
        if line.endswith(b"Decision phase draft"):
            phase = "draft"
        elif line.endswith(b"Decision phase revise"):
            phase = "revise"
        elif phase and line.startswith(b"Fixture timing ") and len(line) < 2048:
            try:
                row = json.loads(line[len(b"Fixture timing "):])
            except (ValueError, RecursionError):
                continue
            if not isinstance(row, dict) or not isinstance(row.get("timing"), dict):
                continue
            counters = {}
            for fields, values in [
                ("elapsed_ms turns tokens reads repeated_reads edits edit_failures", row),
                ("attempts wait_ms first_ms reasoning_ms text_ms tool_input_ms finish_ms max_gap_ms tool_batches_ms timeouts", row["timing"]),
            ]:
                for key in fields.split():
                    n = values.get(key)
                    if type(n) is int and 0 <= n < 2**64:
                        counters[key] = n
            for key, allowed in [("last_timeout", ("idle","response","provider")),
                                 ("timeout_phase", ("first","reasoning","text","tool_input","finish"))]:
                if row["timing"].get(key) in allowed:
                    counters[key] = row["timing"][key]
            phases[phase] = counters
            phase = None
    return phases


def run_case(case, attempt, draft_effort=None):
    # No report value can select an executable, tool argument, endpoint or file.
    name = CASES[case]
    command = ["cargo", "test", "--quiet", "--offline", "--locked", "--release", "-p", "baiji",
               "--test", "live_chatgpt", "--", "--ignored", "--exact", "--nocapture", name]
    start = time.monotonic()
    result = dict(case=case, attempt=attempt, provider="chatgpt")
    env = os.environ.copy()
    env.pop("BAIJI_TEST_DRAFT_EFFORT", None)
    if case == "clarify" and draft_effort:
        env["BAIJI_TEST_DRAFT_EFFORT"] = draft_effort
        result["draft_effort"] = draft_effort
    proc = subprocess.run(command, cwd=ROOT, env=env, capture_output=True, stdin=subprocess.DEVNULL)
    # Bound each session in the Rust fixtures. Never forward raw API output or compiler logs.
    out = proc.stdout
    if proc.returncode == 0 and b"test result: ok. 1 passed;" in out:
        status = "passed"
    elif b"deadline has elapsed" in out + proc.stderr:
        status = "timeout"
    else:
        status = "failed"
    for m in re.finditer(
        rb"^Subscription (draft|implementation|engineering) input=(\d{1,20}) cached=(\d{1,20}) output=(\d{1,20}) "
        rb"wait_ms=(\d{1,20}) first_ms=(\d{1,20}) max_gap_ms=(\d{1,20}) saved=(\d{1,20}) estimated=(true|false)$",
        out, re.MULTILINE,
    ):
        result.setdefault("usage", {})[m[1].decode("ascii")] = dict(
            input_tokens=int(m[2]), cache_read_tokens=int(m[3]), output_tokens=int(m[4]),
            wait_ms=int(m[5]), first_ms=int(m[6]), max_gap_ms=int(m[7]),
            read_tokens_saved=int(m[8]), estimated=m[9] == b"true",
        )
    if m := re.search(rb"Engineering changed_files=(\d+)",out):
        result["changed_files"] = int(m[1])
    if m := re.search(rb"Design delivery: draft_turns=(\d+) implementation_turns=(\d+) tasks=(\d+) cases=(\d+) hidden_inputs=(\d+)",out):
        result.update(draft_turns=int(m[1]),implementation_turns=int(m[2]),tasks=int(m[3]),cases=int(m[4]),hidden_inputs=int(m[5]))
    if m := re.search(rb"mutants_detected=(\d+)", out):
        result["mutants_detected"] = int(m[1])
    if m := re.search(rb"Engineering context=(\d+) tokens=(\d+)", out):
        result.update(suggested_ranges=int(m[1]), context_tokens=int(m[2]))
    if m := re.search(rb"Engineering first_pass=(true|false)", out):
        result["first_pass"] = m[1] == b"true"
    issues = re.findall(rb"Oracle failure (statement|producer_shape|public_import|worker_import|worker_arguments|public_arguments|expression|wrong_value|unknown)\b",out)
    if issues:
        result["checks_failed"] = [v.decode("ascii") for v in issues[:2]]
    if case == "clarify":
        result["phases"] = phase_timings(out)
    if status != "passed":
        result.update(diagnosis(out + proc.stderr))
    result.update(status=status, elapsed_ms=round((time.monotonic() - start) * 1000))
    if m := re.search(rb"Engineering indexed=(\d+) turns=(\d+) tokens=(\d+) estimated=(true|false) reads=(\d+) edits=(\d+) failures=(\d+) protected=(true|false) verified=(true|false)", out):
        result.update(index_calls=int(m[1]), turns=int(m[2]), tokens=int(m[3]), estimated=m[4] == b"true",
                      reads=int(m[5]), edits=int(m[6]), edit_failures=int(m[7]), protected=m[8] == b"true", verified=m[9] == b"true")
    if m := re.search(rb"matched=(\d)/3 range_calls=(\d+) turns=(\d+) tokens=(\d+) estimated=(true|false)", out):
        result.update(matched=int(m[1]), range_calls=int(m[2]), turns=int(m[3]),
                      tokens=int(m[4]), estimated=m[5] == b"true")
    if m := re.search(rb"initial=(\d+) revised=(\d+) question_count=(\d+) boundary_cases=3", out):
        result.update(turns=int(m[1]) + int(m[2]), questions=int(m[3]))
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    group = parser.add_mutually_exclusive_group()
    group.add_argument("--case", choices=CASES, action="append")
    group.add_argument("--failed-from", type=Path, help="select only previously failed fixtures")
    parser.add_argument("--draft-effort", choices=["minimal","low","medium","high"], help="clarify case only")
    parser.add_argument("--runs", type=int, choices=range(1, 6), default=2)
    parser.add_argument("--output", type=Path, help="write a new local JSON report")
    parser.add_argument("--list", action="store_true", help="show the selection without running tests")
    args = parser.parse_args()
    try:
        cases = (select_failed(args.failed_from) if args.failed_from
                 else list(dict.fromkeys(args.case or CASES)))
    except (OSError, ValueError, RecursionError):
        parser.error("invalid prior report")
    if args.list or not cases:
        print(json.dumps(dict(cases=cases, runs=args.runs)))
        return 0
    if os.name != "posix" or os.getenv("BAIJI_LIVE_CHATGPT") != "1":
        parser.error("requires Unix and BAIJI_LIVE_CHATGPT=1 to send live requests")
    if not args.output:
        parser.error("--output is required")
    with args.output.open("x", encoding="utf-8") as stream:
        attempts = []
        for n in range(1, args.runs + 1):
            for case in cases:
                row = run_case(case, n, args.draft_effort)
                attempts.append(row)
                passed = sum(r["status"] == "passed" for r in attempts)
                stream.seek(0)
                json.dump(dict(suite="baiji-coding-1", passed=passed, attempts=attempts),
                          stream, indent=2)
                stream.write("\n")
                stream.truncate()
                stream.flush()
                print(json.dumps(row), flush=True)
    return int(passed != len(attempts))


if __name__ == "__main__":
    sys.exit(main())

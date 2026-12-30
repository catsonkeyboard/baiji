//! Offline evaluation of completed CLI artifacts. Keep only metrics and labels.
//! Never rerun commands, load credentials or infer success from assistant text.
mod history;
use anyhow::{Context, Result, ensure};
pub use history::{History, Limits, history};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
};

const FILE_LIMIT: u64 = 4 * 1024 * 1024;
const TOTAL_LIMIT: u64 = 64 * 1024 * 1024;

#[derive(Debug, Serialize)]
pub struct Report {
    pub schema_version: u8,
    pub comparable: bool,
    pub incomparable_cases: Vec<String>,
    pub meets_behavior_gate: bool,
    pub meets_first_pass_gate: bool,
    pub meets_delivery_gate: bool,
    pub minimum_runs: usize,
    pub meets_repeat_gate: bool,
    pub repetitions: Vec<Repetition>,
    pub models: Vec<Model>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub history: Option<History>,
}

#[derive(Debug, Serialize)]
pub struct Model {
    pub vendor: String,
    pub model: String,
    pub runs: usize,
    pub verified: usize,
    pub first_pass: usize,
    pub implementation: Implementation,
    pub model_timing: TimingSummary,
    pub repaired: usize,
    pub behavior_verified: usize,
    pub delivery_verified: usize,
    pub review_required: usize,
    pub pass_rate: f64,
    pub median_ms: u64,
    pub p95_ms: u64,
    pub total_tokens: u64,
    pub estimated_runs: usize,
    pub main_only_runs: usize,
    pub cost: Option<Cost>,
    pub samples: Vec<Sample>,
}

#[derive(Debug, Serialize)]
pub struct Cost {
    pub currency: String,
    pub estimated: f64,
}

#[derive(Debug, Serialize)]
pub struct Sample {
    pub case: String,
    /// One-based argument position. Never export the path or task identifier.
    pub input_index: usize,
    pub outcome: &'static str,
    pub failure_kind: Option<&'static str>,
    pub verified: bool,
    pub behavior_verified: bool,
    pub delivery_verified: bool,
    pub review_required: bool,
    pub repairs: u64,
    pub coding: Option<baiji_agent::CodingStats>,
    pub model_timing: Option<baiji_agent::runtime::ModelTiming>,
    pub clean_first_pass: Option<bool>,
    pub coverage: Option<crate::verification::RuleCoverage>,
    pub passed: u64,
    pub planned: u64,
    pub behavior_passed: u64,
    pub behavior_planned: u64,
    pub cases_planned: u64,
    pub cases_passed: u64,
    pub mutants_planned: u64,
    pub mutants_detected: u64,
    pub duration_ms: u64,
    pub tokens: u64,
    pub estimated: bool,
    pub main_only: bool,
    pub cost: Option<Cost>,
    #[serde(rename = "plan_id")]
    plan: Option<String>,
}

#[derive(Debug, Default, Serialize)]
pub struct Implementation {
    pub measured: usize,
    pub clean_first_pass: usize,
    pub reads: u64,
    pub repeated_reads: u64,
    pub read_tokens_saved: u64,
    pub successful_edits: u64,
    pub failed_edits: u64,
}

#[derive(Debug, Default, Serialize)]
pub struct TimingSummary {
    pub measured: usize,
    pub wait_ms: u64,
    pub reasoning_ms: u64,
    pub max_gap_ms: u64,
    pub timeout_inputs: Vec<usize>,
}

fn model_timing(usage: &Value) -> Result<Option<baiji_agent::runtime::ModelTiming>> {
    let Some(raw) = usage.get("model_timing") else {
        return Ok(None);
    };
    let t: baiji_agent::runtime::ModelTiming = serde_json::from_value(raw.clone())
        .ok()
        .context("invalid model timing")?;
    // Each phase is rounded down separately for each attempt.
    let phases = [
        t.first_ms,
        t.reasoning_ms,
        t.text_ms,
        t.tool_input_ms,
        t.finish_ms,
    ]
    .into_iter()
    .map(u128::from)
    .sum::<u128>();
    ensure!(
        phases <= u128::from(t.wait_ms)
            && u128::from(t.wait_ms) - phases <= 4 * u128::from(t.attempts)
            && t.max_gap_ms <= t.wait_ms
            && t.timeouts <= t.attempts
            && t.last_timeout.is_some() == (t.timeouts > 0)
            && t.timeout_phase.is_some() == (t.timeouts > 0),
        "inconsistent model timing"
    );
    Ok(Some(t))
}

impl Implementation {
    fn observe(&mut self, stats: Option<baiji_agent::CodingStats>, clean: Option<bool>) {
        if let Some(c) = stats {
            self.measured += 1;
            self.clean_first_pass += usize::from(clean == Some(true));
            self.reads += u64::from(c.reads);
            self.repeated_reads += u64::from(c.repeated_reads);
            self.read_tokens_saved = self.read_tokens_saved.saturating_add(c.read_tokens_saved);
            self.successful_edits += u64::from(c.successful_edits);
            self.failed_edits += c.edit_failures.total();
        }
    }
}

fn coding_stats(v: &Value) -> Result<Option<baiji_agent::CodingStats>> {
    let Some(raw) = v["usage"].get("coding") else {
        return Ok(None);
    };
    let stats: baiji_agent::CodingStats = serde_json::from_value(raw.clone())
        .ok()
        .context("invalid coding counters")?;
    let calls = number(v, "tool_count")?;
    let failed = number(v, "failed_tools")?;
    let edits = stats.edit_failures.total();
    ensure!(
        stats.repeated_reads <= stats.reads
            && failed <= calls
            && edits <= failed
            && u64::from(stats.reads) + u64::from(stats.successful_edits) <= calls - failed
            && u64::from(stats.edit_failures.denied) <= number(v, "denied_tools")?,
        "inconsistent coding counters"
    );
    // Tool details may be truncated. All visible file operations must still be counted.
    let tools = v["tools"].as_array().context("missing tool summary")?;
    let hidden = calls
        .checked_sub(tools.len() as u64)
        .context("too many tool records")?;
    ensure!(v["tools_truncated"] == (hidden > 0), "invalid tool count");
    let mut succeeded = 0;
    let mut errors = 0;
    for t in tools {
        if matches!(t["name"].as_str(), Some("edit" | "write")) {
            if t["status"] == "success" {
                succeeded += 1;
            } else {
                errors += 1;
            }
        }
    }
    ensure!(
        succeeded <= u64::from(stats.successful_edits)
            && errors <= edits
            && u64::from(stats.successful_edits) <= succeeded + hidden,
        "inconsistent edit evidence"
    );
    Ok(Some(stats))
}

fn number(v: &Value, key: &str) -> Result<u64> {
    v[key].as_u64().context("missing or invalid result metric")
}
fn label(value: &Value) -> Result<String> {
    let s = value.as_str().context("missing result label")?;
    ensure!(
        !s.trim().is_empty() && s.len() <= 256 && !s.chars().any(char::is_control),
        "invalid result label"
    );
    Ok(s.to_owned())
}

// A JSONL transcript must end at its only result, with every sequence number
// present. A single JSON result can also be pretty-printed.
fn terminal(bytes: &[u8]) -> Result<Value> {
    if let Ok(v) = baiji_ai::parse_unique_json(bytes) {
        ensure!(
            v["type"] == "result"
                && v["seq"].as_u64().is_some_and(|n| n > 0)
                && v["schema_version"] == 1,
            "expected a complete result"
        );
        return Ok(v);
    }
    let mut id = None;
    let mut session = None;
    let mut result = None;
    for (i, line) in bytes
        .split(|b| *b == b'\n')
        .filter(|l| !l.iter().all(u8::is_ascii_whitespace))
        .enumerate()
    {
        let v = baiji_ai::parse_unique_json(line)
            .ok()
            .context("invalid JSON event")?;
        let current = label(&v["task_id"])?;
        ensure!(
            result.is_none()
                && v["type"].is_string()
                && v["schema_version"] == 1
                && v["seq"] == i + 1
                && session.get_or_insert_with(|| v["session_id"].clone()) == &v["session_id"]
                && id.get_or_insert(current.clone()) == &current,
            "inconsistent result stream"
        );
        if v["type"] == "result" {
            result = Some(v);
        }
    }
    result.context("incomplete result stream")
}

fn cost(v: &Value) -> Option<Cost> {
    let currency = v["currency"].as_str()?;
    let t = &v["totals"];
    let estimated = t["estimated_cost"].as_f64()?;
    (currency.len() == 3
        && currency.bytes().all(|c| c.is_ascii_uppercase())
        && estimated.is_finite()
        && estimated >= 0.0
        && t["unpriced_requests"] == 0
        && v["dropped_records"] == 0
        && t["requests"].as_u64()? > 0)
        .then(|| Cost {
            currency: currency.into(),
            estimated,
        })
}

fn sample(case: &str, v: &Value) -> Result<Sample> {
    let exit = number(v, "exit_code")?;
    let outcome = match exit {
        0 => "completed",
        1 => "failed",
        2 => "blocked",
        3 => "unverified",
        130 => "cancelled",
        _ => anyhow::bail!("unsupported exit code"),
    };
    ensure!(
        v["status"] == outcome && v.get("error").is_some() && v["error"].is_null() == (exit == 0),
        "inconsistent outcome"
    );
    let repairs = number(v, "repairs")?;
    let task = &v["task"];
    let check = &v["verification"];
    let coverage: Option<crate::verification::RuleCoverage> =
        serde_json::from_value(check["coverage"].clone())
            .ok()
            .context("invalid rule coverage")?;
    if let Some(c) = coverage {
        ensure!(
            c.matched <= c.changed
                && c.direct_rules.saturating_add(c.downstream_rules) <= 12
                && (c.matched == 0) == (c.direct_rules == 0)
                && (!c.blocked() || check["status"] == "blocked"),
            "inconsistent rule coverage"
        );
    }
    let mut verified = false;
    let mut delivery_verified = false;
    let (mut cases_planned, mut cases_passed) = (0, 0);
    let (mut mutants_planned, mut mutants_detected) = (0, 0);
    let (mut planned, mut passed, mut bp, mut bs) = (0, 0, 0, 0);
    if !check.is_null() {
        planned = number(check, "planned")?;
        passed = number(check, "passed")?;
        let rows = check["checks"].as_array().context("missing checks")?;
        ensure!(
            rows.len() as u64 <= planned
                && rows
                    .iter()
                    .enumerate()
                    .all(|(i, c)| c["index"] == i + 1 && c["status"].is_string()),
            "invalid check sequence"
        );
        ensure!(
            passed == rows.iter().filter(|c| c["status"] == "success").count() as u64,
            "inconsistent check totals"
        );
        if check.get("behavior_planned").is_some() || check.get("behavior_passed").is_some() {
            bp = number(check, "behavior_planned")?;
            bs = number(check, "behavior_passed")?;
        }
        let expected = rows.iter().filter(|c| c["expects_json"] == true);
        let attempted = expected.clone().count() as u64;
        ensure!(
            bp <= planned
                && attempted <= bp
                && bs == expected.filter(|c| c["status"] == "success").count() as u64,
            "inconsistent behavior totals"
        );
        if check.get("cases_planned").is_some()
            || check.get("cases_passed").is_some()
            || rows.iter().any(|r| r["spec_runner"] == true)
        {
            cases_planned = number(check, "cases_planned")?;
            cases_passed = number(check, "cases_passed")?;
            let mut runners = rows.iter().filter(|r| r["spec_runner"] == true);
            let first = runners.next();
            let expected = if first.is_some_and(|r| r["status"] == "success") {
                cases_planned
            } else {
                0
            };
            ensure!(
                cases_planned <= 64
                    && first.is_none_or(|r| r["expects_json"] == true && cases_planned > 0)
                    && runners.next().is_none()
                    && cases_passed == expected,
                "inconsistent design evidence"
            );
        }
        if check.get("mutants_planned").is_some()
            || check.get("mutants_detected").is_some()
            || rows.iter().any(|r| r["spec_mutant"] == true)
        {
            mutants_planned = number(check, "mutants_planned")?;
            mutants_detected = number(check, "mutants_detected")?;
            let probes = rows.iter().filter(|r| r["spec_mutant"] == true);
            let main = rows.iter().position(|r| r["spec_runner"] == true);
            ensure!(
                mutants_planned <= 11
                    && mutants_planned <= bp
                    && probes.clone().count() as u64 <= mutants_planned
                    && probes.filter(|r| r["status"] == "success").count() as u64
                        == mutants_detected
                    && (mutants_planned == 0 || (cases_planned > 0 && mutants_planned < bp))
                    && rows
                        .iter()
                        .enumerate()
                        .all(|(i, r)| r["spec_mutant"] != true
                            || (r["spec_runner"] == false
                                && r["expects_json"] == true
                                && cases_passed > 0
                                && main.is_some_and(|j| j < i)))
                    && (check["status"] != "passed" || mutants_detected == mutants_planned),
                "inconsistent mutation evidence"
            );
        }
        let history = v["verification_history"]
            .as_array()
            .context("missing verification history")?;
        let attempts = history.len() as u64;
        ensure!(
            history.last() == Some(check)
                && (attempts == repairs.saturating_add(1)
                    || (matches!(exit, 1 | 130) && attempts == repairs))
                && history
                    .iter()
                    .enumerate()
                    .all(|(i, h)| h["attempt"] == i + 1),
            "inconsistent verification history"
        );
        verified = exit == 0
            && v["denied_tools"] == 0
            && task["quality"] == "verified"
            && task["status"] == "completed"
            && task.get("blocker").is_some_and(Value::is_null)
            && task["can_continue"] == false
            && task["total"].is_u64()
            && task["total"] == task["done"]
            && task["unresolved_edits"] == 0
            && check["status"] == "passed"
            && check.get("failure_kind").is_some_and(Value::is_null)
            && passed == planned
            && planned > 0
            && bs == bp
            && cases_passed == cases_planned
            && v["changes_complete"] == true
            && v["changes"]
                .as_array()
                .is_some_and(|c| c.iter().all(|f| f["conflict"] == false));
    }
    if let Some(d) = task.get("delivery").filter(|d| !d.is_null()) {
        let stages = number(d, "total")?;
        let completed = number(d, "completed")?;
        let files = number(d, "planned_files")?;
        let reviewed = number(d, "reviewed_files")?;
        ensure!(
            (2..=12).contains(&stages)
                && completed <= stages
                && (stages..=64).contains(&files)
                && reviewed <= files,
            "invalid stage totals"
        );
        verified &= completed == stages
            && reviewed == files
            && d.get("current").is_some_and(Value::is_null)
            && d["ready"].as_array().is_some_and(Vec::is_empty)
            && task["spec_phase"] == "implement"
            && task["total"].as_u64().is_some_and(|n| n >= stages);
        delivery_verified = verified
            && cases_passed > 0
            && check["checks"].as_array().is_some_and(|rows| {
                rows.iter().any(|r| {
                    r["spec_runner"] == false
                        && r["spec_mutant"] != true
                        && r["status"] == "success"
                })
            });
    }
    let sub = &v["subagents"];
    let mut review_required = false;
    if !sub.is_null() {
        review_required = number(sub, "discarded")? > 0;
        if let Some(groups) = sub.get("reviews") {
            number(groups, "confirmed")?;
            for key in ["rejected", "disputed", "inconclusive"] {
                review_required |= number(groups, key)? > 0;
            }
        }
    }
    let a = &v["accounting"];
    let main_only = a.is_null();
    let tokens = number(
        if main_only { &v["usage"] } else { &a["totals"] },
        "total_tokens",
    )?;
    let estimated = if main_only {
        v["usage"]["estimated"] != false
    } else {
        a["totals"]["estimated_requests"] != 0
    };
    let failure_kind = [
        "behavior",
        "runtime",
        "build",
        "test",
        "lint",
        "environment",
        "timeout",
        "policy",
        "interrupted",
        "configuration",
        "command",
    ]
    .into_iter()
    .find(|k| check["failure_kind"] == *k);
    let coding = coding_stats(v)?;
    let clean_first_pass = coding.map(|c| {
        verified
            && bp > 0
            && !review_required
            && repairs == 0
            && c.successful_edits > 0
            && c.edit_failures.total() == 0
            && v["changes"].as_array().is_some_and(|files| {
                files.iter().any(|f| {
                    f["added"].as_u64().unwrap_or(0) > 0 || f["deleted"].as_u64().unwrap_or(0) > 0
                })
            })
    });
    Ok(Sample {
        input_index: 0,
        mutants_planned,
        mutants_detected,
        model_timing: model_timing(&v["usage"])?,
        coverage,
        coding,
        clean_first_pass,
        case: case.into(),
        outcome,
        verified,
        review_required,
        repairs,
        behavior_verified: verified && bp > 0,
        delivery_verified,
        planned,
        passed,
        behavior_planned: bp,
        cases_planned,
        cases_passed,
        behavior_passed: bs,
        tokens,
        estimated,
        main_only,
        cost: cost(a),
        duration_ms: number(v, "duration_ms")?,
        failure_kind,
        plan: check["plan_id"]
            .as_str()
            .filter(|p| p.len() == 16 && p.bytes().all(|c| c.is_ascii_hexdigit()))
            .map(str::to_owned),
    })
}

impl Model {
    fn aggregate(vendor: String, model: String, mut samples: Vec<Sample>) -> Self {
        samples.sort_by(|a, b| a.case.cmp(&b.case));
        let runs = samples.len();
        let mut elapsed = samples.iter().map(|s| s.duration_ms).collect::<Vec<_>>();
        elapsed.sort_unstable();
        let verified = samples.iter().filter(|s| s.verified).count();
        let first_pass = samples
            .iter()
            .filter(|s| s.verified && s.repairs == 0)
            .count();
        let cost = samples[0].cost.as_ref().and_then(|first| {
            let mut total = 0.0;
            for row in &samples {
                let c = row.cost.as_ref()?;
                if first.currency != c.currency {
                    return None;
                }
                total += c.estimated;
            }
            total.is_finite().then(|| Cost {
                currency: first.currency.clone(),
                estimated: total,
            })
        });
        let mut implementation = Implementation::default();
        let mut model_timing = TimingSummary::default();
        for s in &samples {
            implementation.observe(s.coding, s.clean_first_pass);
            if let Some(t) = s.model_timing {
                model_timing.measured += 1;
                model_timing.wait_ms = model_timing.wait_ms.saturating_add(t.wait_ms);
                model_timing.reasoning_ms =
                    model_timing.reasoning_ms.saturating_add(t.reasoning_ms);
                model_timing.max_gap_ms = model_timing.max_gap_ms.max(t.max_gap_ms);
                if t.timeouts > 0 {
                    model_timing.timeout_inputs.push(s.input_index);
                }
            }
        }
        model_timing.timeout_inputs.sort_unstable();
        Self {
            model_timing,
            implementation,
            vendor,
            model,
            runs,
            verified,
            first_pass,
            repaired: verified - first_pass,
            behavior_verified: samples.iter().filter(|s| s.behavior_verified).count(),
            delivery_verified: samples.iter().filter(|s| s.delivery_verified).count(),
            review_required: samples.iter().filter(|s| s.review_required).count(),
            pass_rate: verified as f64 / runs as f64,
            median_ms: elapsed[(runs - 1) / 2],
            p95_ms: elapsed[(95 * runs).div_ceil(100) - 1],
            total_tokens: samples
                .iter()
                .fold(0u64, |sum, s| sum.saturating_add(s.tokens)),
            estimated_runs: samples.iter().filter(|s| s.estimated).count(),
            main_only_runs: samples.iter().filter(|s| s.main_only).count(),
            cost,
            samples,
        }
    }
}

/// Analyze local schema-v1 results. Unsupported or conflicting samples fail
/// the entire import rather than silently shrinking a denominator.
#[derive(Debug, Serialize)]
pub struct Repetition {
    pub vendor: String,
    pub model: String,
    pub case: String,
    pub runs: usize,
    pub passed: usize,
    pub outcome: &'static str,
    pub failed_inputs: Vec<usize>,
}

pub fn evaluate(root: &Path, inputs: &[(String, PathBuf)]) -> Result<Report> {
    evaluate_repeated(root, inputs, 2)
}

/// Compare the supplied outcomes only. This never schedules another run.
pub fn evaluate_repeated(
    root: &Path,
    inputs: &[(String, PathBuf)],
    minimum_runs: usize,
) -> Result<Report> {
    ensure!(
        (2..=128).contains(&minimum_runs),
        "expected 2–128 repetitions"
    );
    ensure!(
        (1..=128).contains(&inputs.len()),
        "expected 1–128 result files"
    );
    let mut ids = BTreeSet::new();
    let mut groups = BTreeMap::<_, Vec<Sample>>::new();
    let mut remaining = TOTAL_LIMIT;
    for (i, (case, path)) in inputs.iter().enumerate() {
        ensure!(
            !case.is_empty()
                && case.len() <= 96
                && case
                    .chars()
                    .all(|c| c.is_alphanumeric() || "-_.".contains(c)),
            "invalid case label"
        );
        let path = root.join(path);
        let meta = path
            .symlink_metadata()
            .with_context(|| format!("cannot inspect input {}", i + 1))?;
        let cap = remaining.min(FILE_LIMIT);
        ensure!(
            meta.is_file() && meta.len() <= cap,
            "expected bounded regular result file"
        );
        let mut bytes = Vec::new();
        fs::File::open(path)?
            .take(cap + 1)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 <= cap && bytes.len() as u64 == meta.len(),
            "result size changed"
        );
        remaining -= bytes.len() as u64;
        let v = terminal(&bytes).with_context(|| format!("invalid input {}", i + 1))?;
        ensure!(ids.insert(label(&v["task_id"])?), "duplicate task ID");
        let key = (label(&v["vendor"])?, label(&v["model"])?);
        let mut row = sample(case, &v).with_context(|| format!("invalid sample {}", i + 1))?;
        row.input_index = i + 1;
        groups.entry(key).or_default().push(row);
    }
    let models = groups
        .into_iter()
        .map(|((vendor, model), samples)| Model::aggregate(vendor, model, samples))
        .collect::<Vec<_>>();
    // Compare case labels, repetition counts and the actual verification plan
    // (including expectations). Never silently discard a failed sample.
    let mut matrix = BTreeMap::new();
    let mut mismatches = BTreeSet::new();
    for (i, model) in models.iter().enumerate() {
        for s in &model.samples {
            let (plan, counts) = matrix
                .entry(&s.case)
                .or_insert_with(|| (&s.plan, vec![0usize; models.len()]));
            counts[i] += 1;
            if s.plan.is_none() || *plan != &s.plan {
                mismatches.insert(s.case.clone());
            }
        }
    }
    for (case, (_, counts)) in matrix {
        if counts.iter().any(|n| *n != counts[0]) {
            mismatches.insert(case.clone());
        }
    }
    let comparable = mismatches.is_empty();
    let meets_behavior_gate = comparable
        && models
            .iter()
            .all(|m| m.behavior_verified == m.runs && m.review_required == 0);
    let mut repetitions = Vec::new();
    for model in &models {
        for rows in model.samples.chunk_by(|a, b| a.case == b.case) {
            let failed_inputs = rows
                .iter()
                .filter(|s| !s.behavior_verified || s.review_required)
                .map(|s| s.input_index)
                .collect::<Vec<_>>();
            let case = &rows[0].case;
            let passed = rows.len() - failed_inputs.len();
            let outcome = if mismatches.contains(case) {
                "incomparable"
            } else if rows.len() < minimum_runs {
                "insufficient"
            } else if passed == rows.len() {
                "passed"
            } else if passed == 0 {
                "failed"
            } else {
                "mixed"
            };
            repetitions.push(Repetition {
                vendor: model.vendor.clone(),
                model: model.model.clone(),
                case: case.clone(),
                runs: rows.len(),
                passed,
                outcome,
                failed_inputs,
            });
        }
    }
    Ok(Report {
        minimum_runs,
        meets_repeat_gate: meets_behavior_gate
            && repetitions.iter().all(|p| p.runs >= minimum_runs),
        repetitions,
        schema_version: 1,
        history: None,
        comparable,
        incomparable_cases: mismatches.into_iter().collect(),
        meets_behavior_gate,
        meets_first_pass_gate: meets_behavior_gate
            && models
                .iter()
                .all(|m| m.implementation.clean_first_pass == m.runs),
        meets_delivery_gate: meets_behavior_gate
            && models.iter().all(|m| m.delivery_verified == m.runs),
        models,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn evidence(id: &str, model: &str, duration: u64) -> Value {
        let check = json!({"status":"passed","attempt":1,"passed":1,"planned":1,
            "behavior_passed":1,"behavior_planned":1,"failure_kind":null,
            "plan_id":"1234567890abcdef","checks":[{"index":1,"status":"success","expects_json":true}]});
        json!({"schema_version":1,"seq":1,"type":"result","task_id":id,"vendor":"demo",
            "model":model,"duration_ms":duration,"answer":"DO-NOT-EXPORT","denied_tools":0,
            "exit_code":0,"status":"completed","error":null,"repairs":0,
            "task":{"quality":"verified","status":"completed","blocker":null,"can_continue":false,
                "total":1,"done":1,"unresolved_edits":0},"changes_complete":true,
            "changes":[{"path":"PRIVATE-PATH","conflict":false}],
            "usage":{"total_tokens":133,"estimated":true},
            "verification":check,"verification_history":[check]})
    }

    #[test]
    fn timing_evidence_is_optional_and_rejects_inconsistent_totals() {
        let mut v = evidence("timed", "m", 1500);
        assert!(sample("test", &v).unwrap().model_timing.is_none());
        let t = baiji_agent::runtime::ModelTiming {
            attempts: 1,
            wait_ms: 1200,
            first_ms: 200,
            reasoning_ms: 999,
            max_gap_ms: 500,
            ..Default::default()
        };
        v["usage"]["model_timing"] = json!(t);
        assert_eq!(
            sample("test", &v).unwrap().model_timing.unwrap().first_ms,
            200
        );
        for (key, bad) in [
            ("reasoning_ms", json!(1500)),
            ("timeouts", json!(1)),
            ("secret", json!("private")),
        ] {
            let mut edited = v.clone();
            edited["usage"]["model_timing"][key] = bad;
            assert!(sample("test", &edited).is_err());
        }
    }

    #[test]
    fn first_implementation_requires_a_real_diff_and_consistent_edits() {
        let mut v = evidence("1", "m", 12);
        assert!(sample("case", &v).unwrap().clean_first_pass.is_none());
        v["tool_count"] = json!(1);
        v["failed_tools"] = json!(0);
        v["tools"] = json!([{"name":"edit","status":"success"}]);
        v["tools_truncated"] = json!(false);
        v["usage"]["coding"] = json!(baiji_agent::CodingStats {
            successful_edits: 1,
            ..Default::default()
        });
        assert_eq!(sample("case", &v).unwrap().clean_first_pass, Some(false));
        v["changes"][0]["added"] = json!(1);
        assert_eq!(sample("case", &v).unwrap().clean_first_pass, Some(true));
        v["tools"][0]["name"] = json!("read");
        assert!(sample("case", &v).is_err());
        v["tools_truncated"] = json!(true);
        v["tool_count"] = json!(2);
        assert_eq!(sample("case", &v).unwrap().clean_first_pass, Some(true));
        v["usage"]["coding"]["edit_failures"]["detail"] = json!("untrusted");
        assert!(sample("case", &v).is_err());
    }

    #[test]
    fn strict_gate_rejects_stale_claims_and_mismatched_evidence() {
        let v = evidence("1", "m", 12);
        assert!(sample("case", &v).unwrap().behavior_verified);
        for (key, bad) in [
            ("/task/unresolved_edits", json!(1)),
            ("/task/done", json!(0)),
            ("/task/can_continue", json!(true)),
            ("/denied_tools", json!(1)),
            ("/changes_complete", json!(false)),
            ("/changes/0/conflict", json!(true)),
        ] {
            let mut invalid = v.clone();
            *invalid.pointer_mut(key).unwrap() = bad;
            assert!(!sample("case", &invalid).unwrap().verified);
        }
        let mut wrong = v;
        wrong["verification"]["checks"][0]["expects_json"] = json!(false);
        assert!(sample("case", &wrong).is_err());
    }

    #[test]
    fn offline_comparison_aligns_repetitions_and_excludes_sensitive_content() {
        let root = tempfile::tempdir().unwrap();
        let mut inputs = Vec::new();
        for (i, (model, ms)) in [("a", 13), ("a", 10), ("b", 50), ("b", 7)]
            .into_iter()
            .enumerate()
        {
            let name = format!("sample{i}.json");
            fs::write(
                root.path().join(&name),
                evidence(&i.to_string(), model, ms).to_string(),
            )
            .unwrap();
            inputs.push(("capacity".to_owned(), PathBuf::from(name)));
        }
        let report = evaluate(root.path(), &inputs).unwrap();
        assert!(report.meets_behavior_gate && report.meets_repeat_gate);
        assert_eq!(report.repetitions.len(), 2);
        assert!(
            !evaluate_repeated(root.path(), &inputs, 3)
                .unwrap()
                .meets_repeat_gate
        );
        assert!(evaluate_repeated(root.path(), &inputs, 1).is_err());
        let a = &report.models[0];
        assert_eq!(
            (a.runs, a.first_pass, a.median_ms, a.p95_ms, a.total_tokens),
            (2, 2, 10, 13, 266)
        );
        assert!(a.cost.is_none() && a.estimated_runs == 2 && a.main_only_runs == 2);
        let text = serde_json::to_string(&report).unwrap();
        assert!(!text.contains("DO-NOT-EXPORT") && !text.contains("PRIVATE-PATH"));
        assert!(!evaluate(root.path(), &inputs[..3]).unwrap().comparable);
        let duplicate = vec![inputs[0].clone(); 2];
        assert!(evaluate(root.path(), &duplicate).is_err());
    }

    #[test]
    fn invalid_or_mixed_streams_fail_closed() {
        let first = json!({"seq":1,"schema_version":1,"task_id":"id","type":"task_started","session_id":"one"});
        let mut v = evidence("id", "a", 1);
        v["seq"] = json!(2);
        v["session_id"] = json!("two");
        assert!(terminal(format!("{first}\n{v}").as_bytes()).is_err());
        v["session_id"] = json!("one");
        assert!(terminal(format!("{first}\n{v}").as_bytes()).is_ok());
        assert!(terminal(format!("{first}\n{v}\n{v}").as_bytes()).is_err());
        assert!(terminal(first.to_string().as_bytes()).is_err());
    }
}

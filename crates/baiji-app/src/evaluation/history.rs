//! Compare explicit local snapshots, never load or execute the original tasks.
use super::{FILE_LIMIT, Report, TOTAL_LIMIT};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
};

#[derive(Default, Debug, Clone, Copy, Serialize)]
pub struct Limits {
    pub token_growth_pct: Option<u32>,
    pub time_growth_pct: Option<u32>,
}

#[derive(Serialize, Debug)]
pub struct History {
    pub baselines: usize,
    pub limits: Limits,
    pub comparable: bool,
    pub regressed: bool,
    pub cases: Vec<Trend>,
}

#[derive(Serialize, Debug)]
pub struct Trend {
    pub vendor: String,
    pub model: String,
    pub case: String,
    pub points: Vec<Option<Point>>,
    pub mismatch: Option<&'static str>,
    pub regressions: Vec<&'static str>,
}

#[derive(Serialize, Debug)]
pub struct Point {
    pub runs: usize,
    pub verified: usize,
    pub first_pass: usize,
    pub implementation: super::Implementation,
    pub behavior_verified: usize,
    pub review_required: usize,
    pub total_tokens: u64,
    pub median_ms: u64,
    pub estimated_runs: usize,
    pub main_only_runs: usize,
    pub plan_id: Option<String>,
}

#[derive(Deserialize)]
struct Snapshot {
    schema_version: u32,
    models: Vec<Group>,
}

#[derive(Deserialize)]
struct Group {
    vendor: String,
    model: String,
    runs: usize,
    samples: Vec<Row>,
}

#[derive(Deserialize)]
struct Row {
    case: String,
    plan_id: Option<String>,
    verified: bool,
    behavior_verified: bool,
    review_required: bool,
    repairs: u64,
    coding: Option<baiji_agent::CodingStats>,
    clean_first_pass: Option<bool>,
    duration_ms: u64,
    tokens: u64,
    estimated: bool,
    main_only: bool,
    passed: u64,
    planned: u64,
    behavior_passed: u64,
    behavior_planned: u64,
}

type Key = (String, String, String);
type Points = BTreeMap<Key, Point>;

fn points(data: serde_json::Value) -> Result<Points> {
    let snapshot: Snapshot = serde_json::from_value(data)
        .ok()
        .context("invalid evaluation snapshot")?;
    ensure!(
        snapshot.schema_version == 1 && !snapshot.models.is_empty(),
        "unsupported or empty evaluation report"
    );
    let mut buckets = BTreeMap::<Key, Vec<Row>>::new();
    let mut seen = BTreeSet::new();
    let mut count = 0;
    for group in snapshot.models {
        let Group {
            vendor,
            model,
            runs,
            samples,
        } = group;
        for name in [&vendor, &model] {
            ensure!(
                !name.trim().is_empty() && name.len() <= 256 && !name.chars().any(char::is_control),
                "invalid model label"
            );
        }
        count += samples.len();
        ensure!(
            count <= 128
                && runs > 0
                && runs == samples.len()
                && seen.insert((vendor.clone(), model.clone())),
            "invalid snapshot groups"
        );
        for s in samples {
            ensure!(
                !s.case.is_empty()
                    && s.case.len() <= 96
                    && s.case
                        .chars()
                        .all(|c| c.is_alphanumeric() || "-_.".contains(c)),
                "invalid case name"
            );
            ensure!(
                s.plan_id
                    .as_ref()
                    .is_none_or(|p| p.len() == 16 && p.bytes().all(|b| b.is_ascii_hexdigit())),
                "invalid plan ID"
            );
            ensure!(
                s.passed <= s.planned
                    && s.behavior_planned <= s.planned
                    && s.behavior_passed <= s.behavior_planned
                    && s.behavior_passed <= s.passed
                    && (!s.verified
                        || (s.passed == s.planned
                            && s.passed > 0
                            && s.behavior_passed == s.behavior_planned))
                    && s.behavior_verified == (s.verified && s.behavior_passed > 0),
                "inconsistent snapshot evidence"
            );
            ensure!(
                s.coding.is_some() == s.clean_first_pass.is_some()
                    && s.coding.is_none_or(|c| c.repeated_reads <= c.reads
                        && (s.clean_first_pass != Some(true)
                            || (s.behavior_verified
                                && s.repairs == 0
                                && !s.review_required
                                && c.successful_edits > 0
                                && c.edit_failures.total() == 0))),
                "inconsistent implementation evidence"
            );
            buckets
                .entry((vendor.clone(), model.clone(), s.case.clone()))
                .or_default()
                .push(s);
        }
    }
    let mut result = BTreeMap::new();
    for (key, mut rows) in buckets {
        rows.sort_by_key(|s| s.duration_ms);
        let first = &rows[0];
        let plan_id = first.plan_id.clone().filter(|id| {
            rows.iter().all(|r| {
                r.plan_id.as_ref() == Some(id)
                    && r.planned == first.planned
                    && r.behavior_planned == first.behavior_planned
            })
        });
        let mut implementation = super::Implementation::default();
        for row in &rows {
            implementation.observe(row.coding, row.clean_first_pass);
        }
        result.insert(
            key,
            Point {
                implementation,
                runs: rows.len(),
                verified: rows.iter().filter(|s| s.verified).count(),
                first_pass: rows.iter().filter(|s| s.verified && s.repairs == 0).count(),
                behavior_verified: rows.iter().filter(|s| s.behavior_verified).count(),
                review_required: rows.iter().filter(|s| s.review_required).count(),
                total_tokens: rows
                    .iter()
                    .try_fold(0u64, |n, s| n.checked_add(s.tokens))
                    .context("invalid token total")?,
                median_ms: rows[(rows.len() - 1) / 2].duration_ms,
                estimated_runs: rows.iter().filter(|r| r.estimated).count(),
                main_only_runs: rows.iter().filter(|r| r.main_only).count(),
                plan_id,
            },
        );
    }
    Ok(result)
}

fn compare(
    old: Option<&Point>,
    now: Option<&Point>,
    limits: Limits,
) -> (Option<&'static str>, Vec<&'static str>) {
    let (Some(old), Some(now)) = (old, now) else {
        return (Some("missing_case"), vec![]);
    };
    if old.runs != now.runs {
        return (Some("sample_count"), vec![]);
    }
    if old.plan_id.is_none() || old.plan_id != now.plan_id {
        return (Some("verification_plan"), vec![]);
    }
    let mut regressions = Vec::new();
    if now.verified < old.verified {
        regressions.push("verified");
    }
    if now.behavior_verified < old.behavior_verified {
        regressions.push("behavior");
    }
    if now.first_pass < old.first_pass {
        regressions.push("first_pass");
    }
    if now.review_required > old.review_required {
        regressions.push("review_required");
    }
    let exceeded =
        |a: u64, b: u64, p: u32| u128::from(b) * 100 > u128::from(a) * (100 + u128::from(p));
    if let Some(p) = limits.token_growth_pct {
        if (old.main_only_runs, old.estimated_runs) != (now.main_only_runs, now.estimated_runs) {
            return (Some("token_accounting"), regressions);
        }
        if exceeded(old.total_tokens, now.total_tokens, p) {
            regressions.push("tokens");
        }
    }
    if let Some(p) = limits.time_growth_pct
        && exceeded(old.median_ms, now.median_ms, p)
    {
        regressions.push("median_ms");
    }
    (None, regressions)
}

pub fn history(
    root: &Path,
    inputs: &[PathBuf],
    current: &Report,
    limits: Limits,
) -> Result<History> {
    ensure!((1..=12).contains(&inputs.len()), "expected 1-12 snapshots");
    let mut snapshots = Vec::new();
    let mut remaining = TOTAL_LIMIT;
    for (i, path) in inputs.iter().enumerate() {
        let path = root.join(path);
        let meta = path.symlink_metadata()?;
        let cap = FILE_LIMIT.min(remaining);
        ensure!(meta.is_file() && meta.len() <= cap, "invalid baseline file");
        let mut buf = Vec::new();
        fs::File::open(path)?.take(cap + 1).read_to_end(&mut buf)?;
        ensure!(
            buf.len() as u64 == meta.len(),
            "baseline changed during read"
        );
        remaining -= meta.len();
        let data = baiji_ai::parse_unique_json(&buf)
            .ok()
            .context("invalid baseline JSON")?;
        snapshots.push(points(data).with_context(|| format!("invalid baseline {}", i + 1))?);
    }
    let n = inputs.len();
    snapshots.push(points(serde_json::to_value(current)?)?);
    let keys = snapshots[n]
        .keys()
        .chain(snapshots[n - 1].keys())
        .cloned()
        .collect::<BTreeSet<_>>();
    let mut cases = Vec::new();
    for key in keys {
        let points = snapshots
            .iter_mut()
            .map(|m| m.remove(&key))
            .collect::<Vec<_>>();
        let (mismatch, regressions) = compare(points[n - 1].as_ref(), points[n].as_ref(), limits);
        let (vendor, model, case) = key;
        cases.push(Trend {
            vendor,
            model,
            case,
            points,
            mismatch,
            regressions,
        });
    }
    Ok(History {
        baselines: n,
        limits,
        comparable: cases.iter().all(|c| c.mismatch.is_none()),
        regressed: cases.iter().any(|c| !c.regressions.is_empty()),
        cases,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn point() -> Point {
        Point {
            implementation: Default::default(),
            runs: 2,
            verified: 2,
            first_pass: 2,
            behavior_verified: 2,
            review_required: 0,
            total_tokens: 100,
            median_ms: 200,
            estimated_runs: 0,
            main_only_runs: 0,
            plan_id: Some("1234567890abcdef".into()),
        }
    }

    #[test]
    fn quality_changes_are_distinct_from_optional_resource_thresholds() {
        let previous = point();
        let mut current = point();
        current.total_tokens = 110;
        current.median_ms = 250;
        let limits = Limits {
            token_growth_pct: Some(10),
            time_growth_pct: Some(25),
        };
        assert_eq!(
            compare(Some(&previous), Some(&current), limits),
            (None, vec![])
        );
        current.total_tokens += 1;
        current.median_ms += 1;
        assert_eq!(
            compare(Some(&previous), Some(&current), limits).1,
            ["tokens", "median_ms"]
        );
        current.first_pass = 1;
        current.review_required = 1;
        assert_eq!(
            compare(Some(&previous), Some(&current), Limits::default()).1,
            ["first_pass", "review_required"]
        );
        current.main_only_runs = 1;
        assert_eq!(
            compare(Some(&previous), Some(&current), limits).0,
            Some("token_accounting")
        );
    }

    #[test]
    fn plans_and_repetitions_must_match_and_missing_data_never_passes() {
        let mut now = point();
        let old = point();
        let mismatch = |p: Option<&Point>| compare(Some(&old), p, Limits::default()).0;
        assert_eq!(mismatch(None), Some("missing_case"));
        now.plan_id = None;
        assert_eq!(mismatch(Some(&now)), Some("verification_plan"));
        now.plan_id = Some("fedcba0987654321".into());
        assert_eq!(mismatch(Some(&now)), Some("verification_plan"));
        now.runs += 1;
        assert_eq!(mismatch(Some(&now)), Some("sample_count"));
    }
}

use super::*;
use baiji_agent::{
    TaskUsage,
    usage::{Source, UsageSink},
};
use serde_json::json;
use std::{fs, sync::RwLock};
use time::macros::date;

fn config() -> Settings {
    Settings {
        prices: vec![Price {
            vendor: "glm".into(),
            model: "code".into(),
            input: 2.,
            output: 8.,
            cache_read: Some(0.5),
            cache_write: Some(3.),
        }],
        daily_tokens: 1000,
        monthly_tokens: 3000,
        daily_cost: 0.005,
        monthly_cost: 0.01,
        ..Default::default()
    }
}
fn request(input: u64, output: u64) -> TaskUsage {
    TaskUsage {
        input_tokens: input,
        output_tokens: output,
        tokens: input + output,
        ..Default::default()
    }
}
fn entry(project: &str, session: &str, model: &str, input: u64, pico: Option<u64>) -> Entry {
    Entry {
        version: 1,
        project: project.into(),
        session: session.into(),
        vendor: "glm".into(),
        model: model.into(),
        source: "main".into(),
        event: Event::Completion {
            input,
            output: 0,
            read: 0,
            write: 0,
            estimated: false,
            currency: "CNY".into(),
            pico,
        },
    }
}

#[test]
fn usage_cache_rates_are_applied_instead_of_full_input_price() {
    let mut cfg = config();
    let u = TaskUsage {
        cache_read_tokens: 600,
        cache_write_tokens: 150,
        ..request(1000, 250)
    };
    assert_eq!(cfg.quote("glm", "code", u), Some(3_250_000_000));
    assert_eq!(cfg.quote("other", "code", u), None);
    assert_eq!(cfg.quote("glm", "unknown", u), None);
    cfg.prices[0].cache_read = None;
    cfg.prices[0].cache_write = None;
    assert_eq!(cfg.quote("glm", "code", u), Some(4_000_000_000));
    assert_eq!(
        cfg.quote(
            "glm",
            "code",
            TaskUsage {
                cache_read_tokens: 500,
                ..request(250, 0)
            }
        ),
        None
    );
}

#[test]
fn usage_pricing_and_budget_configuration_reject_invalid_or_ambiguous_values() {
    for bad in [
        json!({"currency":"bad"}),
        json!({"warn_percent":0}),
        json!({"daily_cost":-1}),
        json!({"monthly_cost":0.0000001}),
        json!({"daily_tokens":-2}),
        json!({"prices":[{"vendor":"glm","model":"x","input":1,"output":2},{"vendor":"zhipu","model":"x","input":1,"output":2}]}),
        json!({"prices":[{"vendor":"glm","model":"$SECRET","input":2,"output":3}]}),
    ] {
        assert!(Settings::parse(Some(bad)).is_err());
    }
}

#[test]
fn usage_groups_and_budget_windows_are_independent() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let day = date!(2027 - 01 - 02);
    for (when, item) in [
        (
            date!(2026 - 12 - 31),
            entry("a", "old", "code", 10000, None),
        ),
        (
            date!(2027 - 01 - 01),
            entry("a", "previous", "code", 1200, Some(6_000_000_000)),
        ),
        (day, entry("a", "now", "code", 800, Some(4_000_000_000))),
        (day, entry("b", "elsewhere", "code", 1000, None)),
    ] {
        store::append(root, when, &item).unwrap();
    }
    let mut cfg = config();
    let report = |cfg: &Settings, query: Query| report::scan(root, "a", cfg, &query, day).unwrap();
    let r = report(
        &cfg,
        Query {
            group: Group::Session,
            ..Default::default()
        },
    );
    assert_eq!(r.totals.total_tokens, 2000);
    assert_eq!(r.totals.estimated_cost, Some(0.01));
    assert_eq!(r.rows[0].key, "previous");
    assert_eq!(
        r.budgets.iter().map(|b| b.level).collect::<Vec<_>>(),
        [
            Level::Warning,
            Level::Warning,
            Level::Normal,
            Level::Exceeded
        ]
    );
    let r = report(
        &cfg,
        Query {
            group: Group::Date,
            period: Period::Week,
            ..Default::default()
        },
    );
    assert_eq!(r.rows.len(), 3);
    assert_eq!(r.rows[0].key, "2027-01-02");
    assert_eq!(r.totals.unpriced_requests, 1);
    assert_eq!(r.totals.estimated_cost, Some(0.01));
    let r = report(
        &cfg,
        Query {
            from: Some("2026-12-31".into()),
            to: Some("2026-12-31".into()),
            ..Default::default()
        },
    );
    assert_eq!(r.totals.estimated_cost, None);
    assert_eq!(r.budgets[0].used, 800.);
    cfg.budget_scope = Scope::All;
    let r = report(
        &cfg,
        Query {
            group: Group::Project,
            all_projects: true,
            ..Default::default()
        },
    );
    assert_eq!(r.rows.len(), 2);
    assert_eq!(r.totals.total_tokens, 3000);
    assert_eq!(r.budgets[0].level, Level::Exceeded);
    assert!(r.budgets[1].incomplete);
    cfg.currency = "USD".into();
    let r = report(&cfg, Query::default());
    assert_eq!(r.totals.estimated_cost, None);
    assert_eq!(r.totals.unpriced_requests, 2);
    assert_eq!(r.budgets[1].level, Level::Incomplete);
}

#[test]
fn usage_daily_records_handle_partial_lines_and_preserve_snapshotted_prices() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let dir = home.join("usage");
    fs::create_dir(&dir).unwrap();
    let day = date!(2027 - 01 - 01);
    let file = dir.join("2027-01-01.jsonl");
    fs::write(&file, format!("{}\n{{bad", "x".repeat(32 * 1024))).unwrap();
    store::append(home, day, &entry("a", "s", "v", 451, Some(345))).unwrap();
    let r = report::scan(home, "a", &Settings::default(), &Query::default(), day).unwrap();
    assert_eq!(r.skipped, 2);
    assert_eq!(r.totals.total_tokens, 451);
    assert_eq!(r.totals.estimated_cost, Some(345. / 1e12));
}

#[test]
fn usage_concurrent_writers_track_session_changes_without_double_counting() {
    let root = tempfile::tempdir().unwrap();
    let cursor = Arc::new(RwLock::new(Some("first".to_string())));
    let ledger = Arc::new(Ledger::new(
        root.path(),
        "p".into(),
        cursor.clone(),
        config(),
    ));
    ledger.record(
        Source::Main,
        "glm",
        "code",
        Sample::Completion(request(100, 15)),
    );
    *cursor.write().unwrap() = Some("second".into());
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                for _ in 0..12 {
                    ledger.record(
                        Source::Subagent,
                        "glm",
                        "code",
                        Sample::Tool {
                            failed: true,
                            bytes_saved: 120,
                            tokens_saved: 45,
                        },
                    );
                }
            });
        }
    });
    let q = Query {
        group: Group::Session,
        ..Default::default()
    };
    let r = ledger.report(&q).unwrap();
    assert_eq!(ledger.dropped(), 0);
    assert_eq!(r.totals.requests, 1);
    assert_eq!(r.totals.tool_calls, 48);
    assert_eq!(r.totals.failed_tools, 48);
    assert_eq!(r.totals.tool_tokens_saved, 48 * 45);
    assert_eq!(r.rows[0].key, "first");
    assert_eq!(r.rows[1].key, "second");
    assert_eq!(r.rows[1].totals.requests, 0);
}

#[cfg(unix)]
#[test]
fn usage_rejects_links_and_disabled_recording_creates_no_files() {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path();
    let cursor = Arc::new(RwLock::new(Some("session".into())));
    let ledger = Ledger::new(
        path,
        "project".into(),
        cursor.clone(),
        Settings {
            enabled: false,
            ..config()
        },
    );
    ledger.record(
        Source::Main,
        "glm",
        "code",
        Sample::Completion(request(5, 2)),
    );
    assert!(!path.join("usage").exists());
    let ledger = Ledger::new(path, "project".into(), cursor, config());
    ledger.record(
        Source::Main,
        "glm",
        "code",
        Sample::Completion(request(5, 2)),
    );
    let file = fs::read_dir(path.join("usage"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    fs::rename(&file, path.join("saved")).unwrap();
    symlink(path.join("saved"), &file).unwrap();
    ledger.record(
        Source::Main,
        "glm",
        "code",
        Sample::Completion(request(5, 2)),
    );
    assert_eq!(ledger.dropped(), 1);
    assert_eq!(ledger.report(&Query::default()).unwrap().totals.requests, 0);
    assert_eq!(
        fs::read_to_string(path.join("saved"))
            .unwrap()
            .lines()
            .count(),
        1
    );
}

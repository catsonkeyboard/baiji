use super::*;
use crate::tools::{ImportsTool, SearchTool};
use baiji_agent::AgentTool;
use serde_json::json;
use std::{fs, path::PathBuf};

struct Fixture {
    _temp: tempfile::TempDir,
    env: ExecutionEnv,
    dir: PathBuf,
}
impl Fixture {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("workspace");
        let dir = tmp.path().join("index");
        fs::create_dir(&root).unwrap();
        Self {
            env: ExecutionEnv::new(root).with_index_dir(dir.clone()),
            dir,
            _temp: tmp,
        }
    }
    fn write(&self, name: &str, source: &str) {
        let file = self.env.workdir.join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, source).unwrap();
    }
    fn run(&self, query: &str) -> Report {
        Knowledge::query(
            &self.env,
            &Request::parse(query).unwrap(),
            &[],
            &CancellationToken::new(),
        )
        .unwrap()
    }
    fn file(&self) -> PathBuf {
        fs::read_dir(&self.dir)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .find(|p| p.extension().unwrap() == "json")
            .unwrap()
    }
}

#[test]
fn cold_warm_changes_removals_and_ignores_revalidate_each_visible_file() {
    let f = Fixture::new();
    f.write("a.rs", "fn alpha() { let msg = \"BODY-CANARY\"; }");
    f.write("sub/b.py", "def handler():\n    return 3\n");
    f.write("target/skip.rs", "fn never() {}");
    f.write(".hidden.rs", "fn hidden() {}");
    assert!(!f.run("status").stats.persisted);
    assert_eq!(f.run("search alpha").stats.files, 2);
    assert!(!f.dir.exists());
    let cold = f.run("build");
    assert_eq!(
        (cold.stats.parsed, cold.stats.reused, cold.stats.added),
        (2, 0, 2)
    );
    let file = f.file();
    let bytes = fs::read_to_string(&file).unwrap();
    assert!(
        !bytes.contains("BODY-CANARY")
            && !bytes.contains("signature")
            && !bytes.contains(f.env.workdir.to_str().unwrap())
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let warm = f.run("refresh");
    assert_eq!((warm.stats.parsed, warm.stats.reused), (0, 2));
    assert_eq!(fs::read_to_string(&file).unwrap(), bytes);
    let before = fs::metadata(f.env.workdir.join("a.rs"))
        .unwrap()
        .modified()
        .unwrap();
    f.write("a.rs", "fn bravo() { let msg = \"BODY-CANARY\"; }");
    fs::File::options()
        .write(true)
        .open(f.env.workdir.join("a.rs"))
        .unwrap()
        .set_modified(before)
        .unwrap();
    let update = f.run("search bravo");
    assert_eq!((update.stats.changed, update.stats.reused), (1, 1));
    assert_eq!(update.hits[0].anchor.symbol, "bravo");
    assert!(f.run("search alpha").hits.is_empty());
    fs::rename(f.env.workdir.join("a.rs"), f.env.workdir.join("new.rs")).unwrap();
    f.write(".ignore", "sub/\n");
    let changed = f.run("overview");
    assert_eq!(
        (
            changed.stats.files,
            changed.stats.added,
            changed.stats.removed
        ),
        (1, 1, 2)
    );
    assert!(!fs::read_to_string(&file).unwrap().contains("handler"));
    assert_eq!(f.run("rebuild").stats.parsed, 1);
}

#[test]
fn corrupt_snapshot_cancel_and_writer_lock_preserve_atomicity() {
    let f = Fixture::new();
    f.write("file.rs", "fn serve() {}");
    f.run("build");
    fs::write(f.file(), "{broken").unwrap();
    assert!(f.run("overview").stats.recovered);
    let bytes = fs::read(f.file()).unwrap();
    f.write("file.rs", "fn changed() {}");
    let token = CancellationToken::new();
    token.cancel();
    let run =
        |c: &CancellationToken| Knowledge::query(&f.env, &Request::parse("build").unwrap(), &[], c);
    assert!(run(&token).is_err());
    let file = fs::File::open(f.file().with_extension("lock")).unwrap();
    file.lock().unwrap();
    assert!(run(&CancellationToken::new()).is_err());
    let transient = f.run("search changed");
    assert_eq!(transient.stats.changed, 1);
    assert!(!transient.stats.persisted && !transient.hits.is_empty());
    assert_eq!(fs::read(f.file()).unwrap(), bytes);
    file.unlock().unwrap();
    assert_eq!(f.run("build").stats.changed, 1);
}

#[test]
fn java_symbols_interfaces_and_call_chain_across_modules() {
    let f = Fixture::new();
    f.write("api/app/Checkout.java","package app;\nimport billing.Invoice;\nclass Checkout {\n  void submitOrder(Invoice service) {\n    service.issueInvoice();\n  }\n}");
    f.write("billing/Invoice.java","package billing;\nimport store.Ledger;\npublic class Invoice implements Printer {\n  void issueInvoice(){ Ledger.persistOrder(); }\n}");
    f.write(
        "billing/Printer.java",
        "package billing;\npublic interface Printer { void printInvoice(); }",
    );
    f.write(
        "store/Ledger.java",
        "package store;\nclass Ledger { static void persistOrder(){} }",
    );
    let overview = f.run("build").overview.unwrap();
    assert_eq!(overview.languages["Java"], 4);
    assert!(
        overview
            .modules
            .iter()
            .any(|m| m.path == "api" && m.dependencies.contains(&"billing".to_string()))
    );
    let api = f.run("search Printer");
    assert_eq!(api.hits[0].anchor.kind, "interface");
    let entry = &f.run("search submitOrder").hits[0].anchor;
    assert_eq!((entry.start, entry.end), (4, 6));
    let related = f.run("related issueInvoice");
    assert!(
        related
            .links
            .iter()
            .any(|l| l.from.symbol == "submitOrder" && l.line == 5)
    );
    assert!(related.links.iter().any(|l| l.to.symbol == "persistOrder"));
    let report = f.run("flow submitOrder");
    assert_eq!(
        report.flows[0]
            .iter()
            .map(|a| a.symbol.as_str())
            .collect::<Vec<_>>(),
        ["submitOrder", "issueInvoice", "persistOrder"]
    );
    assert_eq!(f.run("flow api/app/Checkout.java#L4").flows, report.flows);
}

#[test]
fn prefer_matching_import_and_do_not_connect_ambiguous_names() {
    let f = Fixture::new();
    f.write("src/service.ts", "export const chargeCard = () => 1;");
    f.write("other/service.ts", "export const chargeCard = () => 2;");
    f.write(
        "src/main.ts",
        "import { chargeCard } from './service';\nexport function checkout(){chargeCard();}",
    );
    f.write("other/task.ts", "function unrelated(){chargeCard();}");
    f.write("api.ts", "interface Payments { sendRequest(): void; }");
    assert_eq!(f.run("search sendRequest").hits[0].anchor.kind, "method");
    let flows = f.run("flow checkout").flows;
    assert_eq!(flows.len(), 1);
    assert_eq!(flows[0][1].path, "src/service.ts");
    assert!(f.run("flow unrelated").flows.is_empty());
    let related = f.run("related src/service.ts");
    assert!(
        related
            .links
            .iter()
            .any(|l| l.kind == "import" && l.from.path == "src/main.ts")
    );
    f.write("src/service.ts", "export function replacement() {}");
    assert!(f.run("flow checkout").flows.is_empty());
}

#[test]
fn cycles_and_exclusions_are_bounded_and_never_reappear_in_related_results() {
    let f = Fixture::new();
    f.write(
        "run.py",
        "from lib import step\ndef run_task():\n    step()\n",
    );
    f.write(
        "lib.py",
        "from run import run_task\ndef step():\n    run_task()\n",
    );
    let report = f.run("flow run_task");
    assert_eq!(report.flows[0].len(), 2);
    let selection = f.run("task fix run_task");
    assert_eq!(selection.hits.len(), 2);
    let excluded = Knowledge::query(
        &f.env,
        &Request::parse("task fix run_task").unwrap(),
        &[PathBuf::from("lib.py")],
        &CancellationToken::new(),
    )
    .unwrap();
    assert_eq!(excluded.hits.len(), 1);
    assert!(!serde_json::to_string(&excluded).unwrap().contains("lib.py"));
    assert!(f.run("search nonexistentIdentifierXYZ").hits.is_empty());
}

#[tokio::test]
async fn search_and_imports_refresh_an_existing_index_and_honor_size_policy() {
    let mut f = Fixture::new();
    f.write("src/main.rs", "mod sales;\nfn main(){sales::submit();}");
    f.write("src/sales.rs", "pub fn submit(){}");
    f.run("build");
    let tool = SearchTool::new(Arc::new(f.env.clone()));
    let answer = tool
        .execute(json!({"mode":"flow","query":"main"}))
        .await
        .unwrap();
    assert!(answer.content.contains("submit"));
    f.write("src/sales.rs", "pub fn invoice(){}");
    let result = tool.execute(json!({"query":"invoice"})).await.unwrap();
    assert!(result.content.contains("fn invoice"));
    assert_eq!(f.run("refresh").stats.parsed, 0);
    let imports = ImportsTool::new(Arc::new(f.env.clone()));
    assert!(
        imports
            .execute(json!({"target":"sales"}))
            .await
            .unwrap()
            .content
            .contains("main.rs")
    );
    f.env.max_file_size = 1;
    assert_eq!(f.run("build").stats.files, 0);
    assert_eq!(f.run("build").stats.skipped, 2);
}

#[cfg(unix)]
#[test]
fn ignores_links_binary_and_outside_paths_and_never_overwrites_an_index_link() {
    let f = Fixture::new();
    f.write("good.rs", "fn valid_code(){}");
    f.write("binary.rs", "fn binary(){}\0");
    let private = f._temp.path().join("private.rs");
    fs::write(&private, "fn private_marker(){}").unwrap();
    std::os::unix::fs::symlink(&private, f.env.workdir.join("outside.rs")).unwrap();
    std::os::unix::fs::symlink(
        f.env.workdir.join("good.rs"),
        f.env.workdir.join("inside.rs"),
    )
    .unwrap();
    assert_eq!(f.run("build").stats.files, 1);
    assert!(
        !fs::read_to_string(f.file())
            .unwrap()
            .contains("private_marker")
    );
    let cache = f.file();
    fs::rename(&cache, f.dir.join("old")).unwrap();
    std::os::unix::fs::symlink(&private, &cache).unwrap();
    assert!(
        Knowledge::query(
            &f.env,
            &Request::parse("rebuild").unwrap(),
            &[],
            &CancellationToken::new()
        )
        .is_err()
    );
    assert_eq!(
        fs::read_to_string(private).unwrap(),
        "fn private_marker(){}"
    );
}

#[test]
fn business_labels_resolve_only_unique_visible_entries_and_refresh_without_reparsing() {
    let f = Fixture::new();
    f.write(
        "app/checkout.ts",
        "import { debit } from '../db/ledger';\nexport function submit(){debit()}",
    );
    f.write("db/ledger.ts", "export function debit(){}");
    f.write(
        ".baiji/flows.json",
        r#"{"订单结算":"app/checkout.ts#submit","missing":"../secret.rs#read"}"#,
    );
    let report = f.run("build");
    assert_eq!(report.stats.flow_warnings, 1);
    assert_eq!(
        report.overview.unwrap().entries["订单结算"].symbol,
        "submit"
    );
    let hits = f.run("task 修复订单结算异常").hits;
    assert_eq!(
        hits.iter().map(|h| &*h.anchor.symbol).collect::<Vec<_>>(),
        ["submit", "debit"]
    );
    assert_eq!(f.run("flow 订单结算").flows[0].len(), 2);
    let saved = fs::read_to_string(f.file()).unwrap();
    assert!(saved.contains("订单结算") && !saved.contains("secret.rs"));
    f.write(".baiji/flows.json", r#"{"扣款":"db/ledger.ts#debit"}"#);
    let again = f.run("overview");
    assert_eq!((again.stats.parsed, again.stats.reused), (0, 2));
    let saved = fs::read_to_string(f.file()).unwrap();
    assert!(saved.contains("扣款") && !saved.contains("订单结算"));
    f.write(".ignore", "db/\n");
    let newest = f.run("overview");
    assert_eq!(newest.stats.flow_warnings, 1);
    assert!(newest.overview.unwrap().entries.is_empty());
    f.write(".baiji/flows.json", "invalid");
    assert_eq!(f.run("overview").stats.flow_warnings, 1);
}

#[test]
fn same_name_projects_are_isolated_and_query_text_is_not_cached() {
    let f = Fixture::new();
    f.write("alpha.rs", "fn authorise(){}");
    f.run("build");
    let root = f._temp.path().join("other/workspace");
    fs::create_dir_all(&root).unwrap();
    fs::write(root.join("beta.rs"), "fn dispatch(){}").unwrap();
    let env = ExecutionEnv::new(root).with_index_dir(f.dir.clone());
    let run = |query: &str| {
        Knowledge::query(
            &env,
            &Request::parse(query).unwrap(),
            &[],
            &CancellationToken::new(),
        )
        .unwrap()
    };
    assert!(!run("status").stats.persisted);
    assert_eq!(run("build").stats.added, 1);
    assert!(run("search authorise").hits.is_empty());
    assert!(f.run("task dispatch PRIVATE-TASK").hits.is_empty());
    for entry in fs::read_dir(&f.dir).unwrap().flatten() {
        assert!(
            !fs::read_to_string(entry.path())
                .unwrap()
                .contains("PRIVATE-TASK")
        );
    }
}

#[test]
fn commonjs_aliases_and_reexports_preserve_one_import_target() {
    use crate::{index::extract_imports, signatures::Lang};
    let js = "const library = require('./library'); // local only\nexport { execute } from './runner';\nimport { foo } from './beta'; const secret = 'BODY-CANARY';\n";
    assert_eq!(
        extract_imports(js, Some(Lang::JavaScript)),
        ["./library", "./runner", "./beta"]
    );
    assert_eq!(
        extract_imports("import a as x, b as y # comment", Some(Lang::Python)),
        ["a", "b"]
    );
    let f = Fixture::new();
    f.write(
        "src/main.cjs",
        "const lib = require('./lib');\nfunction submit(){lib.issue();}",
    );
    f.write("src/lib.cjs", "function issue(){}");
    assert_eq!(f.run("flow submit").flows[0][1].symbol, "issue");
}

#[test]
fn hidden_files_invalidated_anchors_and_file_caps_stay_local() {
    let f = Fixture::new();
    f.write("app.go", "package app\nfunc ServeOrder(){ SaveOrder() }\n");
    f.write("db.go", "package app\nfunc SaveOrder(){}\n");
    assert_eq!(f.run("flow ServeOrder").flows[0][1].symbol, "SaveOrder");
    let many = (0..510)
        .map(|i| format!("fn function_{i}(){{}}\n"))
        .collect::<String>();
    f.write("many.rs", &many);
    assert!(f.run("build").stats.truncated);
    assert!(f.run("search missing.rs#L100").hits.is_empty());
    f.write("many.rs", "fn one(){}");
    assert!(!f.run("refresh").stats.truncated);
}

#[test]
fn task_ranking_reserves_space_for_a_calling_test_and_a_real_caller() {
    let f = Fixture::new();
    f.write("lib.py", "def calculate_total(n):\n    return n * 2\n");
    for i in 0..10 {
        f.write(&format!("a{i}.py"), &format!("from lib import calculate_total\ndef handler{i}():\n    return calculate_total({i})\n"));
    }
    f.write(
        "tests/checkout.py",
        "from lib import calculate_total\ndef test_amount():\n    assert calculate_total(2) == 4\n",
    );
    let report = f.run("task calculate_total");
    assert_eq!(report.hits[0].anchor.path, "lib.py");
    assert!(
        report
            .hits
            .iter()
            .any(|hit| hit.anchor.path == "tests/checkout.py")
    );
    assert!(
        report
            .hits
            .iter()
            .any(|hit| hit.anchor.symbol.starts_with("handler"))
    );
    assert_eq!(report.hits.len(), 8);
}

#[tokio::test]
async fn impact_discovers_reverse_chains_without_following_an_unrelated_symbol() {
    let f = Fixture::new();
    f.write(
        "base.py",
        "def compute(value):\n    return value\n\ndef other():\n    return 0\n",
    );
    f.write(
        "api.py",
        "from base import compute\ndef quote():\n    return compute(1)\n",
    );
    f.write(
        "unrelated.py",
        "from base import other\ndef separate():\n    return other()\n",
    );
    f.write(
        "tests/test_api.py",
        "from api import quote\ndef test_quote():\n    assert quote() == 1\n",
    );
    assert!(
        f.run("task compute")
            .hits
            .iter()
            .any(|h| h.anchor.path == "tests/test_api.py")
    );
    let result = f.run("impact compute");
    let impact = result.impact.as_ref().unwrap();
    assert_eq!((impact.direct, impact.indirect), (1, 1));
    assert_eq!(impact.tests, ["tests/test_api.py"]);
    let path = &impact.affected[1].via;
    assert_eq!(path.len(), 2);
    assert_eq!(path[0].to.symbol, "quote");
    assert_eq!(path[1].to.symbol, "compute");
    assert_eq!(path[0].line, 3);
    let file = f.run("impact base.py");
    assert_eq!(file.impact.unwrap().direct, 2);
    f.write("second.py", "def compute(value):\n    return value + 1\n");
    let ambiguous = f.run("impact compute").impact.unwrap();
    assert!(ambiguous.ambiguous && ambiguous.affected.is_empty());
    assert_eq!(f.run("impact base.py#L1").impact.unwrap().indirect, 1);
    let no_test = Knowledge::query(
        &f.env,
        &Request::parse("impact base.py#compute").unwrap(),
        &[PathBuf::from("tests")],
        &CancellationToken::new(),
    )
    .unwrap();
    assert!(no_test.impact.unwrap().tests.is_empty());
    let tool = ImportsTool::new(Arc::new(f.env));
    let out = tool
        .execute(json!({"direction":"impact","target":"base.py#compute"}))
        .await
        .unwrap();
    assert!(!out.is_error && out.content.contains("tests/test_api.py"));
}

#[test]
fn impact_bounds_cycles_and_deduplicates_multiple_changed_roots() {
    let f = Fixture::new();
    for i in 0..7 {
        let previous = (i + 6) % 7;
        f.write(
            &format!("file{i}.py"),
            &format!("from file{previous} import f{previous}\ndef f{i}():\n    f{previous}()\n"),
        );
    }
    let one = f.run("impact file0.py");
    assert!(one.more);
    let chain = one.impact.unwrap();
    assert_eq!(chain.affected.len(), 4);
    assert_eq!(chain.affected.last().unwrap().depth, 4);
    let many = Knowledge::query_with_changes(
        &f.env,
        &Request::parse("impact").unwrap(),
        &[],
        &CancellationToken::new(),
        &[
            "file0.py".into(),
            "file0.py".into(),
            "file4.py".into(),
            "deleted.py".into(),
        ],
    )
    .unwrap();
    let impact = many.impact.unwrap();
    assert_eq!(
        (impact.targets, impact.unmatched, impact.affected.len()),
        (2, 1, 5)
    );
    assert_eq!(impact.direct, 2);
    assert!(!many.more);
}

#[test]
fn impact_follows_conventional_workspace_crate_names_and_scopes_local_modules() {
    let f = Fixture::new();
    f.write(
        "crates/tax-core/src/lib.rs",
        "pub fn tax(n: i32) -> i32 {n}\n",
    );
    f.write(
        "crates/web/src/lib.rs",
        "use tax_core::tax;\npub fn quote() -> i32 { tax(2) }\n",
    );
    f.write(
        "crates/server/src/lib.rs",
        "use web::quote;\npub fn run() -> i32 { quote() }\n",
    );
    let impact = f.run("impact tax").impact.unwrap();
    assert_eq!((impact.direct, impact.indirect), (1, 1));
    assert!(impact.modules.contains("crates/server"));
    f.write(
        "crates/foreign/src/private.rs",
        "pub fn private_data() {}\n",
    );
    f.write(
        "crates/web/src/other.rs",
        "use crate::private::private_data;\npub fn nothing() {private_data()}\n",
    );
    assert!(
        f.run("impact private_data")
            .impact
            .unwrap()
            .affected
            .is_empty()
    );
}

#[test]
fn scoped_indexes_are_order_independent_incremental_and_respect_workspace_ignores() {
    let f = Fixture::new();
    f.write("lib/billing.py", "def price():\n    return 1\n");
    f.write("lib/nested/item.py", "x = 1\n");
    f.write("other/billing.py", "def price():\n    return 2\n");
    f.write(
        "api/consumer.py",
        "from lib.billing import price\ndef quote():\n    return price()\n",
    );
    f.write(".ignore", "private\n");
    f.write("private/secret.py", "def leak(): pass\n");
    f.write("target/no.py", "def leak(): pass\n");
    assert_eq!(f.run("build").stats.files, 4);
    let scoped = f.run("build in:lib/nested in:api in:lib/ in:lib");
    assert_eq!(scoped.stats.parsed, 3);
    assert_eq!(
        scoped.scopes,
        vec![PathBuf::from("api"), PathBuf::from("lib")]
    );
    let q = f.run("impact in:lib in:api price");
    assert_eq!(q.stats.reused, 3);
    assert_eq!(q.impact.unwrap().direct, 1);
    f.write("lib/billing.py", "def price():\n    return 9\n");
    let warm = f.run("task in:api in:lib lib/billing.py#price");
    assert_eq!((warm.stats.changed, warm.stats.reused), (1, 2));
    assert_eq!(warm.hits[0].anchor.symbol, "price");
    assert!(f.run("task in:lib other/billing.py#price").hits.is_empty());
    assert_eq!(f.run("status").stats.files, 4);
    assert_eq!(f.run("status in:lib in:api").stats.files, 3);
    assert_eq!(f.run("overview in:private in:target").stats.files, 0);
    for invalid in [
        "build in:",
        "search in:../foo x",
        "task in:/tmp x",
        "build in:.git",
        "build in:lib/**",
        "build in:lib\\name",
        "build in:a in:b in:c in:d in:e in:f in:g in:h in:i",
    ] {
        assert!(Request::parse(invalid).is_err(), "{invalid}");
    }
}

#[tokio::test]
async fn migration_distinguishes_real_legacy_consumers_and_unrelated_names() {
    let f = Fixture::new();
    f.write("billing.py", "def rate(n):\n    return n\n");
    f.write(
        "api.py",
        "from billing import rate\ndef charge():\n    return rate(3)\n",
    );
    f.write(
        "tests/test_api.py",
        "from api import charge\ndef test_total():\n    assert charge()==3\n",
    );
    f.write("other.py", "def rate(n):\n    return n-1\n");
    f.write(
        "outsider.py",
        "from other import rate\ndef unrelated():\n    return rate(5)\n",
    );
    let query = "migration billing.py#rate quote";
    let before = f.run(query).migration.unwrap();
    assert_eq!(before.status, "replacement_missing");
    assert_eq!(before.old_users, 1);
    f.write("billing.py", "def quote(n):\n    return n\n");
    let missing = f.run(query);
    assert_eq!(
        missing.migration.as_ref().unwrap().status,
        "stale_candidates"
    );
    assert_eq!(missing.hits.len(), 2);
    assert_eq!(missing.hits[1].anchor.path, "api.py");
    assert_eq!(missing.hits[1].anchor.start, 3);
    assert_eq!(missing.migration.unwrap().tests, ["tests/test_api.py"]);
    assert_eq!(f.run("impact rate").hits[0].anchor.path, "other.py");
    f.write(
        "api.py",
        "from billing import quote\ndef charge():\n    return quote(3)\n",
    );
    let after = f.run(query).migration.unwrap();
    assert_eq!((after.old_users, after.new_users), (0, 1));
    assert_eq!(after.status, "no_known_old_users");
    assert_eq!(
        f.run(&format!("{query} keep")).migration.unwrap().status,
        "compatibility_missing"
    );
    f.write(
        "billing.py",
        "def rate(n):\n    return quote(n)\ndef quote(n):\n    return n\n",
    );
    let tool = ImportsTool::new(Arc::new(f.env.clone()));
    let result = tool
        .execute(json!({"direction":"migration","target":"billing.py#rate quote keep"}))
        .await
        .unwrap();
    assert!(result.content.contains("review_compatibility") && !result.is_error);
    f.write(
        "billing.py",
        "def rate(): pass\ndef rate(): pass\ndef quote(): pass\n",
    );
    assert_eq!(f.run(query).migration.unwrap().status, "ambiguous");
    for invalid in [
        "migration rate fee",
        "migration ../a#rate fee",
        "migration a#x x",
        "migration a#x y bad",
    ] {
        assert!(Request::parse(invalid).is_err());
    }
}

#[test]
fn two_task_anchors_share_a_bounded_budget_with_both_test_routes() {
    let f = Fixture::new();
    for (module, symbol) in [("tariff", "shipment_cost"), ("windows", "within_slot")] {
        f.write(
            &format!("domain/{module}.py"),
            &format!("def {symbol}(n):\n    return n\n"),
        );
        f.write(&format!("api/{module}.py"),&format!("from domain.{module} import {symbol}\ndef apply_{module}(n):\n    return {symbol}(n)\n"));
        f.write(&format!("tests/test_{module}.py"),&format!("from api.{module} import apply_{module}\ndef test_{module}():\n    assert apply_{module}(1)\n"));
    }
    for i in 0..20 {
        f.write(
            &format!("noise/r{i}.py"),
            &format!("def shipment_cost_{i}(n):\n    return n\n"),
        );
    }
    f.write(
        ".baiji/flows.json",
        r#"{"运费":"domain/tariff.py#shipment_cost","预约":"domain/windows.py#within_slot"}"#,
    );
    for query in [
        "task 调整运费和预约规则",
        "task change shipment_cost and within_slot",
        "task domain/tariff.py#shipment_cost domain/windows.py#within_slot",
    ] {
        let report = f.run(query);
        let paths: Vec<_> = report.hits.iter().map(|h| h.anchor.path.as_str()).collect();
        assert!(paths.len() <= 8);
        assert!(!paths.iter().any(|p| p.starts_with("noise/")), "{paths:?}");
        for file in [
            "domain/tariff.py",
            "domain/windows.py",
            "api/tariff.py",
            "api/windows.py",
            "tests/test_tariff.py",
            "tests/test_windows.py",
        ] {
            assert!(paths.contains(&file), "{query} {file} {paths:?}");
        }
        assert!(
            report
                .links
                .iter()
                .any(|l| l.from.path == "api/windows.py" && l.to.path == "domain/windows.py")
        );
    }
    let scoped = f.run("task in:api in:domain shipment_cost within_slot");
    assert!(
        !scoped
            .hits
            .iter()
            .any(|h| h.anchor.path.starts_with("tests/"))
    );
}

#[test]
fn task_names_are_disambiguated_by_module_but_equal_scores_do_not_claim_a_route() {
    let f = Fixture::new();
    f.write("archive/fee.py", "def charge(n):\n    return n\n");
    f.write("billing/fee.py", "def charge(n):\n    return n\n");
    f.write(
        "service.py",
        "from billing.fee import charge\ndef handle(n):\n    return charge(n)\n",
    );
    let ambiguous = f.run("task charge");
    assert!(ambiguous.links.is_empty());
    assert!(
        ambiguous
            .hits
            .iter()
            .take(2)
            .all(|h| h.reason == "candidate")
    );
    let report = f.run("task fix billing charge");
    assert_eq!(report.hits[0].anchor.path, "billing/fee.py");
    assert!(
        !report
            .hits
            .iter()
            .any(|h| h.anchor.path == "archive/fee.py")
    );
    assert!(report.hits.iter().any(|h| h.anchor.path == "service.py"));
    assert!(
        f.run("task in:archive billing/fee.py#charge")
            .hits
            .is_empty()
    );
}

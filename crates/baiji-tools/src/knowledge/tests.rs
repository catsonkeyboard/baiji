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
    assert!(!transient.stats.persisted && !transient.hits.is_empty());
    assert_eq!(fs::read(f.file()).unwrap(), bytes);
    drop(file);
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

//! search 工具：BM25 符号检索（混合检索的轻量实现）
//!
//! 不需要精确正则时用关键词找相关符号：对项目符号表做 BM25 排序
//! （标识符按 snake_case/camelCase 切词），返回 `file:L 起-止` 锚点
//! 与声明行——直接衔接 read 的 offset/limit 精读（JIT disclosure 入口）。
//! 文件名也参与索引（文件级文档），实现「符号 + 文件」混合召回。

use anyhow::Result;
use async_trait::async_trait;
use baiji_agent::{AgentTool, ToolOutput};
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use crate::env::ExecutionEnv;
use crate::index::{CodeIndex, FileEntry};
use crate::signatures::Symbol;

/// 返回结果数上限
const MAX_RESULTS: usize = 20;

pub struct SearchTool {
    env: Arc<ExecutionEnv>,
    cache: Arc<SearchCache>,
}

impl SearchTool {
    pub fn new(env: Arc<ExecutionEnv>) -> Self {
        Self::with_cache(env, Arc::default())
    }

    pub fn with_cache(env: Arc<ExecutionEnv>, cache: Arc<SearchCache>) -> Self {
        Self { env, cache }
    }
}

/// 只保留最近一次可见目录的快照。复用前逐文件检查本次访问资格和版本。
#[derive(Default)]
pub struct SearchCache {
    files: Mutex<HashMap<PathBuf, Arc<IndexedFile>>>,
}

struct IndexedFile {
    entry: Arc<FileEntry>,
    docs: OnceLock<FileDocs>,
}

impl SearchCache {
    fn refresh(&self, entries: Vec<Arc<FileEntry>>) -> Vec<Arc<IndexedFile>> {
        let mut previous = self.files.lock().unwrap();
        let mut next = HashMap::with_capacity(entries.len());
        let mut ordered = Vec::with_capacity(entries.len());
        for entry in entries {
            let file = previous
                .remove(&entry.path)
                .filter(|file| {
                    Arc::ptr_eq(&file.entry, &entry)
                        || (file.entry.symbols == entry.symbols
                            && file.entry.imports == entry.imports)
                })
                .unwrap_or_else(|| {
                    Arc::new(IndexedFile {
                        entry,
                        docs: OnceLock::new(),
                    })
                });
            next.insert(file.entry.path.clone(), file.clone());
            ordered.push(file);
        }
        // 旧快照可能包含很多分词结果，在释放互斥锁之后析构。
        let stale = std::mem::replace(&mut *previous, next);
        drop(previous);
        drop(stale);
        ordered
    }
}

struct Doc {
    id: usize,
    anchor: String,
    text: String,
    len: usize,
}

#[derive(Default)]
struct FileDocs {
    docs: Vec<Doc>,
    tokens: usize,
    // 词 → 包含该词的文档下标与词频，同一文档只有一项。
    postings: HashMap<String, Vec<(usize, usize)>>,
}

impl FileDocs {
    fn push(&mut self, anchor: String, text: String, tokens: Vec<String>) {
        let id = self.docs.len();
        self.tokens += tokens.len();
        self.docs.push(Doc {
            id,
            anchor,
            text,
            len: tokens.len(),
        });
        for token in tokens {
            let hits = self.postings.entry(token).or_default();
            match hits.last_mut() {
                Some((last, count)) if *last == id => *count += 1,
                _ => hits.push((id, 1)),
            }
        }
    }

    fn build(entry: &FileEntry) -> Self {
        let mut file = Self::default();
        let path = entry.path.display().to_string();
        for symbol in &entry.symbols {
            let mut tokens = tokenize(&symbol.name);
            tokens.extend(tokenize(&symbol.kind));
            tokens.extend(tokenize(&symbol.signature));
            file.push(
                format!("{path}:L{}-{}", symbol.line_start, symbol.line_end),
                symbol_display(symbol),
                tokens,
            );
        }
        let name = entry.path.file_name().unwrap_or_default().to_string_lossy();
        file.push(path.clone(), format!("(file) {path}"), tokenize(&name));
        file
    }
}

/// 标识符切词：camelCase / PascalCase / snake_case / kebab-case 拆分 + 小写化，
/// 支持缩写词边界（HTTPServer → http + server）
pub(crate) fn tokenize(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut prev_lower = false;

    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            if ch.is_ascii_uppercase() && prev_lower && !current.is_empty() {
                // camelCase 边界：lower → Upper
                tokens.push(current.to_ascii_lowercase());
                current = String::new();
            } else if ch.is_ascii_lowercase()
                && current.len() >= 2
                && current
                    .chars()
                    .last()
                    .is_some_and(|c| c.is_ascii_uppercase())
                && current[..current.chars().count() - 1]
                    .chars()
                    .all(|c| c.is_ascii_uppercase())
            {
                // 缩写词边界：HTTP + Server（末位大写归属新词）
                let chars: Vec<char> = current.chars().collect();
                let (head, tail) = chars.split_at(chars.len() - 1);
                tokens.push(head.iter().collect::<String>().to_ascii_lowercase());
                current = tail.iter().collect();
            }
            current.push(ch);
            prev_lower = ch.is_ascii_lowercase() || ch.is_ascii_digit();
        } else {
            if !current.is_empty() {
                tokens.push(current.to_ascii_lowercase());
                current = String::new();
            }
            prev_lower = false;
        }
    }
    if !current.is_empty() {
        tokens.push(current.to_ascii_lowercase());
    }
    tokens
}

/// 只为查询词合并各文件的文档频率。仍按整个可见目录计算 IDF 和平均长度。
fn bm25_rank<'a>(query: &[String], files: &[&'a FileDocs], top_k: usize) -> Vec<(f64, &'a Doc)> {
    let n = files.iter().map(|f| f.docs.len()).sum::<usize>() as f64;
    let total = files.iter().map(|f| f.tokens).sum::<usize>();
    if total == 0 || top_k == 0 {
        return Vec::new();
    }
    let avgdl = total as f64 / n;
    let terms: Vec<_> = query
        .iter()
        .filter_map(|q| {
            let df = files
                .iter()
                .filter_map(|f| f.postings.get(q))
                .map(Vec::len)
                .sum::<usize>() as f64;
            (df > 0.0).then(|| (q, ((n - df + 0.5) / (df + 0.5) + 1.0).ln()))
        })
        .collect();
    let mut scored = Vec::new();
    let mut scores = Vec::new();
    for file in files {
        scores.clear();
        scores.resize(file.docs.len(), 0.0);
        for &(q, idf) in &terms {
            if let Some(hits) = file.postings.get(q) {
                for &(id, frequency) in hits {
                    let tf = frequency as f64;
                    let dl = file.docs[id].len as f64;
                    scores[id] += idf * (tf * 2.2) / (tf + 1.2 * (0.25 + 0.75 * dl / avgdl));
                }
            }
        }
        scored.extend(
            scores
                .iter()
                .copied()
                .zip(&file.docs)
                .filter(|(score, _)| *score > 0.0),
        );
    }
    // 稳定排序保留同分时的目录遍历顺序。
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    scored.truncate(top_k);
    scored
}

/// Rank structural names without indexing source text or prompt content.
pub(crate) fn rank_names<'a>(
    query: &str,
    names: impl Iterator<Item = &'a str>,
    limit: usize,
) -> Vec<(usize, f64)> {
    let mut terms = tokenize(query);
    terms.truncate(64);
    if terms.is_empty() {
        return vec![];
    }
    let mut docs = FileDocs::default();
    for name in names {
        docs.push(String::new(), String::new(), tokenize(name));
    }
    bm25_rank(&terms, &[&docs], limit)
        .into_iter()
        .map(|(score, doc)| (doc.id, score))
        .collect()
}

fn symbol_display(symbol: &Symbol) -> String {
    if symbol.name.is_empty() {
        symbol.signature.clone()
    } else {
        format!("{} {} — {}", symbol.kind, symbol.name, symbol.signature)
    }
}

#[async_trait]
impl AgentTool for SearchTool {
    fn name(&self) -> &str {
        "search"
    }

    /// 目录快照只读，文件分词结果通过 OnceLock 共享，可同轮并发。
    fn parallel(&self) -> bool {
        true
    }

    fn concise_description(&self) -> Option<&str> {
        Some(
            "Static symbol search (default symbols, limit 20). Use mode=task with exact identifiers or path#symbol roots to locate implementations, callers and tests. related=edges, flow=calls, overview=architecture. Scope task/related/flow with in:relative/dir. Read relevant spans together.",
        )
    }

    fn description(&self) -> &str {
        "Keyword search over the project's symbol index (BM25-ranked, no exact regex needed). \
         Returns symbol anchors like 'src/foo.rs:L12-40' with the declaration line — \
         read the spans with offset/limit. Use grep for exact pattern matching; \
         use this to find relevant code by keywords. At the project root mode=related shows incoming and outgoing edges, mode=flow traces possible calls, mode=task recommends implementations, callers and tests for up to three roots. Include exact identifiers and module terms or several path#symbol anchors, and mode=overview shows architecture. Prefix related/flow/task queries with in:relative/dir (up to eight) for large workspaces. These are static hints."
    }

    fn parameters(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "mode":{"type":"string","enum":["symbols","related","flow","task","overview"]},
                "query": {"type": "string", "description": "Space-separated keywords (identifiers are split on camelCase/snake_case)"},
                "path": {"type": "string", "description": "Directory to index (default '.')"},
                "limit": {"type": "integer", "description": "Max results (default 20)"}
            },
            "required": ["query"]
        })
    }

    async fn execute(&self, args: Value) -> Result<ToolOutput> {
        let Some(query) = args["query"].as_str() else {
            return Ok(ToolOutput::err("[Error] missing required argument 'query'"));
        };
        let path = args["path"].as_str().unwrap_or(".");
        let limit = args["limit"].as_u64().unwrap_or(MAX_RESULTS as u64) as usize;

        let root = match self.env.resolve_path(path) {
            Ok(p) => p,
            Err(e) => return Ok(ToolOutput::policy_denied(format!("[Policy denied] {e}"))),
        };

        let env = self.env.clone();
        if let Some(mode) = args["mode"].as_str().filter(|m| *m != "symbols") {
            use crate::knowledge::{Action, Knowledge, Request};
            let Some(action @ (Action::Related | Action::Flow | Action::Task | Action::Overview)) =
                Action::parse(mode)
            else {
                return Ok(ToolOutput::err("invalid search mode"));
            };
            if root.canonicalize().ok() != env.workdir.canonicalize().ok() {
                return Ok(ToolOutput::err("use project root for relationship queries"));
            }
            let Ok(request) = Request::new(action, if action.query() { query } else { "" }) else {
                return Ok(ToolOutput::err("invalid query"));
            };
            let cancel = tokio_util::sync::CancellationToken::new();
            let _guard = cancel.clone().drop_guard();
            return Ok(
                match tokio::task::spawn_blocking(move || {
                    Knowledge::query(&env, &request, &[], &cancel)
                })
                .await
                {
                    Ok(Ok(report)) => ToolOutput::ok(self.env.truncate_output(&report.render())),
                    _ => ToolOutput::err("project index unavailable"),
                },
            );
        }
        let cache = self.cache.clone();
        let query_text = query.to_string();
        let (lines, matched, total_symbols, truncated) = tokio::task::spawn_blocking(move || {
            let index = CodeIndex::snapshot(&root, &env);
            let total_symbols = index.entries.iter().map(|e| e.symbols.len()).sum::<usize>();
            let files = cache.refresh(index.entries);
            let docs: Vec<_> = files
                .iter()
                .map(|file| file.docs.get_or_init(|| FileDocs::build(&file.entry)))
                .collect();
            let query_tokens = tokenize(&query_text);
            let ranked = bm25_rank(&query_tokens, &docs, limit.min(MAX_RESULTS));
            let lines: Vec<String> = ranked
                .iter()
                .map(|(score, doc)| format!("{:.2}  {}  {}", score, doc.anchor, doc.text))
                .collect();
            (lines, ranked.len(), total_symbols, index.truncated)
        })
        .await
        .map_err(|e| anyhow::anyhow!("search task failed: {e}"))?;

        let partial = if truncated {
            " — INDEX INCOMPLETE: safety limit reached, narrow 'path'"
        } else {
            ""
        };
        if lines.is_empty() {
            return Ok(ToolOutput::ok(format!(
                "No symbols matched '{query}' ({total_symbols} symbols indexed{partial}). Try different keywords or grep."
            )));
        }
        let header = format!(
            "== {matched} matches for '{query}' ({total_symbols} symbols indexed{partial}) =="
        );
        Ok(ToolOutput::ok(
            self.env.truncate_output(
                &std::iter::once(header)
                    .chain(lines)
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_tokenize_identifier_splitting() {
        assert_eq!(tokenize("AgentRuntime"), vec!["agent", "runtime"]);
        assert_eq!(tokenize("chat_stream"), vec!["chat", "stream"]);
        assert_eq!(tokenize("HTTPServer2"), vec!["http", "server2"]);
        assert_eq!(tokenize("a-b c.d"), vec!["a", "b", "c", "d"]);
    }

    #[test]
    fn test_bm25_ranks_relevant_doc_first() {
        let mut file = FileDocs::default();
        file.push(
            "a.rs:L1-10".into(),
            "fn parse_config".into(),
            tokenize("fn parse_config Config parse json parser"),
        );
        file.push(
            "b.rs:L1-5".into(),
            "fn unrelated".into(),
            tokenize("fn unrelated totally different topic widgets"),
        );
        file.push(
            "c.rs:L1-8".into(),
            "struct Config".into(),
            tokenize("struct Config settings app"),
        );
        let docs = [&file];
        let query = tokenize("parse config");
        let ranked = bm25_rank(&query, &docs, 10);
        assert!(!ranked.is_empty());
        // 同时命中 parse + config 的文档排最前
        assert_eq!(ranked[0].1.anchor, "a.rs:L1-10");
        // 无关文档被过滤
        assert!(ranked.iter().all(|(_, d)| d.anchor != "b.rs:L1-5"));
        // 分数降序
        assert!(ranked[0].0 >= ranked[1].0);
    }

    #[tokio::test]
    async fn cached_docs_track_edits_new_files_ignores_and_deletions() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.rs");
        let b = dir.path().join("b.rs");
        std::fs::write(&a, "pub fn original() {}").unwrap();
        std::fs::write(&b, "pub fn stable() {}").unwrap();
        let tool = SearchTool::new(Arc::new(ExecutionEnv::new(dir.path())));
        let query =
            || tool.execute(serde_json::json!({"query":"original stable replacement added"}));
        let first = query().await.unwrap().content;
        let cached = |path: &PathBuf| tool.cache.files.lock().unwrap()[path].clone();
        let first_a = cached(&a);
        let first_b = cached(&b);
        let fresh_tool =
            SearchTool::with_cache(Arc::new(ExecutionEnv::new(dir.path())), tool.cache.clone());
        let again = fresh_tool
            .execute(serde_json::json!({"query":"original stable replacement added"}))
            .await
            .unwrap();
        assert_eq!(first, again.content);
        assert_eq!(first, query().await.unwrap().content);
        assert!(Arc::ptr_eq(&first_a, &cached(&a)));
        assert!(Arc::ptr_eq(&first_b, &cached(&b)));
        std::fs::write(&a, "pub fn replacement() {}").unwrap();
        std::fs::write(dir.path().join("c.rs"), "pub fn added() {}").unwrap();
        let edited = query().await.unwrap().content;
        assert!(edited.contains("fn replacement") && edited.contains("fn added"));
        assert!(!edited.contains("fn original"));
        assert!(!Arc::ptr_eq(&first_a, &cached(&a)));
        assert!(Arc::ptr_eq(&first_b, &cached(&b)));
        std::fs::write(dir.path().join(".ignore"), "b.rs\n").unwrap();
        std::fs::rename(&a, dir.path().join("a.disabled")).unwrap();
        let updated = query().await.unwrap().content;
        assert!(!updated.contains("fn replacement") && !updated.contains("fn stable"));
        assert!(updated.contains("fn added"));
        assert_eq!(tool.cache.files.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn shared_cache_rechecks_each_run_file_size_policy() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("module.rs");
        std::fs::write(&path, "pub fn visible() {}").unwrap();
        let shared = Arc::new(SearchCache::default());
        let normal =
            SearchTool::with_cache(Arc::new(ExecutionEnv::new(dir.path())), shared.clone());
        let mut limited = ExecutionEnv::new(dir.path());
        limited.max_file_size = 5;
        let limited = SearchTool::with_cache(Arc::new(limited), shared);
        let query = serde_json::json!({"query": "visible"});
        assert!(
            normal
                .execute(query.clone())
                .await
                .unwrap()
                .content
                .contains("fn visible")
        );
        assert!(
            limited
                .execute(query)
                .await
                .unwrap()
                .content
                .contains("No symbols matched")
        );
    }

    #[test]
    fn bm25_repeated_terms_and_ties_follow_file_order() {
        let mut a = FileDocs::default();
        let mut b = FileDocs::default();
        a.push("a".into(), "alpha".into(), tokenize("alpha alpha"));
        b.push("b".into(), "alpha".into(), tokenize("alpha alpha"));
        let results = bm25_rank(&tokenize("alpha alpha"), &[&a, &b], 2);
        assert_eq!(results[0].1.anchor, "a");
        assert_eq!(results[1].1.anchor, "b");
        let expected = 2.0 * 1.2_f64.ln() * 4.4 / 3.2;
        assert!((results[0].0 - expected).abs() < 1e-12);
    }

    #[tokio::test]
    async fn test_search_tool_end_to_end() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/parser.rs"),
            "pub fn parse_config(raw: &str) -> Config {\n    todo!()\n}\n\npub struct Config { x: u32 }\n",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("src/widgets.rs"),
            "pub fn render_button() {}\npub fn render_slider() {}\n",
        )
        .unwrap();

        let tool = SearchTool::new(Arc::new(ExecutionEnv::new(dir.path())));

        let out = tool
            .execute(serde_json::json!({"query": "parse config"}))
            .await
            .unwrap();
        assert!(!out.is_error, "{}", out.content);
        assert!(out.content.contains("parse_config"), "{}", out.content);
        assert!(out.content.contains("parser.rs:L1-3"), "{}", out.content);
        assert!(!out.content.contains("render_button"));

        // 无命中
        let out = tool
            .execute(serde_json::json!({"query": "zzz_nonexistent"}))
            .await
            .unwrap();
        assert!(out.content.contains("No symbols matched"));
    }
}

//! One inclusive range in the exact snapshot checked by Snapshot::read.
use super::{Applied, EditIssue, ToolOutput};
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Range {
    start: usize,
    end: usize,
    lines: Vec<String>,
}

fn invalid(message: &str) -> ToolOutput {
    ToolOutput::err(format!("[Error] {message} No change applied."))
        .with_issue(EditIssue::Arguments)
}

pub(super) fn replace(original: &str, args: &Value) -> Result<Applied, ToolOutput> {
    if ["old_string", "new_string", "replace_all", "edits"]
        .iter()
        .any(|k| args.get(k).is_some())
    {
        return Err(invalid(
            "Use line_range alone with path and expected_revision.",
        ));
    }
    let Range { start, end, lines } = serde_json::from_value(args["line_range"].clone())
        .map_err(|_| invalid("line_range requires start, end and a lines array."))?;
    if start == 0 || end < start || lines.iter().any(|s| s.contains(['\r', '\n', '\0'])) {
        return Err(invalid(
            "Use inclusive 1-based lines and one string per replacement line without line breaks.",
        ));
    }

    let mut rows = original.split_inclusive('\n');
    let mut offset = 0;
    let mut newline = "\n";
    let mut first = 0;
    let mut terminated = false;
    for n in 1..=end {
        let row = rows.next().ok_or_else(|| {
            invalid("Range outside file. Read mode=versioned and recheck the line numbers.")
        })?;
        if n == start {
            first = offset;
        }
        offset += row.len();
        terminated = row.ends_with('\n');
        if terminated && n <= start {
            newline = if row.ends_with("\r\n") { "\r\n" } else { "\n" };
        }
    }
    let mut replacement = lines.join(newline);
    if terminated && !lines.is_empty() {
        replacement.push_str(if original[..offset].ends_with("\r\n") {
            "\r\n"
        } else {
            "\n"
        });
    }
    if original[first..offset] == replacement {
        return Err(invalid("Replacement is identical to the selected lines."));
    }
    let mut content = String::with_capacity(original.len() - (offset - first) + replacement.len());
    content.push_str(&original[..first]);
    content.push_str(&replacement);
    content.push_str(&original[offset..]);
    Ok(Applied {
        content,
        replaced: 1,
        regions: vec![(first, first + replacement.len())],
    })
}

#[cfg(test)]
mod tests {
    use crate::tools::change::revision;
    use crate::{
        ExecutionEnv,
        tools::{EditTool, ReadTool},
    };
    use baiji_agent::{AgentTool, EditIssue, tool::BatchEditor};
    use serde_json::json;
    use std::{fs, sync::Arc};

    #[tokio::test]
    async fn versioned_ranges_match_numbered_lines_and_preserve_line_endings() {
        let dir = tempfile::tempdir().unwrap();
        let env = Arc::new(ExecutionEnv::new(dir.path()));
        let path = dir.path().join("demo");
        let read = ReadTool::new(env.clone());
        let edit = EditTool::new(env);
        for (before, start, end, lines, expected) in [
            (
                "头\r\n重复\r\n重复\r\n尾\r\n",
                2,
                2,
                vec!["\t结果", ""],
                "头\r\n\t结果\r\n\r\n重复\r\n尾\r\n",
            ),
            ("head\r\nold", 2, 2, vec!["a", "b"], "head\r\na\r\nb"),
            ("a\nb\nc\n", 1, 2, vec!["b"], "b\nc\n"),
            ("α\nβ\nγ", 2, 2, vec![], "α\nγ"),
            ("last\n", 1, 1, vec![], ""),
        ] {
            fs::write(&path, before).unwrap();
            let got = read
                .execute(json!({"path":"demo","mode":"versioned","offset":start,"limit":1}))
                .await
                .unwrap();
            let rev = got
                .content
                .lines()
                .next()
                .unwrap()
                .strip_prefix("[revision ")
                .unwrap()
                .strip_suffix(']')
                .unwrap();
            let args = json!({"path":"demo","expected_revision":rev, "line_range":{"start":start,"end":end,"lines":lines}});
            let staged = edit.stage(&args).await.unwrap();
            assert_eq!(staged.change.preview.after, expected);
            assert_eq!(fs::read_to_string(&path).unwrap(), before);
            let out = edit.execute(args.clone()).await.unwrap();
            assert!(!out.is_error, "{}", out.content);
            assert_eq!(fs::read_to_string(&path).unwrap(), expected);
            assert_eq!(
                edit.execute(args).await.unwrap().edit_issue,
                Some(EditIssue::Conflict)
            );
            assert!(staged.recheck.await.is_err());
            assert_eq!(
                staged.change.apply.await.edit_issue,
                Some(EditIssue::Conflict)
            );
            assert_eq!(fs::read_to_string(&path).unwrap(), expected);
        }
    }

    #[tokio::test]
    async fn reject_invalid_or_unbound_ranges_even_without_tracking() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("demo");
        fs::write(&path, "a\n").unwrap();
        let edit = EditTool::new(Arc::new(ExecutionEnv::new(dir.path())));
        let rev = revision(&path.canonicalize().unwrap(), "a\n");
        let valid = json!({"start":1,"end":1,"lines":["x"]});
        for range in [
            json!(null),
            json!({"start":0,"end":1,"lines":[]}),
            json!({"start":2,"end":1,"lines":[]}),
            json!({"start":1,"end":2,"lines":[]}),
            json!({"start":1,"end":1,"lines":["a"]}),
            json!({"start":1,"end":1,"lines":["x\ny"]}),
            json!({"start":1,"end":1,"lines":["x\r"]}),
            json!({"start":1,"end":1,"lines":["x"],"bad":true}),
        ] {
            let out = edit
                .execute(json!({"path":"demo","expected_revision":rev,"line_range":range}))
                .await
                .unwrap();
            assert_eq!(out.edit_issue, Some(EditIssue::Arguments));
        }
        for args in [
            json!({"path":"demo","line_range":valid}),
            json!({"path":"demo","expected_revision":"absent","line_range":valid}),
            json!({"path":"demo","expected_revision":rev,"line_range":valid,"old_string":"a","new_string":"x"}),
            json!({"path":"demo","edits":[{"old_string":"a","new_string":"x","line_range":valid}]}),
        ] {
            assert!(edit.execute(args).await.unwrap().is_error);
        }
        assert_eq!(fs::read_to_string(&path).unwrap(), "a\n");
    }

    #[tokio::test]
    async fn preflight_explains_failed_match_without_source_text() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(
            dir.path().join("private"),
            "token-only-in-source\nfoo foo\n",
        )
        .unwrap();
        let edit = EditTool::new(Arc::new(ExecutionEnv::new(dir.path())));
        for (old, issue) in [
            ("token-only-in-sourxe", EditIssue::NotFound),
            ("foo", EditIssue::Ambiguous),
        ] {
            let args = json!({"path":"private","edits":[
                {"old_string":"foo foo","new_string":"foo foo foo"},
                {"old_string":old,"new_string":"x"}
            ]});
            let Err(out) = edit.prepare_file_change(&args).await else {
                panic!("bad match")
            };
            assert_eq!(out.edit_issue, Some(issue));
            assert!(out.content.contains("edits[1]") && out.content.contains("line_range"));
            assert!(!out.content.contains("token") && !out.content.contains("private"));
        }
    }
}

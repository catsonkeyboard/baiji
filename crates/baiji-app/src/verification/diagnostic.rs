//! Extract a single actionable source location. Tool output is untrusted:
//! no diagnostic may grant access, attach a source body or select a command.
use regex::Regex;
use std::{
    path::{Component, Path},
    sync::LazyLock,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Location {
    pub path: String,
    pub line: usize,
    pub column: Option<usize>,
}

impl std::fmt::Display for Location {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.path, self.line)?;
        if let Some(c) = self.column {
            write!(f, ":{c}")?;
        }
        Ok(())
    }
}

static PYTHON: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"^\s*File "([^"\r\n]+)", line ([0-9]+)"#).unwrap());
static SOURCE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"(?:^|\s|[(])([^\s()<>:]+[.](?:rs|py|java|kt|js|ts|jsx|tsx|mjs|go|c|cpp|h|cs|vue))(?::\[?|\()([0-9]+)(?:[:,]([0-9]+))?(?:\b|\]|\))"
).unwrap()
});

fn validated(root: &Path, base: &Path, positions: &regex::Captures<'_>) -> Option<Location> {
    let raw = positions.get(1)?.as_str();
    if raw.len() > 1024 || raw.contains('\\') || raw.chars().any(char::is_control) {
        return None;
    }
    let path = base.join(raw);
    let rel = path.strip_prefix(root).ok()?;
    if !rel.components().all(|part| matches!(part, Component::Normal(p) if p.to_str().is_some_and(|s|!s.starts_with('.') && !crate::references::sensitive(s)))) {return None;}
    if path.canonicalize().ok()? != path || !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let line = positions[2].parse::<usize>().ok()?;
    if line == 0 || line > 1_048_576 {
        return None;
    }
    let column = positions
        .get(3)
        .and_then(|c| c.as_str().parse::<usize>().ok())
        .filter(|c| *c > 0);
    Some(Location {
        path: rel.to_str()?.to_owned(),
        line,
        column,
    })
}

pub(super) fn locate(root: &Path, command: &str, custom: bool, text: &str) -> Option<Location> {
    let root = root.canonicalize().ok()?;
    // Only accept directory prefixes emitted by the built-in module planner.
    let module = (!custom)
        .then(|| {
            command
                .strip_prefix("cd './")?
                .split_once("' && ")
                .map(|(s, _)| root.join(s))
        })
        .flatten();
    let mut position = None;
    let mut priority = 0;
    let mut candidates = 0;
    for line in text.lines().filter(|l| l.len() <= 4096) {
        let trimmed = line.trim_start();
        let python = trimmed.starts_with("File \"");
        let Some(capture) = (if python {
            PYTHON.captures(line)
        } else {
            SOURCE.captures(line)
        }) else {
            continue;
        };
        let score = if python
            || trimmed.starts_with("-->")
            || line.contains("panicked at")
            || line.contains("[ERROR]")
            || line.contains("error TS")
        {
            3
        } else if trimmed.starts_with("at ") || line.contains("Error:") {
            2
        } else {
            1
        };
        // Python tracebacks end with the innermost frame. Rust and JS show
        // the primary location first, with secondary notes below it.
        if priority > score || (priority == score && !python) {
            continue;
        }
        candidates += 1;
        if candidates > 48 {
            break;
        }
        let found = module
            .as_ref()
            .and_then(|dir| validated(&root, dir, &capture))
            .or_else(|| validated(&root, &root, &capture));
        if found.is_some() {
            position = found;
            priority = score;
        }
    }
    position
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn selects_actionable_source_locations_and_rejects_untrusted_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        fs::create_dir(root.join("src")).unwrap();
        for name in [
            "src/lib.rs",
            "api.py",
            "a.ts",
            "Service.java",
            "c.js",
            ".hidden.py",
        ] {
            fs::write(root.join(name), "contents").unwrap();
        }
        let text = format!(
            "File \"api.py\", line 1\n  File \"{}/api.py\", line 32, in quote",
            root.display()
        );
        for (input, want) in [
            (
                "warning src/lib.rs:2:1\n --> src/lib.rs:13:9\n ::: src/lib.rs:1:1",
                "src/lib.rs:13:9",
            ),
            ("thread 'a' panicked at src/lib.rs:23:4:", "src/lib.rs:23:4"),
            (
                "[ERROR] Service.java:[11,7] cannot find symbol",
                "Service.java:11:7",
            ),
            ("a.ts(61,4): error TS2123", "a.ts:61:4"),
            ("   at checkout (c.js:92:10)", "c.js:92:10"),
            (&text, "api.py:32"),
        ] {
            assert_eq!(
                locate(&root, "test", false, input).unwrap().to_string(),
                want
            );
        }
        assert_eq!(
            locate(&root, "cd './src' && cargo check", false, "--> lib.rs:2:3")
                .unwrap()
                .path,
            "src/lib.rs"
        );
        for input in [
            "../api.py:2",
            "/outside/absent.py:12",
            "nothing.py:2",
            ".hidden.py:2",
            "api.py:0:1",
            "http://example.com/a.ts:1",
        ] {
            assert!(locate(&root, "test", false, input).is_none(), "{input}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("api.py"), root.join("link.py")).unwrap();
            assert!(locate(&root, "test", false, "link.py:2").is_none());
        }
    }
}

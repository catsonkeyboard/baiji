//! Read-only Cargo workspace planning. Do not invoke Cargo, expand project
//! commands, or turn manifest paths into shell arguments during discovery.
use super::{Path, PathBuf, read_bounded};
use std::collections::{BTreeMap, BTreeSet};
use toml::Table;

const MAX_MEMBERS: usize = 256;

fn manifest(dir: &Path) -> Option<Table> {
    read_bounded(&dir.join("Cargo.toml"), 1024 * 1024)
        .ok()?
        .parse()
        .ok()
}

fn package_name(table: &Table) -> Option<String> {
    let name = table.get("package")?.get("name")?.as_str()?;
    (name.len() <= 64
        && name.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c)))
    .then(|| name.to_owned())
}

// Expand only literal paths and a final /*, retaining the workspace boundary.
// An ambiguous member specification falls back to full Cargo verification.
fn member_dirs(root: &Path, members: &[toml::Value], package: bool) -> Option<BTreeSet<PathBuf>> {
    let mut paths = BTreeSet::new();
    let mut inspected = 0;
    for member in members {
        let path = member.as_str()?;
        if path == "." && package {
            continue;
        }
        let glob = path.strip_suffix("/*");
        let prefix = glob.unwrap_or(path);
        if prefix.is_empty() || prefix.contains(['*','?','[',']','\\']) ||
            !Path::new(prefix).components().all(|part|matches!(part,std::path::Component::Normal(p) if p.to_str().is_some_and(|s| !s.starts_with('.')))) {
            return None;
        }
        let dir = root.join(prefix);
        if dir.canonicalize().ok()? != dir {
            return None;
        }
        if glob.is_some() {
            let mut matched = false;
            for entry in std::fs::read_dir(dir).ok()? {
                inspected += 1;
                if inspected > 1024 {
                    return None;
                }
                let entry = entry.ok()?;
                let kind = entry.file_type().ok()?;
                if kind.is_symlink() {
                    return None;
                }
                if kind.is_dir() {
                    if entry.file_name().to_str()?.starts_with('.') {
                        return None;
                    }
                    paths.insert(entry.path());
                    matched = true;
                }
            }
            if !matched {
                return None;
            }
        } else {
            paths.insert(dir);
        }
        if paths.len() > MAX_MEMBERS {
            return None;
        }
    }
    Some(paths)
}

/// Return None on any ambiguity: retain the full workspace checks.
pub(super) fn affected(
    root: &Path,
    changed: &[PathBuf],
    dirs: &BTreeSet<PathBuf>,
) -> Option<BTreeSet<String>> {
    let top = manifest(root)?;
    let ws = top.get("workspace")?.as_table()?;
    let members = ws.get("members")?.as_array()?;
    if members.len() > MAX_MEMBERS
        || ws.contains_key("exclude")
        || top.contains_key("patch")
        || top.contains_key("replace")
    {
        return None;
    }
    let mut manifests = BTreeMap::new();
    let mut names = BTreeMap::new();
    if top.contains_key("package") {
        let name = package_name(&top)?;
        names.insert(root.to_owned(), name.clone());
        manifests.insert(name, top.clone());
    }
    let mut bytes = 0;
    for dir in member_dirs(root, members, top.contains_key("package"))? {
        bytes += dir.join("Cargo.toml").symlink_metadata().ok()?.len();
        if bytes > 4 * 1024 * 1024 {
            return None;
        }
        let doc = manifest(&dir)?;
        let name = package_name(&doc)?;
        names.insert(dir, name.clone());
        if manifests.insert(name, doc).is_some() {
            return None;
        }
    }
    // Keep aliases, target-specific edges and workspace-inherited dependencies.
    let mut reverse = BTreeMap::<String, BTreeSet<String>>::new();
    for (consumer, doc) in &manifests {
        let mut sections = vec![doc];
        if let Some(targets) = doc.get("target") {
            for t in targets.as_table()?.values() {
                sections.push(t.as_table()?);
            }
        }
        for section in sections {
            for key in [
                "dependencies",
                "dev-dependencies",
                "build-dependencies",
                "dev_dependencies",
                "build_dependencies",
            ] {
                let Some(deps) = section.get(key) else {
                    continue;
                };
                for (alias, dep) in deps.as_table()? {
                    let dep = if dep.get("workspace").and_then(|w| w.as_bool()) == Some(true) {
                        ws.get("dependencies")?.get(alias)?
                    } else {
                        dep
                    };
                    let Some(path) = dep.get("path") else {
                        continue;
                    };
                    let producer = dep.get("package").and_then(|p| p.as_str()).unwrap_or(alias);
                    if path.as_str()?.is_empty() || !manifests.contains_key(producer) {
                        return None;
                    }
                    reverse
                        .entry(producer.into())
                        .or_default()
                        .insert(consumer.clone());
                }
            }
        }
    }
    let mut selected = BTreeSet::new();
    let mut queue = Vec::new();
    for dir in dirs {
        let name = names.get(dir)?;
        let mut propagate = false;
        for path in changed {
            let file = if path.is_absolute() {
                path.clone()
            } else {
                root.join(path)
            };
            let Ok(rel) = file.strip_prefix(dir) else {
                continue;
            };
            if rel
                .file_name()
                .is_some_and(|s| s == "Cargo.toml" || s == "Cargo.lock")
            {
                return None;
            }
            if !["tests", "examples", "benches"]
                .iter()
                .any(|s| rel.starts_with(s))
            {
                propagate = true;
            }
        }
        selected.insert(name.clone());
        if propagate {
            queue.push(name.clone());
        }
    }
    let mut expanded = BTreeSet::new();
    while let Some(name) = queue.pop() {
        if expanded.insert(name.clone())
            && let Some(clients) = reverse.get(&name)
        {
            for client in clients {
                selected.insert(client.clone());
                queue.push(client.clone());
            }
        }
    }
    (!selected.is_empty() && selected.len() <= 32 && selected.len() < manifests.len())
        .then_some(selected)
}

/// Compare only commands emitted by the built-in Rust planner. Custom checks
/// are always matched literally with their original expectations.
pub(super) fn covers(current: &str, old: &str) -> bool {
    fn packages(cmd: &str) -> Option<(&str, BTreeSet<&str>)> {
        let args = cmd.strip_prefix("cargo ")?;
        let (action, args) = args.split_once(' ')?;
        let flags = match action {
            "fmt" => args.strip_suffix(" -- --check")?,
            "check" => args.strip_suffix(" --all-targets")?,
            "clippy" => args.strip_suffix(" --all-targets -- -D warnings")?,
            "test" => args,
            _ => return None,
        };
        let mut words = flags.split_whitespace();
        let mut names = BTreeSet::new();
        while let Some(flag) = words.next() {
            if flag != "-p" {
                return None;
            }
            names.insert(words.next()?);
        }
        (!names.is_empty()).then_some((action, names))
    }
    let Some((action, before)) = packages(old) else {
        return false;
    };
    let full = match action {
        "fmt" => "cargo fmt --all -- --check",
        "check" => "cargo check --workspace --all-targets",
        "clippy" => "cargo clippy --workspace --all-targets -- -D warnings",
        "test" => "cargo test --workspace",
        _ => return false,
    };
    current == full
        || packages(current).is_some_and(|(now, names)| now == action && before.is_subset(&names))
}

#[cfg(test)]
mod tests {
    use crate::verification::planner::detect;
    use std::fs;

    #[test]
    fn one_level_member_patterns_are_bounded_and_do_not_follow_links() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        fs::write(
            root.join("Cargo.toml"),
            "[workspace] # all crates\nmembers=['crates/*']",
        )
        .unwrap();
        for (name, deps) in [
            ("lib", ""),
            ("cli", "[dependencies]\nlib={path='../lib'}"),
            ("other", ""),
        ] {
            let dir = root.join("crates").join(name);
            fs::create_dir_all(&dir).unwrap();
            fs::write(
                dir.join("Cargo.toml"),
                format!("[package]\nname='{name}'\n{deps}"),
            )
            .unwrap();
        }
        let check = || detect(root, &["crates/lib/src/lib.rs".into()]).unwrap();
        assert_eq!(check().commands[3], "cargo test -p cli -p lib");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("crates/other"), root.join("crates/alias"))
                .unwrap();
            assert_eq!(check().commands[3], "cargo test --workspace");
        }
    }

    #[test]
    fn tracks_transitive_consumers_and_preserves_coverage_on_repair() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let config = "[workspace]\nmembers=['core','app','ui','other']\n[workspace.dependencies]\nalias={path='core',package='core-lib'}";
        fs::write(root.join("Cargo.toml"), config).unwrap();
        for (dir, package, deps) in [
            ("core", "core-lib", ""),
            ("app", "app", "[dependencies]\nalias.workspace=true"),
            (
                "ui",
                "ui",
                "[target.'cfg(unix)'.dev-dependencies]\napp={path='../app'}",
            ),
            ("other", "other", ""),
        ] {
            fs::create_dir(root.join(dir)).unwrap();
            fs::write(
                root.join(dir).join("Cargo.toml"),
                format!("[package]\nname='{package}'\n{deps}"),
            )
            .unwrap();
        }
        let plan = |path: &str| detect(root, &[path.into()]).unwrap();
        let tests = plan("core/tests/unit.rs");
        let src = plan("core/src/lib.rs");
        assert_eq!(tests.commands[3], "cargo test -p core-lib");
        assert_eq!(src.commands[3], "cargo test -p app -p core-lib -p ui");
        assert!(src.covers(&tests) && !tests.covers(&src));
        let all = plan("core/Cargo.toml");
        assert!(all.covers(&src) && !src.covers(&all));
        assert_eq!(all.commands[3], "cargo test --workspace");
        fs::write(root.join("Cargo.toml"), "[workspace]\nmembers=['*']").unwrap();
        assert_eq!(plan("core/src/lib.rs").commands, all.commands);
    }
}

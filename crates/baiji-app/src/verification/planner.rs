//! Plan without invoking project tools or reading script bodies into commands.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

fn language(path: &Path) -> Option<&'static str> {
    let name = path
        .file_name()
        .and_then(|v| v.to_str())
        .unwrap_or_default();
    let ext = path
        .extension()
        .and_then(|v| v.to_str())
        .unwrap_or_default();
    match (name, ext) {
        ("Cargo.toml" | "Cargo.lock" | "rustfmt.toml", _) | (_, "rs") => Some("rust"),
        (
            "package.json" | "package-lock.json" | "tsconfig.json" | "yarn.lock" | "pnpm-lock.yaml",
            _,
        )
        | (_, "js" | "jsx" | "ts" | "tsx" | "mjs" | "cjs" | "vue" | "svelte" | "css") => {
            Some("node")
        }
        (
            "pyproject.toml" | "requirements.txt" | "pytest.ini" | "setup.cfg" | "ruff.toml"
            | ".ruff.toml" | "setup.py",
            _,
        )
        | (_, "py" | "pyi") => Some("python"),
        ("pom.xml" | "gradle.properties", _) | (_, "java" | "kt" | "kts" | "gradle") => {
            Some("java")
        }
        (_, "md" | "mdx" | "rst") => Some("docs"),
        _ => None,
    }
}

fn commands(root: &Path, project: &Path, kind: &str) -> Result<Plan> {
    let mut projects = Vec::new();
    let mut commands = Vec::new();
    let exists = |name: &str| root.join(name).is_file();
    if kind == "rust" {
        projects.push("Rust");
        commands.extend(
            [
                "cargo fmt --all -- --check",
                "cargo check --workspace --all-targets",
                "cargo clippy --workspace --all-targets -- -D warnings",
                "cargo test --workspace",
            ]
            .map(String::from),
        );
    }
    if kind == "node" {
        let manifest: serde_json::Value =
            serde_json::from_str(&read_bounded(&root.join("package.json"), 1024 * 1024)?)
                .context("invalid package.json")?;
        projects.push("Node.js");
        let runner = if exists("pnpm-lock.yaml") || project.join("pnpm-lock.yaml").is_file() {
            "pnpm"
        } else if exists("yarn.lock") || project.join("yarn.lock").is_file() {
            "yarn"
        } else {
            "npm"
        };
        for script in ["format:check", "typecheck", "lint", "build", "test"] {
            if manifest["scripts"][script]
                .as_str()
                .is_some_and(|v| !v.trim().is_empty())
            {
                commands.push(format!("{runner} run {script}"));
            }
        }
    }
    if kind == "python" {
        projects.push("Python");
        if exists("ruff.toml")
            || exists(".ruff.toml")
            || (exists("pyproject.toml")
                && read_bounded(&root.join("pyproject.toml"), 1024 * 1024)?.contains("[tool.ruff"))
        {
            commands.extend(
                [
                    "python3 -m ruff format --check .",
                    "python3 -m ruff check .",
                ]
                .map(String::from),
            );
        }
        commands.push("python3 -m pytest -q".into());
    }
    if kind == "java" {
        if exists("pom.xml") {
            projects.push("Maven");
            commands.push(
                if exists("mvnw") {
                    "./mvnw -B test"
                } else {
                    "mvn -B test"
                }
                .into(),
            );
        } else if exists("build.gradle") || exists("build.gradle.kts") {
            projects.push("Gradle");
            commands.push(
                if exists("gradlew") {
                    "./gradlew test"
                } else {
                    "gradle test"
                }
                .into(),
            );
        }
    }
    Ok(Plan {
        coverage: None,
        project: projects.join(" + "),
        commands,
        stage_plan: None,
        batch: None,
        custom: false,
        expected: Default::default(),
    })
}

const STACKS: [&str; 4] = ["rust", "node", "python", "java"];

fn stack(name: &str) -> Option<&'static str> {
    match name {
        "Cargo.toml" => Some("rust"),
        "package.json" => Some("node"),
        "pyproject.toml" | "pytest.ini" | "requirements.txt" | "setup.py" | "setup.cfg" => {
            Some("python")
        }
        "pom.xml" | "build.gradle" | "build.gradle.kts" => Some("java"),
        _ => None,
    }
}

fn module(root: &Path, kind: &str) -> bool {
    let files: &[&str] = match kind {
        "rust" => &["Cargo.toml"],
        "node" => &["package.json"],
        "python" => &[
            "pyproject.toml",
            "pytest.ini",
            "requirements.txt",
            "setup.py",
            "setup.cfg",
        ],
        _ => &["pom.xml", "build.gradle", "build.gradle.kts"],
    };
    files
        .iter()
        .any(|f| fs::symlink_metadata(root.join(f)).is_ok_and(|m| m.is_file()))
}

fn discover(
    root: &Path,
    types: &BTreeSet<&str>,
    found: &mut BTreeMap<&'static str, BTreeSet<PathBuf>>,
) -> Result<()> {
    let env = baiji_tools::ExecutionEnv::new(root);
    for (index, entry) in baiji_tools::walk::walk(root, &env, None)
        .map_err(anyhow::Error::msg)?
        .enumerate()
    {
        ensure!(
            index < 20000,
            "verification scan limit reached; configure .baiji/verify.json"
        );
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        if let Some(kind) = entry.file_name().to_str().and_then(stack)
            && types.contains(kind)
            && let Some(dir) = entry.path().parent()
        {
            found.entry(kind).or_default().insert(dir.to_owned());
        }
    }
    Ok(())
}

pub(super) fn detect(root: &Path, changed: &[PathBuf]) -> Result<Plan> {
    let canonical = root.canonicalize()?;
    let mut targets: BTreeMap<&str, BTreeSet<PathBuf>> = BTreeMap::new();
    let mut full = BTreeSet::new();
    if changed.is_empty() {
        full.extend(STACKS);
    }
    for file in changed {
        let path = file
            .strip_prefix(root)
            .or_else(|_| file.strip_prefix(&canonical))
            .unwrap_or(file);
        ensure!(
            path.components().all(|c| matches!(
                c,
                std::path::Component::Normal(_) | std::path::Component::CurDir
            )),
            "changed path is outside the workspace"
        );
        let Some(kind) = language(path) else {
            full.extend(STACKS);
            continue;
        };
        if kind == "docs" {
            continue;
        }
        let absolute = canonical.join(path);
        let nearest = absolute
            .ancestors()
            .skip(1)
            .take_while(|p| p.starts_with(&canonical))
            .find(|p| module(p, kind));
        if let Some(dir) = nearest
            && dir != canonical
        {
            ensure!(dir.canonicalize()? == dir, "linked module directory");
            targets.entry(kind).or_default().insert(dir.to_owned());
        } else {
            full.insert(kind);
        }
    }
    if !full.is_empty() {
        discover(&canonical, &full, &mut targets)?;
    }
    let mut projects = Vec::new();
    let mut checks = Vec::new();
    for kind in STACKS {
        let Some(dirs) = targets.get(kind) else {
            continue;
        };
        let reactor = kind == "java"
            && canonical.join("pom.xml").is_file()
            && read_bounded(&canonical.join("pom.xml"), 1024 * 1024)?.contains("<modules>");
        let gradle = kind == "java"
            && ["settings.gradle", "settings.gradle.kts"]
                .iter()
                .any(|p| canonical.join(p).is_file());
        let workspace = kind == "rust"
            && canonical.join("Cargo.toml").is_file()
            && read_bounded(&canonical.join("Cargo.toml"), 1024 * 1024)?
                .parse::<toml::Table>()
                .is_ok_and(|manifest| manifest.contains_key("workspace"));
        if workspace && !dirs.contains(&canonical) {
            let mut rust = commands(&canonical, &canonical, "rust")?;
            if let Some(packages) = super::workspace::affected(&canonical, changed, dirs) {
                let flags = packages
                    .iter()
                    .map(|n| format!("-p {n}"))
                    .collect::<Vec<_>>()
                    .join(" ");
                for step in &mut rust.commands {
                    *step = step
                        .replace("--workspace", &flags)
                        .replace("fmt --all", &format!("fmt {flags}"));
                }
                rust.project = format!(
                    "Rust ({})",
                    packages.into_iter().collect::<Vec<_>>().join(", ")
                );
            }
            projects.push(rust.project);
            checks.extend(rust.commands);
            continue;
        }
        for dir in dirs {
            let sub = dir != &canonical;
            if sub && dirs.contains(&canonical) && (reactor || gradle || workspace) {
                continue;
            }
            let part = dir
                .strip_prefix(&canonical)?
                .to_str()
                .context("non-UTF8 module path")?;
            ensure!(
                part.len() <= 512
                    && part
                        .chars()
                        .all(|c| c.is_alphanumeric() || "/_-. @".contains(c)),
                "unsafe module path; configure .baiji/verify.json"
            );
            let mut local = commands(dir, &canonical, kind)?;
            if local.commands.is_empty() {
                continue;
            }
            if sub {
                if reactor && dir.join("pom.xml").is_file() {
                    let mvn = if canonical.join("mvnw").is_file() {
                        "./mvnw"
                    } else {
                        "mvn"
                    };
                    local.commands = vec![format!("{mvn} -B -pl './{part}' -am test")];
                } else if gradle && !dir.join("pom.xml").is_file() {
                    let gradle = if canonical.join("gradlew").is_file() {
                        "./gradlew"
                    } else {
                        "gradle"
                    };
                    local.commands = vec![format!("{gradle} ':{}:test'", part.replace('/', ":"))];
                } else {
                    for step in &mut local.commands {
                        if kind == "rust" {
                            *step = step.replace(" --workspace", "").replace("fmt --all", "fmt");
                        }
                        *step = format!("cd './{part}' && {step}");
                    }
                }
                local.project.push_str(&format!(" ({part})"));
            }
            projects.push(local.project);
            checks.extend(local.commands);
            ensure!(
                checks.len() <= 64,
                "too many verification checks; configure .baiji/verify.json"
            );
        }
    }
    Ok(Plan {
        coverage: None,
        project: projects.join(" + "),
        commands: checks,
        stage_plan: None,
        batch: None,
        custom: false,
        expected: Default::default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_nearest_modules_deduplicates_and_widens_for_shared_inputs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for module in ["apps/one", "apps/two"] {
            fs::create_dir_all(root.join(module)).unwrap();
            fs::write(
                root.join(module).join("package.json"),
                r#"{"scripts":{"test":"ignored"}} "#,
            )
            .unwrap();
        }
        fs::write(root.join("pnpm-lock.yaml"), "").unwrap();
        let affected = detect(root, &[root.join("apps/one/a.js"), "apps/one/b.ts".into()]).unwrap();
        assert_eq!(affected.commands, ["cd './apps/one' && pnpm run test"]);
        let all = detect(root, &["pnpm-lock.yaml".into()]).unwrap();
        assert_eq!(all.commands.len(), 2);
        assert_eq!(
            detect(root, &["shared/unknown.ini".into()])
                .unwrap()
                .commands,
            all.commands
        );
        assert!(detect(root, &["../outside.py".into()]).is_err());
        let policy = PolicyConfig {
            verify_full_workspace: true,
            ..Default::default()
        };
        let full = Settings::load(root, &policy)
            .plan(root, &["apps/one/a.js".into()])
            .unwrap();
        assert_eq!(full.commands, all.commands);
    }

    #[test]
    fn unsafe_module_names_and_linked_directories_are_not_shell_input() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a' && echo bad");
        fs::create_dir(&p).unwrap();
        fs::write(p.join("Cargo.toml"), "").unwrap();
        assert!(detect(dir.path(), &[p.join("src/lib.rs")]).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&p, dir.path().join("other")).unwrap();
            assert!(detect(dir.path(), &["other/lib.rs".into()]).is_err());
        }
    }

    #[test]
    fn reactor_and_gradle_use_root_wrapper_with_specific_target() {
        let dir = tempfile::tempdir().unwrap();
        for (files, expected) in [
            (
                ["pom.xml", "mvnw"],
                "./mvnw -B -pl './modules/api' -am test",
            ),
            (
                ["build.gradle.kts", "gradlew"],
                "./gradlew ':modules:api:test'",
            ),
        ] {
            let root = dir.path().join(files[1]);
            fs::create_dir_all(root.join("modules/api")).unwrap();
            fs::write(root.join(files[0]), "<modules>").unwrap();
            fs::write(root.join(files[1]), "").unwrap();
            fs::write(root.join("modules/api").join(files[0]), "").unwrap();
            fs::write(root.join("settings.gradle"), "").unwrap();
            assert_eq!(
                detect(&root, &["modules/api/src/Test.java".into()])
                    .unwrap()
                    .commands,
                [expected]
            );
        }
    }
}

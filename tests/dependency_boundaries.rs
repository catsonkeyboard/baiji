//! 检查工作区内部的直接生产依赖。测试和基准可以跨层使用模拟对象与真实工具组合。
use std::collections::HashSet;
use std::process::Command;

#[test]
fn production_dependencies_obey_workspace_boundaries() {
    let output = Command::new(env!("CARGO"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args([
            "metadata",
            "--offline",
            "--locked",
            "--no-deps",
            "--format-version",
            "1",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let graph: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let packages = graph["packages"].as_array().unwrap();
    let local: HashSet<_> = packages
        .iter()
        .map(|pkg| pkg["name"].as_str().unwrap())
        .collect();
    let mut violations = Vec::new();
    for package in packages {
        let name = package["name"].as_str().unwrap();
        let allowed: &[&str] = match name {
            "baiji-command-risk" | "baiji-ai" | "baiji-telemetry" => &[],
            "baiji-context" => &["baiji-ai"],
            "baiji-agent" => &["baiji-ai", "baiji-context", "baiji-telemetry"],
            "baiji-harness" => &[
                "baiji-ai",
                "baiji-agent",
                "baiji-context",
                "baiji-telemetry",
            ],
            "baiji-tools" => &["baiji-agent", "baiji-context"],
            "baiji-extensions" => &["baiji-ai", "baiji-agent", "baiji-command-risk"],
            "baiji-app" => &[
                "baiji-ai",
                "baiji-agent",
                "baiji-context",
                "baiji-tools",
                "baiji-harness",
                "baiji-extensions",
                "baiji-telemetry",
            ],
            "baiji-tui" => &["baiji-app", "baiji-ai", "baiji-agent", "baiji-harness"],
            "baiji" => &["baiji-app", "baiji-agent", "baiji-ai", "baiji-tui"],
            _ => panic!("Document a dependency boundary for {name}"),
        };
        for dependency in package["dependencies"].as_array().unwrap() {
            let target = dependency["name"].as_str().unwrap();
            if dependency["kind"] != "dev" && local.contains(target) && !allowed.contains(&target) {
                violations.push(format!("{name} -> {target}"));
            }
        }
    }
    assert!(
        violations.is_empty(),
        "Unexpected workspace dependencies: {}",
        violations.join(", ")
    );
}

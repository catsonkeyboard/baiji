//! The same key map is validated at load time and by the settings editor.
//! Binding a key never runs a command, grants permission or submits a draft.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub const SHORTCUTS: &[(&str, &str)] = &[
    ("help", "f1"),
    ("chat", "f2"),
    ("search", "f3"),
    ("images", "f4"),
    ("copy", "f5"),
    ("index", "f6"),
    ("subagents", "f7"),
    ("projects", "f8"),
    ("usage", "f9"),
    ("settings", "f10"),
    ("prompts", "ctrl+r"),
    ("sessions", "ctrl+o"),
];
pub const COLORS: &[&str] = &[
    "user",
    "assistant",
    "tool",
    "system",
    "accent",
    "error",
    "highlight",
    "code",
    "diff_add",
    "diff_del",
];

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(default)]
pub struct UiConfig {
    pub theme: String,
    pub language: String,
    pub layout: String,
    pub input_rows: u16,
    pub show_todos: bool,
    pub fold_tools: bool,
    pub mouse: bool,
    pub clipboard: String,
    pub colors: BTreeMap<String, String>,
    pub shortcuts: BTreeMap<String, String>,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            theme: "dark".into(),
            language: "en".into(),
            layout: "standard".into(),
            input_rows: 8,
            show_todos: true,
            fold_tools: false,
            mouse: false,
            clipboard: "system".into(),
            colors: Default::default(),
            shortcuts: Default::default(),
        }
    }
}
impl UiConfig {
    pub fn binding(&self, action: &str) -> &str {
        self.shortcuts
            .get(action)
            .map(String::as_str)
            .or_else(|| {
                SHORTCUTS
                    .iter()
                    .find(|(a, _)| *a == action)
                    .map(|(_, key)| *key)
            })
            .unwrap_or("off")
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        anyhow::ensure!(
            matches!(self.layout.as_str(), "standard" | "compact" | "focus")
                && (1..=16).contains(&self.input_rows),
            "Invalid ui.layout or ui.input_rows"
        );
        anyhow::ensure!(
            matches!(self.clipboard.as_str(), "system" | "terminal" | "disabled"),
            "Invalid ui.clipboard"
        );
        anyhow::ensure!(
            self.colors
                .iter()
                .all(|(key, color)| COLORS.contains(&key.as_str())
                    && color.len() == 7
                    && color.starts_with('#')
                    && color[1..].bytes().all(|c| c.is_ascii_hexdigit())),
            "Expected a known ui.colors key with a #RRGGBB value"
        );
        anyhow::ensure!(
            self.shortcuts
                .keys()
                .all(|key| SHORTCUTS.iter().any(|(a, _)| key == a)),
            "Unknown ui.shortcuts action"
        );
        let mut used = BTreeSet::new();
        for (action, _) in SHORTCUTS {
            let key = self.binding(action).to_ascii_lowercase();
            if key == "off" {
                continue;
            }
            let function = key
                .strip_prefix('f')
                .and_then(|s| s.parse::<u8>().ok())
                .is_some_and(|n| (1..=12).contains(&n) && key == format!("f{n}"));
            anyhow::ensure!(
                function
                    || matches!(
                        key.as_str(),
                        "ctrl+r"
                            | "ctrl+o"
                            | "ctrl+p"
                            | "ctrl+t"
                            | "ctrl+y"
                            | "ctrl+b"
                            | "ctrl+f"
                            | "ctrl+n"
                    ),
                "Unsupported or reserved shortcut"
            );
            anyhow::ensure!(used.insert(key), "Shortcut already in use");
        }
        Ok(())
    }
}

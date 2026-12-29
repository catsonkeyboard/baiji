//! Presentation-only folding and bounded tool details. Group identities
//! survive insertions when parallel tool results arrive out of order.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

const PER_RESULT: usize = 512 * 1024;
const TOTAL: usize = 4 * 1024 * 1024;
const MAX_RESULTS: usize = 256;

#[derive(Default)]
pub(super) struct State {
    pub compact: bool,
    auto_fold: bool,
    next: u64,
    groups: Vec<u64>,
    folded: BTreeSet<u64>,
    failed: BTreeSet<u64>,
    details: BTreeMap<u64, (String, bool)>,
    bytes: usize,
}
impl State {
    pub fn insert(&mut self, at: usize, line: &ChatLine) {
        self.next += 1;
        let group = if at > 0 && matches!(line, ChatLine::Diff(_)) {
            self.groups[at - 1]
        } else {
            self.next
        };
        self.groups.insert(at, group);
        if self.auto_fold && matches!(line, ChatLine::ToolCall { .. }) {
            self.folded.insert(group);
        }
    }
}

impl ChatHistory {
    pub(crate) fn configure(&mut self, compact: bool, auto_fold: bool) {
        if compact != self.state.compact {
            self.state.compact = compact;
            self.invalidate_from(0);
        }
        if self.state.auto_fold != auto_fold {
            self.state.auto_fold = auto_fold;
            self.fold_tools(auto_fold);
        }
    }
    pub(crate) fn remember_result(
        &mut self,
        call: usize,
        index: usize,
        output: &str,
        failed: bool,
    ) {
        let s = &mut self.state;
        let id = s.groups[call];
        s.groups[index] = id;
        if failed {
            s.failed.insert(id);
        }
        let end = output.floor_char_boundary(PER_RESULT.min(output.len()));
        let old = s
            .details
            .insert(id, (output[..end].into(), end < output.len()));
        s.bytes += end;
        s.bytes -= old.map_or(0, |(v, _)| v.len());
        while s.bytes > TOTAL || s.details.len() > MAX_RESULTS {
            let Some((_, (text, _))) = s.details.pop_first() else {
                break;
            };
            s.bytes -= text.len();
        }
        if s.folded.contains(&id) {
            self.invalidate_from(call);
        }
    }
    pub(crate) fn group(&self, index: usize) -> u64 {
        self.state.groups[index]
    }
    pub(crate) fn is_head(&self, index: usize) -> bool {
        index == 0 || self.group(index) != self.group(index - 1)
    }
    pub(crate) fn index_of(&self, id: u64) -> Option<usize> {
        self.state.groups.iter().position(|v| *v == id)
    }
    pub(crate) fn output(&self, id: u64) -> Option<(&str, bool)> {
        self.state
            .details
            .get(&id)
            .map(|(s, cut)| (s.as_str(), *cut))
    }
    pub(crate) fn folded(&self, id: u64) -> bool {
        self.state.folded.contains(&id)
    }
    pub(crate) fn toggle(&mut self, id: u64) {
        if let Some(i) = self.index_of(id) {
            if !self.state.folded.remove(&id) {
                self.state.folded.insert(id);
            }
            self.invalidate_from(i);
        }
    }
    pub(crate) fn fold_tools(&mut self, fold: bool) {
        for (i, item) in self.items.iter().enumerate() {
            if matches!(item, ChatLine::ToolCall { .. }) {
                let id = self.group(i);
                if fold {
                    self.state.folded.insert(id);
                } else {
                    self.state.folded.remove(&id);
                }
            }
        }
        self.invalidate_from(0);
    }
    pub(crate) fn group_at(&self, row: usize) -> Option<u64> {
        let i = self.entries.partition_point(|e| e.end <= row);
        let entry = self.entries.get(i)?;
        (row >= entry.end - entry.height).then(|| self.group(i))
    }
    pub(crate) fn row_of(&self, id: u64) -> Option<usize> {
        let e = self.entries.get(self.index_of(id)?)?;
        Some(e.end - e.height)
    }
    pub(super) fn folded_rows(
        &self,
        i: usize,
        width: usize,
        theme: &Theme,
    ) -> Option<Vec<Line<'static>>> {
        let id = self.group(i);
        if !self.folded(id) {
            return None;
        }
        if !self.is_head(i) {
            return Some(vec![]);
        }
        let (text, color) = match &self.items[i] {
            ChatLine::User(s) => (s, theme.user),
            ChatLine::Assistant(s) => (s, theme.assistant),
            ChatLine::System(s) => (s, theme.system),
            ChatLine::Tool(s) | ChatLine::ToolCall { text: s, .. } => (s, theme.tool),
            ChatLine::Diff(_) => return None,
        };
        let failed = self.state.failed.contains(&id);
        let marker = if failed { "▸ ✗ " } else { "▸ " };
        let prefix = text
            .chars()
            .take(width.saturating_add(1))
            .collect::<String>();
        let preview = crate::markdown::sanitize(&prefix.replace('\n', " "));
        let label = truncate_to_width(&format!("{marker}{preview}"), width);
        Some(vec![Line::styled(
            label,
            Style::default()
                .fg(if failed { theme.error } else { color })
                .bold(),
        )])
    }
}

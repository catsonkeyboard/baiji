//! Share identical spans of numbered read results in a provider request only.
//! Inspect at most the last 32 usable pages. Never infer equality from metadata.
use baiji_ai::ToolCall;
use std::ops::Range;

const MAX_PAGES: usize = 32;
const MIN_BYTES: usize = 512;
const OMITTED: &str = "[Repeated lines omitted. See the later read of this file.]";

struct Page<'a> {
    path: &'a str,
    header: &'a str,
    body: &'a str,
    lines: Range<usize>,
}

impl<'a> Page<'a> {
    fn new(call: &'a ToolCall, text: &'a str) -> Option<Self> {
        if call.name != "read" || text.len() < MIN_BYTES {
            return None;
        }
        let args = call.arguments.as_object()?;
        if args
            .keys()
            .any(|k| !matches!(k.as_str(), "path" | "mode" | "offset" | "limit"))
        {
            return None;
        }
        let path = args.get("path")?.as_str()?;
        let (header, body) = match args.get("mode").and_then(|m| m.as_str()).unwrap_or("full") {
            "full" => ("", text),
            "versioned" => {
                let (revision, rest) = text.split_once('\n')?;
                if !revision.starts_with("[revision r1_") || !revision.ends_with(']') {
                    return None;
                }
                (&text[..revision.len() + 1], rest)
            }
            _ => return None,
        };
        let start = body.split_once('\t')?.0.parse::<usize>().ok()?;
        let mut end = start;
        for row in body.split('\n') {
            if row.split_once('\t')?.0.parse::<usize>().ok()? != end {
                return None;
            }
            end = end.checked_add(1)?;
        }
        Some(Self {
            path,
            header,
            body,
            lines: start..end,
        })
    }

    fn span(&self, start: usize, end: usize) -> Range<usize> {
        let first = start - self.lines.start;
        let last = end - self.lines.start;
        let mut offset = 0;
        let mut from = 0;
        for (n, row) in self.body.split_inclusive('\n').enumerate() {
            if n == first {
                from = offset;
            }
            offset += row.len();
            if n + 1 == last {
                break;
            }
        }
        from..offset
    }

    fn shorten(&self, later: &Self) -> Option<String> {
        if self.path != later.path || self.header != later.header {
            return None;
        }
        let start = self.lines.start.max(later.lines.start);
        let end = self.lines.end.min(later.lines.end);
        if start >= end {
            return None;
        }
        let span = self.span(start, end);
        let here = &self.body[span.clone()];
        if here.len() < MIN_BYTES
            || here.trim_end_matches('\n')
                != later.body[later.span(start, end)].trim_end_matches('\n')
        {
            return None;
        }
        let prefix = &self.body[..span.start];
        let suffix = &self.body[span.end..];
        let newline = if suffix.is_empty() { "" } else { "\n" };
        Some(format!("{}{prefix}{OMITTED}{newline}{suffix}", self.header))
    }
}

#[derive(Default)]
pub(super) struct Pages<'a>(std::collections::VecDeque<Page<'a>>);

impl<'a> Pages<'a> {
    pub(super) fn share(&mut self, call: &'a ToolCall, text: &'a str) -> Option<String> {
        let current = Page::new(call, text)?;
        let compact = self.0.iter().rev().find_map(|p| current.shorten(p));
        if self.0.len() == MAX_PAGES {
            self.0.pop_front();
        }
        self.0.push_back(current);
        compact
    }
}

//! 读取文本快照时只保留固定大小的块。读取范围按原始行号计算，支持跨块 UTF-8 和 CRLF。
use anyhow::Result;
use baiji_agent::ToolOutput;
use std::io::{self, Read};
use tokio_util::sync::CancellationToken;

pub(super) async fn blocking<T: Send + 'static>(
    work: impl FnOnce(&CancellationToken) -> Result<T> + Send + 'static,
) -> Result<T> {
    let token = CancellationToken::new();
    let _guard = token.clone().drop_guard();
    tokio::task::spawn_blocking(move || work(&token)).await?
}

/// visit 返回 false 即到达所需范围，不继续读取文件尾。
pub(super) fn chunks(
    mut reader: impl Read,
    cancel: &CancellationToken,
    mut visit: impl FnMut(&str) -> bool,
) -> io::Result<()> {
    let mut buf = vec![0; 64 * 1024];
    let mut carry = 0;
    loop {
        if cancel.is_cancelled() {
            return Err(io::Error::other("read cancelled"));
        }
        let n = match reader.read(&mut buf[carry..]) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if n == 0 && carry == 0 {
            return Ok(());
        }
        let end = carry + n;
        match std::str::from_utf8(&buf[..end]) {
            Ok(text) => {
                if !visit(text) {
                    return Ok(());
                }
                carry = 0;
            }
            Err(e) => {
                let valid = e.valid_up_to();
                if valid > 0 && !visit(std::str::from_utf8(&buf[..valid]).unwrap()) {
                    return Ok(());
                }
                if n == 0 || e.error_len().is_some() {
                    return Err(io::Error::new(io::ErrorKind::InvalidData, e));
                }
                buf.copy_within(valid..end, 0);
                carry = end - valid;
            }
        }
    }
}

/// 回调收到目标行的原始片段（含换行）。单行再长也不需要先读完整行。
pub(super) fn page(
    reader: impl Read,
    offset: usize,
    limit: Option<usize>,
    cancel: &CancellationToken,
    mut visit: impl FnMut(usize, &str),
) -> io::Result<()> {
    if limit == Some(0) {
        return Ok(());
    }
    let last = limit.map_or(usize::MAX, |count| offset.saturating_add(count - 1));
    let mut line = 1;
    chunks(reader, cancel, |text| {
        for part in text.split_inclusive('\n') {
            if line >= offset {
                visit(line, part);
            }
            if part.ends_with('\n') {
                if line >= last {
                    return false;
                }
                line += 1;
            }
        }
        true
    })
}

/// 对分块内容只保留输出预算允许的前缀。截断后保留完整字节量和 token 台账。
pub(super) struct Preview {
    prefix: String,
    budget: usize,
    bytes: usize,
    estimate: baiji_context::TextEstimate,
}

impl Preview {
    pub fn new(budget: usize) -> Self {
        Self {
            prefix: String::new(),
            budget,
            bytes: 0,
            estimate: Default::default(),
        }
    }

    pub fn push(&mut self, text: &str) {
        if self.bytes < self.budget {
            let cut = text.floor_char_boundary((self.budget - self.bytes).min(text.len()));
            self.prefix.push_str(&text[..cut]);
        }
        self.bytes += text.len();
        self.estimate.push(text);
    }

    pub fn finish(self, handle: Option<&str>) -> ToolOutput {
        if self.bytes <= self.budget {
            return ToolOutput::ok(self.prefix);
        }
        let mut output = self.prefix;
        let marker = crate::env::truncation_marker(output.len(), self.bytes, handle);
        output.push_str(&marker);
        ToolOutput::ok(output)
            .with_original_bytes(self.bytes as u64)
            .with_original_tokens(self.estimate.tokens() as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_page_does_not_consume_the_whole_reader() {
        let mut data = io::Cursor::new("row\n".repeat(1024 * 1024));
        let mut lines = Vec::new();
        page(&mut data, 9, Some(2), &CancellationToken::new(), |n, _| {
            lines.push(n)
        })
        .unwrap();
        assert_eq!(lines, [9, 10]);
        assert!(data.position() <= 64 * 1024);
    }

    #[test]
    fn streaming_handles_split_codepoints_and_cancellation() {
        let text = format!("{}猫😺尾", "x".repeat(65535));
        let mut preview = Preview::new(65536);
        chunks(text.as_bytes(), &CancellationToken::new(), |part| {
            preview.push(part);
            true
        })
        .unwrap();
        let output = preview.finish(None);
        assert_eq!(output.original_bytes, Some(text.len() as u64));
        assert_eq!(
            output.original_tokens,
            Some(baiji_agent::estimate_text_tokens(&text) as u64)
        );
        assert_eq!(output.content.find('\n'), Some(65535));
        let cancel = CancellationToken::new();
        let mut calls = 0;
        assert!(
            chunks(text.as_bytes(), &cancel, |_| {
                calls += 1;
                cancel.cancel();
                true
            })
            .is_err()
        );
        assert_eq!(calls, 1);
        assert!(chunks(&[0xf0, 0x9f][..], &CancellationToken::new(), |_| true).is_err());
    }
}

//! Redact an individual credential across arbitrary text frame boundaries.
#[derive(Default)]
pub struct Secret {
    key: String,
    pending: String,
}
impl Secret {
    pub fn new(key: &str) -> Self {
        Self {
            key: key.into(),
            pending: String::new(),
        }
    }
    pub fn flush(&mut self) -> String {
        std::mem::take(&mut self.pending)
    }

    pub fn clean(&self, text: &str) -> String {
        if self.key.is_empty() {
            text.to_owned()
        } else {
            text.replace(&self.key, "[REDACTED]")
        }
    }
    // A provider may split a reflected key across any two stream frames.
    pub fn delta(&mut self, text: &str) -> String {
        if self.key.is_empty() {
            return text.into();
        }
        self.pending.push_str(text);
        let mut input = self.pending.as_str();
        let mut result = String::new();
        while let Some((head, tail)) = input.split_once(&self.key) {
            result.push_str(head);
            result.push_str("[REDACTED]");
            input = tail;
        }
        let start =
            input.ceil_char_boundary(input.len().saturating_sub(self.key.len().saturating_sub(1)));
        let end = input[start..]
            .char_indices()
            .map(|(i, _)| start + i)
            .find(|i| self.key.starts_with(&input[*i..]))
            .unwrap_or(input.len());
        result.push_str(&input[..end]);
        self.pending = input[end..].to_owned();
        result
    }
}

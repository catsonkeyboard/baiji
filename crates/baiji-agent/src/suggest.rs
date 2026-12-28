//! Conservative spelling suggestions. Never auto-execute a match.
pub fn suggest_name<'a>(
    typed: &str,
    candidates: impl IntoIterator<Item = &'a str>,
) -> Option<&'a str> {
    if typed.is_empty() || typed.len() > 128 {
        return None;
    }
    let typed = typed.to_ascii_lowercase();
    candidates
        .into_iter()
        .filter(|s| !s.is_empty() && s.len() <= 128)
        .map(|s| (edit_distance(&typed, &s.to_ascii_lowercase()), s))
        .filter(|(d, s)| *d <= 2.max(s.chars().count() / 3))
        .min()
        .map(|(_, s)| s)
}

/// Levenshtein 距离（工具名很短，O(n·m) 足够）
fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut cur = vec![i + 1; b.len() + 1];
        for (j, cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            cur[j + 1] = (prev[j] + cost).min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        prev = cur;
    }
    prev[b.len()]
}

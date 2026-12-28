use super::*;
use std::collections::HashSet;

#[derive(Default, Debug, PartialEq, Eq, Clone, Copy)]
pub enum Filter {
    #[default]
    All,
    Favorites,
    Vision,
    Tools,
    Reasoning,
    Long,
}

impl Filter {
    pub fn next(self) -> Self {
        match self {
            Self::All => Self::Favorites,
            Self::Favorites => Self::Vision,
            Self::Vision => Self::Tools,
            Self::Tools => Self::Reasoning,
            Self::Reasoning => Self::Long,
            Self::Long => Self::All,
        }
    }
}

/// Retain offline selections even if a limited or paginated discovery
/// response omits them. Capabilities are never inferred from model names.
pub fn models(
    card: &Card,
    discovered: &[ModelInfo],
    favorites: &[String],
    running: Option<&str>,
    query: &str,
    filter: Filter,
) -> Vec<ModelInfo> {
    let mut seen = HashSet::new();
    let mut models = Vec::new();
    let known: std::collections::HashMap<_, _> =
        discovered.iter().map(|m| (m.id.as_str(), m)).collect();
    let query = query.trim().to_lowercase();
    for id in running
        .into_iter()
        .chain(card.model.as_deref())
        .chain(favorites.iter().map(String::as_str))
        .chain(card.vision.as_deref())
        .chain(discovered.iter().map(|m| m.id.as_str()))
    {
        if !valid_model(id) || !seen.insert(id) {
            continue;
        }
        let info = known
            .get(id)
            .map(|m| (*m).clone())
            .unwrap_or_else(|| ModelInfo {
                id: id.into(),
                ..Default::default()
            });
        let caps = info.capabilities;
        let matches = match filter {
            Filter::All => true,
            Filter::Favorites => favorites.contains(&info.id),
            Filter::Vision => caps.vision == Some(true),
            Filter::Tools => caps.tools == Some(true),
            Filter::Reasoning => caps.reasoning == Some(true),
            Filter::Long => info.context_length.is_some_and(|n| n >= 128_000),
        };
        if matches
            && (query.is_empty()
                || [
                    Some(id),
                    info.display_name.as_deref(),
                    info.owned_by.as_deref(),
                ]
                .into_iter()
                .flatten()
                .any(|s| s.to_lowercase().contains(&query)))
        {
            models.push(info);
        }
    }
    models
}

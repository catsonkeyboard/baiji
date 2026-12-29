use super::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

// A rate is per million tokens, to six fractional places. Use integer
// trillionths of one currency unit for accumulation, rounding only at input.
pub(super) const SCALE: f64 = 1_000_000_000_000.0;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Price {
    pub vendor: String,
    pub model: String,
    pub input: f64,
    pub output: f64,
    pub cache_read: Option<f64>,
    pub cache_write: Option<f64>,
}

#[derive(Clone, Copy, Default, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    #[default]
    Project,
    All,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub enabled: bool,
    pub currency: String,
    pub prices: Vec<Price>,
    pub budget_scope: Scope,
    pub warn_percent: u8,
    pub daily_tokens: u64,
    pub monthly_tokens: u64,
    pub daily_cost: f64,
    pub monthly_cost: f64,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            currency: "CNY".into(),
            prices: vec![],
            budget_scope: Scope::Project,
            warn_percent: 80,
            daily_tokens: 0,
            monthly_tokens: 0,
            daily_cost: 0.0,
            monthly_cost: 0.0,
        }
    }
}

pub(super) fn currency_valid(s: &str) -> bool {
    s.len() == 3 && s.bytes().all(|b| b.is_ascii_uppercase())
}
fn valid_number(n: f64) -> bool {
    n.is_finite()
        && (0.0..=1_000_000.0).contains(&n)
        && (n * 1e6 - (n * 1e6).round()).abs() < 0.0001
        && (n == 0.0 || n >= 0.000001)
}

impl Settings {
    pub(crate) fn parse(raw: Option<serde_json::Value>) -> Result<Self> {
        let mut cfg: Self = raw
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_| Error::Config)?
            .unwrap_or_default();
        if !currency_valid(&cfg.currency)
            || !(1..=100).contains(&cfg.warn_percent)
            || cfg.prices.len() > 1024
            || !valid_number(cfg.daily_cost)
            || !valid_number(cfg.monthly_cost)
        {
            return Err(Error::Config);
        }
        let mut seen = BTreeSet::new();
        for rate in &mut cfg.prices {
            let vendor = baiji_ai::find_vendor(&rate.vendor).ok_or(Error::Config)?;
            rate.vendor = vendor.id.to_owned();
            if !crate::vision::valid_model(&rate.model)
                || !seen.insert((vendor.id, rate.model.clone()))
                || ![
                    Some(rate.input),
                    Some(rate.output),
                    rate.cache_read,
                    rate.cache_write,
                ]
                .into_iter()
                .flatten()
                .all(valid_number)
            {
                return Err(Error::Config);
            }
        }
        if let Some(enabled) = crate::config::switch_override("BAIJI_USAGE") {
            cfg.enabled = enabled;
        }
        Ok(cfg)
    }
    pub fn from_home(home: &std::path::Path) -> Result<Self> {
        let path = home.join("config.json");
        if !path.try_exists().map_err(|_| Error::Config)? {
            return Self::parse(None);
        }
        let mut raw = crate::config_file::read(&path).map_err(|_| Error::Config)?;
        Self::parse(raw.as_object_mut().ok_or(Error::Config)?.remove("usage"))
    }
    pub fn has_budget(&self) -> bool {
        self.daily_tokens > 0
            || self.monthly_tokens > 0
            || self.daily_cost > 0.0
            || self.monthly_cost > 0.0
    }
    pub(super) fn quote(
        &self,
        vendor: &str,
        model: &str,
        usage: baiji_agent::TaskUsage,
    ) -> Option<u64> {
        let rate = self
            .prices
            .iter()
            .find(|r| r.vendor == vendor && r.model == model)?;
        let ordinary = usage
            .input_tokens
            .checked_sub(usage.cache_read_tokens)?
            .checked_sub(usage.cache_write_tokens)?;
        [
            (ordinary, rate.input),
            (usage.output_tokens, rate.output),
            (
                usage.cache_read_tokens,
                rate.cache_read.unwrap_or(rate.input),
            ),
            (
                usage.cache_write_tokens,
                rate.cache_write.unwrap_or(rate.input),
            ),
        ]
        .into_iter()
        .try_fold(0u64, |sum, (tokens, price)| {
            sum.checked_add(tokens.checked_mul((price * 1e6).round() as u64)?)
        })
    }
}

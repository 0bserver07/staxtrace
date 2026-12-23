//! What models cost.
//!
//! [`manifest`] reads the price table, `assets/data/models.toml`, [`lines`] finds
//! the entry a logged model name means, and [`costs`] prices tokens with it.

pub mod costs;
pub mod lines;
pub mod manifest;
pub mod toml_lite;

pub use costs::{PricingEngine, format_dollars};
pub use manifest::Manifest;

/// The price table, compiled in.
pub const EMBEDDED_MANIFEST: &str = include_str!("../../../../assets/data/models.toml");

/// Prices are given per this many tokens.
pub const MILLION: f64 = 1_000_000.0;

/// Token counts, each token in one of the four.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tokens {
    /// Input that was neither read from the cache nor written to it.
    pub input: i64,
    /// Output, reasoning included.
    pub output: i64,
    /// Input written to the cache.
    pub cache_creation: i64,
    /// Input read from the cache.
    pub cache_read: i64,
}

impl Tokens {
    /// All four counts, in this order.
    #[must_use]
    pub const fn new(input: i64, output: i64, cache_creation: i64, cache_read: i64) -> Self {
        Self {
            input,
            output,
            cache_creation,
            cache_read,
        }
    }

    /// How much of what was sent to the model came out of its cache, from 0 to 1.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn cache_hit_rate(&self) -> f64 {
        let sent = self.input + self.cache_creation + self.cache_read;
        if sent == 0 {
            0.0
        } else {
            self.cache_read as f64 / sent as f64
        }
    }
}

/// Dollars per million tokens, for each of [`Tokens`]' four.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rates {
    /// Fresh input.
    pub input: f64,
    /// Output.
    pub output: f64,
    /// Cache writes.
    pub cache_write: f64,
    /// Cache reads.
    pub cache_read: f64,
}

impl Rates {
    /// Every rate times `factor`.
    #[must_use]
    pub fn times(self, factor: f64) -> Self {
        Self {
            input: self.input * factor,
            output: self.output * factor,
            cache_write: self.cache_write * factor,
            cache_read: self.cache_read * factor,
        }
    }

    /// What `tokens` cost at these rates.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn cost_of(&self, tokens: &Tokens) -> CostBreakdown {
        let input_cost = tokens.input as f64 * self.input / MILLION;
        let output_cost = tokens.output as f64 * self.output / MILLION;
        let cache_creation_cost = tokens.cache_creation as f64 * self.cache_write / MILLION;
        let cache_read_cost = tokens.cache_read as f64 * self.cache_read / MILLION;
        CostBreakdown {
            input_cost,
            output_cost,
            cache_creation_cost,
            cache_read_cost,
            total_cost: input_cost + output_cost + cache_creation_cost + cache_read_cost,
        }
    }
}

/// Dollars, by what they paid for.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct CostBreakdown {
    /// Fresh input.
    pub input_cost: f64,
    /// Output.
    pub output_cost: f64,
    /// Cache writes.
    pub cache_creation_cost: f64,
    /// Cache reads.
    pub cache_read_cost: f64,
    /// All four.
    pub total_cost: f64,
}

impl std::ops::AddAssign for CostBreakdown {
    fn add_assign(&mut self, other: Self) {
        self.input_cost += other.input_cost;
        self.output_cost += other.output_cost;
        self.cache_creation_cost += other.cache_creation_cost;
        self.cache_read_cost += other.cache_read_cost;
        self.total_cost += other.total_cost;
    }
}

/// Today's date in UTC, `YYYY-MM-DD`: the day to price what was never run.
#[must_use]
#[allow(clippy::cast_possible_wrap)]
pub fn today() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let (year, month, day, ..) = crate::stats::pydatetime::civil_from_epoch(now.as_secs() as i64);
    format!("{year:04}-{month:02}-{day:02}")
}

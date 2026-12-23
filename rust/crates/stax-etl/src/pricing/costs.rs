//! What a reply costs.
//!
//! One rule for every screen, report and stored event: the user's alias for the
//! model if there is one, the entry of the price table that name finds
//! ([`super::lines`]), the price in effect when the reply was made, the fast
//! mode's factor if it was fast, and the one for a long prompt if it had one.
//! Which agent wrote the log does not matter. A model without a price costs
//! nothing here, and `stax pricing doctor` lists it.

use std::collections::HashMap;
use std::path::Path;

use super::lines::{Found, Lines};
use super::manifest::{Manifest, ManifestError, Model};
use super::{CostBreakdown, EMBEDDED_MANIFEST, Rates, Tokens};

/// The user's alias map: `model_aliases` in `config.json`, which
/// `stax cfg model-alias` writes. Empty when there is none.
#[must_use]
pub fn configured_aliases(app_dir: &Path) -> HashMap<String, String> {
    let read = std::fs::read_to_string(app_dir.join("config.json")).unwrap_or_default();
    let config: serde_json::Value = serde_json::from_str(&read).unwrap_or_default();
    config["model_aliases"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(from, to)| Some((from.clone(), to.as_str()?.to_owned())))
        .collect()
}

/// The price table, ready to price with.
#[derive(Debug, Clone)]
pub struct PricingEngine {
    manifest: Manifest,
    by_id: HashMap<String, usize>,
    lines: Lines,
    aliases: HashMap<String, String>,
    price_days: Vec<String>,
}

impl PricingEngine {
    /// Load the table at `path`.
    ///
    /// # Errors
    /// When it cannot be read or used.
    pub fn from_manifest_path(path: &Path) -> Result<Self, ManifestError> {
        Ok(Self::from_manifest(Manifest::load(path)?))
    }

    /// The table this build of staxtrace carries.
    ///
    /// # Panics
    /// When that table cannot be used, which every test would show.
    #[must_use]
    pub fn embedded() -> Self {
        let table = Manifest::parse(EMBEDDED_MANIFEST);
        Self::from_manifest(table.expect("the table in the repo is usable"))
    }

    /// Price with `manifest`.
    #[must_use]
    pub fn from_manifest(manifest: Manifest) -> Self {
        let models = || manifest.models().iter();
        let by_id: HashMap<String, usize> = models()
            .enumerate()
            .flat_map(|(at, model)| model.ids.iter().map(move |id| (id.clone(), at)))
            .collect();
        let lines = Lines::new(models().flat_map(|model| model.ids.iter().map(String::as_str)));
        let mut price_days: Vec<String> = models()
            .flat_map(|model| model.prices.iter().map(|price| price.from.clone()))
            .filter(|day| !day.is_empty())
            .collect();
        price_days.sort();
        price_days.dedup();
        Self {
            by_id,
            lines,
            price_days,
            manifest,
            aliases: HashMap::new(),
        }
    }

    /// Read a model the user has given an alias as that alias.
    #[must_use]
    pub fn with_aliases(mut self, aliases: HashMap<String, String>) -> Self {
        self.aliases = aliases;
        self
    }

    /// What `tokens` of one request to `model` cost.
    ///
    /// `speed` is `"fast"` for a reply in fast mode. `at` is when it was made, a
    /// date or a timestamp; [`super::today`] prices something that was not.
    #[must_use]
    pub fn request_cost(
        &self,
        tokens: &Tokens,
        model: &str,
        speed: &str,
        at: &str,
    ) -> CostBreakdown {
        self.cost_with_prompt(tokens.sent(), tokens, model, speed, at)
    }

    /// What `tokens` cost on `model` in requests whose prompts are `prompt` tokens
    /// long, as far as the price goes by that.
    #[must_use]
    pub fn cost_with_prompt(
        &self,
        prompt: i64,
        tokens: &Tokens,
        model: &str,
        speed: &str,
        at: &str,
    ) -> CostBreakdown {
        let Some(rates) = self.rates(model, speed, at) else {
            return CostBreakdown::default();
        };
        match self.entry(model).and_then(|(entry, _)| entry.long) {
            Some(long) if prompt > long.above => {
                rates.times(long.input, long.output).cost_of(tokens)
            }
            _ => rates.cost_of(tokens),
        }
    }

    /// What `tokens` of any number of requests cost on `model`, none of them with
    /// a long prompt: a sum does not say. See [`Self::request_cost`].
    #[must_use]
    pub fn compute_cost(
        &self,
        tokens: &Tokens,
        model: &str,
        speed: &str,
        at: &str,
    ) -> CostBreakdown {
        self.rates(model, speed, at)
            .map_or_else(CostBreakdown::default, |rates| rates.cost_of(tokens))
    }

    /// What a `cost` stored for several requests is made of, from their `tokens`.
    ///
    /// The sums leave out what was written to the cache for an hour and what was
    /// in long prompts. The stored cost has both, so what is missing goes to the
    /// cache writes, as far as the price for an hour explains it, and the rest to
    /// all four alike.
    #[must_use]
    #[allow(clippy::cast_precision_loss)]
    pub fn parts_of(
        &self,
        cost: f64,
        tokens: &Tokens,
        model: &str,
        speed: &str,
        at: &str,
    ) -> CostBreakdown {
        let mut parts = CostBreakdown::default();
        if let Some(rates) = self.rates(model, speed, at) {
            parts = rates.cost_of(tokens);
            let for_an_hour = rates.cost_of(&tokens.with_1h(tokens.cache_creation));
            let most = for_an_hour.total_cost - parts.total_cost;
            let missing = (cost - parts.total_cost).min(most).max(0.0);
            parts.cache_creation_cost += missing;
            parts.total_cost += missing;
        }
        if parts.total_cost > 0.0 {
            let factor = cost / parts.total_cost;
            parts.input_cost *= factor;
            parts.output_cost *= factor;
            parts.cache_creation_cost *= factor;
            parts.cache_read_cost *= factor;
        }
        parts.total_cost = cost;
        parts
    }

    /// The rates `model` was billed at, or `None` without a price for it.
    #[must_use]
    pub fn rates(&self, model: &str, speed: &str, at: &str) -> Option<Rates> {
        let (entry, fast) = self.entry(model)?;
        let rates = entry.rates_at(at);
        Some(if fast || speed == "fast" {
            rates.times(entry.fast, entry.fast)
        } else {
            rates
        })
    }

    /// The entry `model` is priced with, and whether its name says fast.
    #[must_use]
    pub fn entry(&self, model: &str) -> Option<(&Model, bool)> {
        let found = self.find(model)?;
        Some((&self.models()[self.by_id[found.id]], found.fast))
    }

    /// Every model of the price table.
    #[must_use]
    pub fn models(&self) -> &[Model] {
        self.manifest.models()
    }

    /// The models that vendors have people use today, with who offers them.
    pub fn offered(&self) -> impl Iterator<Item = (&str, &Model)> {
        let models = self.models().iter();
        models.filter_map(|model| Some((model.vendor.as_deref()?, model)))
    }

    /// The listed model `model` means, or the earlier version it is priced like.
    #[must_use]
    pub fn find(&self, model: &str) -> Option<Found<'_>> {
        let name = self.aliases.get(model).map_or(model, String::as_str);
        self.lines.find(name)
    }

    /// Which stretch of time between two price changes `at` is in.
    ///
    /// Tokens of one model may only be added up before they are priced within
    /// one of these.
    #[must_use]
    pub fn price_period(&self, at: &str) -> usize {
        self.price_days
            .partition_point(|from_day| from_day.as_str() <= at)
    }

    /// The day the prices were last compared with the vendors' own pages.
    #[must_use]
    pub fn checked(&self) -> &str {
        self.manifest.checked()
    }

    /// Every listed name with its rates at `at`, in file order.
    #[must_use]
    pub fn rate_card(&self, at: &str) -> Vec<(&str, Rates)> {
        let models = self.manifest.models().iter();
        models
            .flat_map(|model| model.ids.iter().map(|id| (id.as_str(), model.rates_at(at))))
            .collect()
    }
}

/// Render a dollar amount the way the dashboards and reports do. Port of
/// `format_dollars`.
///
/// Four magnitude bands with different precisions, and thousands separators on
/// the top two. The `$` precedes the sign for negatives (`$-5.00`) because
/// Python's f-string does the same — this is a faithful port of a wart.
#[must_use]
pub fn format_dollars(amount: f64) -> String {
    // Python renders a NaN as `nan`; Rust's `{}` renders `NaN`. Every other
    // non-finite value formats identically in both.
    if amount.is_nan() {
        return "$nan".to_string();
    }
    let magnitude = amount.abs();
    if magnitude >= 100.0 {
        return format!("${}", group_thousands(&format!("{amount:.0}")));
    }
    if magnitude >= 1.0 {
        return format!("${}", group_thousands(&format!("{amount:.2}")));
    }
    if magnitude >= 0.01 {
        return format!("${amount:.3}");
    }
    format!("${amount:.4}")
}

/// Insert `,` every three digits of the integer part, as Python's `,` format spec
/// does. Handles a leading sign and a fractional tail.
fn group_thousands(rendered: &str) -> String {
    let (sign, rest) = match rendered.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", rendered),
    };
    let (int_part, frac_part) = match rest.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (rest, None),
    };
    if !int_part.bytes().all(|b| b.is_ascii_digit()) {
        // `inf` and friends are never grouped.
        return rendered.to_string();
    }
    let mut grouped = String::with_capacity(int_part.len() + int_part.len() / 3);
    for (i, ch) in int_part.chars().enumerate() {
        if i > 0 && (int_part.len() - i).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(ch);
    }
    match frac_part {
        Some(frac) => format!("{sign}{grouped}.{frac}"),
        None => format!("{sign}{grouped}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKENS: Tokens = Tokens::new(1_000_000, 1_000_000, 1_000_000, 1_000_000);
    const DAY: &str = "2026-12-23";

    fn total(engine: &PricingEngine, model: &str) -> f64 {
        let cost = engine.compute_cost(&TOKENS, model, "standard", DAY);
        cost.total_cost
    }

    #[test]
    fn a_model_costs_what_its_vendor_charges() {
        let engine = PricingEngine::embedded();
        for (model, rates) in [
            ("claude-opus-5-6", (4.0, 20.0, 5.0, 0.2)),
            ("gpt-5-codex", (1.25, 10.0, 1.25, 0.125)),
            ("gemini-2.5-pro", (1.25, 10.0, 1.25, 0.125)),
            ("grok-4.7-build", (2.0, 6.0, 2.0, 0.5)),
            ("composer-1", (1.25, 10.0, 1.5625, 0.125)),
            ("glm-5.4", (1.4, 4.4, 1.4, 0.26)),
        ] {
            let cost = engine.compute_cost(&TOKENS, model, "standard", DAY);
            let (input, output, written, read) = rates;
            assert_eq!(cost.input_cost, input, "{model}");
            assert_eq!(cost.output_cost, output, "{model}");
            assert_eq!(cost.cache_creation_cost, written, "{model}");
            assert_eq!(cost.cache_read_cost, read, "{model}");
            assert_eq!(cost.total_cost, input + output + written + read, "{model}");
        }
    }

    #[test]
    fn what_claude_keeps_for_an_hour_costs_twice_the_input() {
        let engine = PricingEngine::embedded();
        let written = |tokens: Tokens, model| {
            let cost = engine.request_cost(&tokens, model, "standard", DAY);
            assert_eq!(cost.total_cost, cost.cache_creation_cost);
            cost.cache_creation_cost
        };
        let million = Tokens::new(0, 0, 1_000_000, 0);
        for (model, minutes, hour) in [
            ("claude-opus-5-6", 5.0, 8.0),
            ("claude-sonnet-4-6", 3.75, 6.0),
            ("composer-1", 1.5625, 1.5625),
        ] {
            assert_eq!(written(million, model), minutes, "{model}");
            assert_eq!(written(million.with_1h(1_000_000), model), hour, "{model}");
        }
        let half = written(million.with_1h(500_000), "claude-opus-5-6");
        assert_eq!(half, 6.5);
        // A log can say more was kept for an hour than was written.
        assert_eq!(written(million.with_1h(2_000_000), "claude-opus-5-6"), 8.0);
        assert_eq!(
            engine
                .rates("claude-opus-5-6", "fast", DAY)
                .unwrap()
                .cache_write_1h,
            16.0
        );
    }

    #[test]
    fn a_long_prompt_makes_its_whole_request_cost_more() {
        let engine = PricingEngine::embedded();
        let cost = |tokens: Tokens, model| {
            let cost = engine.request_cost(&tokens, model, "standard", DAY);
            (cost.input_cost, cost.cache_read_cost, cost.output_cost)
        };
        let of = |read| Tokens::new(72_000, 1_000_000, 0, read);
        for (model, most, short, long) in [
            ("gpt-6.1-sol", 272_000, (2.0, 0.1, 10.0), (4.0, 0.2, 15.0)),
            ("grok-4.7", 199_999, (2.0, 0.5, 6.0), (4.0, 1.0, 12.0)),
            (
                "gemini-2.5-pro",
                200_000,
                (1.25, 0.125, 10.0),
                (2.5, 0.25, 15.0),
            ),
            (
                "claude-haiku-5-5",
                100_000,
                (0.1, 0.01, 0.5),
                (0.5, 0.05, 2.5),
            ),
        ] {
            for (read, rates) in [(most - 72_000, short), (most - 71_999, long)] {
                let (input, cached, output) = cost(of(read), model);
                #[allow(clippy::cast_precision_loss)]
                let want = (rates.0 * 0.072, rates.1 * read as f64 / 1e6, rates.2);
                let close = |a: f64, b: f64| (a - b).abs() < 1e-12;
                assert!(
                    close(input, want.0) && close(cached, want.1) && close(output, want.2),
                    "{model} with {read} cached: {input} {cached} {output}, not {want:?}"
                );
            }
        }
        // With Claude's larger models it costs the same per token.
        let opus = cost(of(900_000), "claude-opus-5-6");
        assert_eq!(opus.2, 20.0);
        // A sum of requests does not say how long their prompts were.
        let sum = engine.compute_cost(&of(900_000), "gpt-6.1-sol", "standard", DAY);
        assert_eq!(sum.output_cost, 10.0);
    }

    #[test]
    fn a_stored_cost_is_split_by_what_it_paid_for() {
        let engine = PricingEngine::embedded();
        let close = |a: f64, b: f64| assert!((a - b).abs() < 1e-9, "{a} is not {b}");
        // The sums of the first do not say that a half was kept for an hour.
        let tokens = Tokens::new(1_000, 2_000, 80_000, 90_000);
        for (model, used) in [
            ("claude-opus-5-6", tokens.with_1h(40_000)),
            ("claude-opus-5-6", tokens),
            ("gpt-6.1-sol", Tokens::new(300_000, 2_000, 0, 90_000)),
        ] {
            let paid = engine.request_cost(&used, model, "standard", DAY);
            let sums = Tokens {
                cache_creation_1h: 0,
                ..used
            };
            let parts = engine.parts_of(paid.total_cost, &sums, model, "standard", DAY);
            assert_eq!(parts.total_cost, paid.total_cost);
            close(
                parts.input_cost
                    + parts.output_cost
                    + parts.cache_creation_cost
                    + parts.cache_read_cost,
                paid.total_cost,
            );
            if model.starts_with("claude") {
                close(parts.output_cost, paid.output_cost);
                close(parts.cache_creation_cost, paid.cache_creation_cost);
            } else {
                assert_eq!(parts.cache_creation_cost, 0.0);
                assert!(parts.input_cost > paid.input_cost / 1.1);
            }
        }
        let unlisted = engine.parts_of(0.0, &tokens, "big-pickle", "standard", DAY);
        assert_eq!(unlisted, CostBreakdown::default());
    }

    #[test]
    fn a_newer_version_costs_what_the_last_listed_one_does() {
        let engine = PricingEngine::embedded();
        let known = total(&engine, "claude-opus-5-6");
        assert!(known > 0.0);
        assert_eq!(total(&engine, "claude-opus-5-7"), known);
        assert_eq!(total(&engine, "big-pickle"), 0.0, "and nothing is made up");
    }

    #[test]
    fn fast_mode_multiplies_every_rate_of_the_models_that_have_it() {
        let engine = PricingEngine::embedded();
        let rates = |model, speed| engine.rates(model, speed, DAY).expect("listed");
        for (model, factor) in [
            ("claude-opus-4-7", 6.0),
            ("claude-opus-4-8", 2.0),
            ("claude-opus-5-6", 2.0),
            ("claude-sonnet-5-6", 1.0),
            ("gpt-5.5", 1.0),
        ] {
            let standard = rates(model, "standard");
            assert_eq!(
                rates(model, "fast"),
                standard.times(factor, factor),
                "{model}"
            );
        }
        assert_eq!(
            rates("claude-opus-4-7-fast", "standard"),
            rates("claude-opus-4-7", "fast"),
        );
    }

    #[test]
    fn a_price_change_counts_from_its_day_on() {
        let engine = PricingEngine::embedded();
        let input = |at| {
            engine
                .rates("gemini-3.8-flash", "standard", at)
                .map(|r| r.input)
        };
        assert_eq!(input("2026-12-31T23:59:59Z"), Some(0.75));
        assert_eq!(input("2027-01-01T00:00:00Z"), Some(1.5));
        let period = |at| engine.price_period(at);
        assert_eq!(period("2026-12-31T23:59:59Z"), period(DAY));
        assert_ne!(period("2027-01-01T00:00:00Z"), period(DAY));
    }

    #[test]
    fn an_alias_gives_a_model_the_price_of_another() {
        let dir = std::env::temp_dir().join(format!("stax-aliases-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        std::fs::write(
            dir.join("config.json"),
            r#"{"model_aliases": {"my-proxy": "claude-opus-5-6", "loop": "loop", "bad": 1}}"#,
        )
        .expect("write");
        let engine = PricingEngine::embedded();
        assert_eq!(total(&engine, "my-proxy"), 0.0);
        let engine = engine.with_aliases(configured_aliases(&dir));
        std::fs::remove_dir_all(&dir).expect("clean up");
        assert_eq!(
            total(&engine, "my-proxy"),
            total(&engine, "claude-opus-5-6")
        );
        assert_eq!(total(&engine, "loop"), 0.0);
        assert!(configured_aliases(&dir).is_empty(), "no file, no aliases");
    }

    #[test]
    fn format_dollars_bands() {
        assert_eq!(format_dollars(1234.5), "$1,234");
        assert_eq!(format_dollars(1_234_567.0), "$1,234,567");
        assert_eq!(format_dollars(100.0), "$100");
        assert_eq!(format_dollars(99.999), "$100.00");
        assert_eq!(format_dollars(1.0), "$1.00");
        assert_eq!(format_dollars(0.9999), "$1.000");
        assert_eq!(format_dollars(0.01), "$0.010");
        assert_eq!(format_dollars(0.009_99), "$0.0100");
        assert_eq!(format_dollars(0.0), "$0.0000");
        // The `$` precedes the sign, faithfully.
        assert_eq!(format_dollars(-5.0), "$-5.00");
        assert_eq!(format_dollars(-1234.0), "$-1,234");
    }
}

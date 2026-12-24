//! What many requests used, to price on another model.
//!
//! Some models cost more from a prompt length on, each from its own. So the
//! requests are added up by those lengths, and the sums cost on any model what
//! the requests would have cost there one by one. Only what a later line of a
//! reply adds to its output counts as a request of its own, without a prompt.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use rusqlite::{Connection, Params};

use super::{PricingEngine, Tokens};

/// The tokens of many requests.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Usage {
    /// How long a prompt was at least, and what the requests with one of that
    /// length used, up to the next length that matters to a price.
    by_prompt: Vec<(i64, Tokens)>,
}

impl Usage {
    /// What the rows of `usage_events` used that `filter`, an SQL `WHERE` clause
    /// or nothing, leaves.
    ///
    /// # Errors
    /// SQLite failures.
    pub fn of(
        conn: &Connection,
        engine: &PricingEngine,
        filter: &str,
        params: impl Params,
    ) -> rusqlite::Result<Self> {
        let models = engine.models().iter();
        let lengths: BTreeSet<i64> = models.filter_map(|m| Some(m.long?.above)).collect();
        let lengths: Vec<i64> = lengths.into_iter().collect();
        let mut step = "0".to_owned();
        for above in &lengths {
            let _ = write!(
                step,
                " + (input_tokens + cache_create_tokens + cache_read_tokens > {above})"
            );
        }
        let by_prompt = conn
            .prepare(&format!(
                "SELECT {step} AS step, SUM(input_tokens), SUM(output_tokens), \
                        SUM(cache_create_tokens), SUM(cache_read_tokens), \
                        SUM(cache_create_1h_tokens) \
                   FROM usage_events {filter} GROUP BY step"
            ))?
            .query_map(params, |row| {
                let step: u32 = row.get(0)?;
                let shortest = step.checked_sub(1).map_or(0, |at| lengths[at as usize] + 1);
                let used = Tokens::new(row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?);
                Ok((shortest, used.with_1h(row.get(5)?)))
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Self { by_prompt })
    }

    /// All of it.
    #[must_use]
    pub fn total(&self) -> Tokens {
        let mut total = Tokens::default();
        for (_, tokens) in &self.by_prompt {
            total += *tokens;
        }
        total
    }

    /// What it costs on `model`, at the prices of the day `at`.
    #[must_use]
    pub fn cost(&self, engine: &PricingEngine, model: &str, speed: &str, at: &str) -> f64 {
        self.by_prompt
            .iter()
            .map(|(prompt, tokens)| engine.cost_with_prompt(*prompt, tokens, model, speed, at))
            .map(|cost| cost.total_cost)
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sums_cost_what_the_requests_do_on_every_model() {
        let conn = Connection::open_in_memory().unwrap();
        stax_core::schema::apply(&conn).unwrap();
        conn.execute_batch("PRAGMA foreign_keys = OFF").unwrap();
        let requests = [
            Tokens::new(10, 500, 2_000, 97_990),
            Tokens::new(10, 500, 2_000, 97_991).with_1h(1_500),
            Tokens::new(0, 40, 0, 199_999),
            Tokens::new(0, 40, 0, 200_000),
            Tokens::new(200_001, 40, 0, 0),
            Tokens::new(5, 900, 0, 271_996),
            Tokens::new(0, 1_000, 700_000, 250_000).with_1h(700_000),
        ];
        for (at, used) in (0..).zip(&requests) {
            conn.execute(
                "INSERT INTO usage_events (ts, day, project_id, session_id, provider, model, \
                     source_message_fk, input_tokens, output_tokens, cache_create_tokens, \
                     cache_read_tokens, cache_create_1h_tokens, cost_usd, cost_source, role) \
                 VALUES ('t', 'd', ?, 's', 'claude', 'm', ?, ?, ?, ?, ?, ?, 0, 'rate_card', \
                         'assistant')",
                rusqlite::params![
                    at / 4,
                    at as i64,
                    used.input,
                    used.output,
                    used.cache_creation,
                    used.cache_read,
                    used.cache_creation_1h
                ],
            )
            .unwrap();
        }
        let engine = PricingEngine::embedded();
        let of = |filter: &str| Usage::of(&conn, &engine, filter, []).unwrap();
        for (used, requests) in [
            (of(""), &requests[..]),
            (of("WHERE project_id = 1"), &requests[4..]),
            (of("WHERE project_id = 2"), &[]),
        ] {
            let mut total = Tokens::default();
            requests.iter().for_each(|tokens| total += *tokens);
            assert_eq!(used.total(), total);
            for model in engine.models() {
                let at = "2026-12-23";
                let one_by_one: f64 = requests
                    .iter()
                    .map(|tokens| engine.request_cost(tokens, &model.ids[0], "standard", at))
                    .map(|cost| cost.total_cost)
                    .sum();
                let sums = used.cost(&engine, &model.ids[0], "standard", at);
                assert!((sums - one_by_one).abs() < 1e-9, "{}: {sums}", model.name);
            }
        }
    }
}

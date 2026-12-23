//! Grok (the xAI `grok` CLI).
//!
//! The CLI records **no** token counts anywhere, so every row estimates from
//! `len(content_text) // 4` on the OUTPUT side (Kiro estimates onto input; the
//! difference is deliberate — these are the model's own words) and stamps
//! `estimated`. Its input is not in the log either, so what a Grok session cost
//! reads far too low.

use super::base::{CostSource, EventSpec, NormalizeContext, Normalizer, UsageEvent};
use super::row::{MsgRow, PyRaise, int_or_zero, str_or_empty};
use super::text::{estimate_from_text, extras_from_payload};

const DEFAULT_MODEL: &str = "grok-build";
const BILLABLE_ROLES: [&str; 2] = ["assistant", "reasoning"];
const RAW_EXTRAS_FIELDS: [&str; 6] = [
    "id",
    "model_id",
    "model_fingerprint",
    "status",
    "synthetic_reason",
    "tool_call_id",
];

/// The `grok` normalizer.
#[derive(Debug, Clone, Copy, Default)]
pub struct GrokNormalizer;

impl Normalizer for GrokNormalizer {
    fn provider_name(&self) -> &'static str {
        "grok"
    }

    fn normalize(&self, ctx: &NormalizeContext, row: &MsgRow) -> Result<Vec<UsageEvent>, PyRaise> {
        let role = str_or_empty(row, "role");
        // `reasoning` and `assistant` are the model's billable turns; `bot` is
        // accepted for parity with the Kiro source shape.
        if !BILLABLE_ROLES.contains(&role.as_str()) && role != "bot" {
            return Ok(Vec::new());
        }

        let text = str_or_empty(row, "content_text");
        let input_tokens = int_or_zero(row, "input_tokens")?;
        let mut output_tokens = int_or_zero(row, "output_tokens")?;
        if input_tokens == 0 && output_tokens == 0 {
            if text.is_empty() {
                // Encrypted reasoning / empty tool-call turn — nothing to bill.
                return Ok(Vec::new());
            }
            output_tokens = estimate_from_text(&text);
        }

        if input_tokens == 0 && output_tokens == 0 {
            return Ok(Vec::new());
        }

        let model = match str_or_empty(row, "model") {
            empty if empty.is_empty() => DEFAULT_MODEL.to_string(),
            model => model,
        };

        Ok(vec![
            self.build_event(
                ctx,
                row,
                // `reasoning_tokens` stays 0: Grok's chain-of-thought is stored
                // `encrypted_content` and never decrypted, so its length — and its
                // token count — is unmeasurable. Nothing to attribute, even though
                // the model plainly reasons.
                EventSpec::new(input_tokens, output_tokens, 0, 0, CostSource::Estimated)
                    .model(model)
                    .raw_extras(extras_from_payload(row.get("raw_json"), &RAW_EXTRAS_FIELDS)),
            ),
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::normalize::test_support::{assistant_row, ctx};
    use stax_core::queries::pyjson::Value as PyValue;

    fn grok_row() -> MsgRow {
        assistant_row("grok", "grok-build").with("content_text", PyValue::Str("x".repeat(400)))
    }

    #[test]
    fn estimation_lands_on_the_output_side() {
        let events = GrokNormalizer.normalize(&ctx(), &grok_row()).unwrap();
        assert_eq!((events[0].input_tokens, events[0].output_tokens), (0, 100));
        assert_eq!(events[0].cost_source, CostSource::Estimated);
        assert_eq!(events[0].reasoning_tokens, 0);
    }

    #[test]
    fn a_grok_model_costs_what_xai_charges() {
        // 100 estimated output tokens at $2 a million, the price of Grok Build.
        let events = GrokNormalizer.normalize(&ctx(), &grok_row()).unwrap();
        assert_eq!(events[0].cost_usd, 0.0002);
        let row = grok_row().with("model", PyValue::Str("grok-4.7-build".into()));
        let events = GrokNormalizer.normalize(&ctx(), &row).unwrap();
        assert_eq!(events[0].cost_usd, 0.0006);
        assert_eq!(events[0].cost_source, CostSource::Estimated);
    }

    #[test]
    fn reasoning_and_bot_rows_are_billable_but_user_and_tool_are_not() {
        for role in ["assistant", "reasoning", "bot"] {
            let row = grok_row().with("role", PyValue::Str(role.into()));
            assert_eq!(GrokNormalizer.normalize(&ctx(), &row).unwrap().len(), 1);
        }
        for role in ["user", "tool", "system", ""] {
            let row = grok_row().with("role", PyValue::Str(role.into()));
            assert!(GrokNormalizer.normalize(&ctx(), &row).unwrap().is_empty());
        }
    }

    #[test]
    fn an_encrypted_reasoning_turn_has_no_text_and_yields_nothing() {
        let row = grok_row()
            .with("role", PyValue::Str("reasoning".into()))
            .with("content_text", PyValue::Str(String::new()));
        assert!(GrokNormalizer.normalize(&ctx(), &row).unwrap().is_empty());
    }
}

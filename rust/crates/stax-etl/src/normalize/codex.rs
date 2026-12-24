//! Codex (OpenAI).
//!
//! OpenAI counts as input also what came from the cache, and as output what the
//! model reasoned. The reader takes the cached part out of the input as it fills
//! in the columns, so these are what each price is for. The reasoning stays in the
//! output, which is how it is billed, and is noted beside it.

use stax_core::queries::pyjson::Value as PyValue;

use super::base::{EventSpec, NormalizeContext, Normalizer, UsageEvent};
use super::row::{
    MsgRow, PyRaise, as_dict, int_or_zero, int_or_zero_value, safe_load_raw, str_or_empty,
};

/// The `codex` normalizer.
#[derive(Debug, Clone, Copy, Default)]
pub struct CodexNormalizer;

impl Normalizer for CodexNormalizer {
    fn provider_name(&self) -> &'static str {
        "codex"
    }

    fn normalize(&self, ctx: &NormalizeContext, row: &MsgRow) -> Result<Vec<UsageEvent>, PyRaise> {
        let model = str_or_empty(row, "model");
        if str_or_empty(row, "role") != "assistant" || model.is_empty() {
            return Ok(Vec::new());
        }
        let count = |column: &str| int_or_zero(row, column);
        let spec = EventSpec::new(
            count("input_tokens")?,
            count("output_tokens")?,
            count("cache_read_tokens")?,
            count("cache_create_tokens")?,
            ctx.price_source(&model),
        );
        let counted = [
            spec.input_tokens,
            spec.output_tokens,
            spec.cache_read_tokens,
            spec.cache_create_tokens,
        ];
        if counted == [0; 4] {
            return Ok(Vec::new());
        }
        let spec = spec.reasoning(reasoning(row)?).model(model);
        Ok(vec![self.build_event(ctx, row, spec)])
    }
}

/// How much of the output was reasoning. Messages stored by earlier builds don't say.
fn reasoning(row: &MsgRow) -> Result<i64, PyRaise> {
    let line = safe_load_raw(row.get("raw_json"));
    let message = line.as_ref().and_then(|line| as_dict(line.get("message")));
    let usage = message.and_then(|message| as_dict(message.get("usage")));
    let tokens: Option<&PyValue> = usage.and_then(|usage| usage.get("reasoning_output_tokens"));
    int_or_zero_value(tokens)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::normalize::test_support::{assistant_row, ctx};

    fn row() -> MsgRow {
        let columns = [
            ("input_tokens", 600),
            ("output_tokens", 200),
            ("cache_read_tokens", 400),
            ("cache_create_tokens", 7),
        ];
        columns
            .into_iter()
            .fold(assistant_row("codex", "gpt-5"), |row, (name, tokens)| {
                row.with(name, PyValue::Int(tokens))
            })
    }

    fn events(row: &MsgRow) -> Vec<UsageEvent> {
        CodexNormalizer.normalize(&ctx(), row).unwrap()
    }

    #[test]
    fn the_columns_are_billed_and_the_reasoning_is_noted() {
        let usage = r#"{"type": "assistant", "message": {"usage": {
            "input_tokens": 600, "output_tokens": 200, "reasoning_output_tokens": 50}}}"#;
        let with = row().with("raw_json", PyValue::Str(usage.to_owned()));
        let events = events(&with);
        assert_eq!(events.len(), 1);
        let event = &events[0];
        assert_eq!((event.input_tokens, event.output_tokens), (600, 200));
        assert_eq!(
            (event.cache_read_tokens, event.cache_create_tokens),
            (400, 7)
        );
        assert_eq!(event.reasoning_tokens, 50);
        assert_eq!(event.model, "gpt-5");
    }

    #[test]
    fn a_line_stored_by_an_earlier_build_is_billed_all_the_same() {
        let line = r#"{"type": "response_item", "payload": {"type": "message"}}"#;
        let events = events(&row().with("raw_json", PyValue::Str(line.to_owned())));
        assert_eq!(
            (events[0].output_tokens, events[0].reasoning_tokens),
            (200, 0)
        );
    }

    #[test]
    fn only_replies_that_took_tokens_of_a_model_are_billed() {
        assert!(events(&row().with("model", PyValue::Null)).is_empty());
        assert!(events(&row().with("role", PyValue::Str("tool".to_owned()))).is_empty());
        assert!(events(&assistant_row("codex", "gpt-5")).is_empty());
    }
}

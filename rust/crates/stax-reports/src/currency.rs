//! The `currency` block on every response that carries a cost.
//!
//! Amounts are US dollars. Showing them in another currency takes exchange
//! rates, and nothing here fetches any, so a settings file that asks for one
//! gets dollars that say they are dollars, and the reason.

use serde_json::{Map, Value};

/// The one currency there is.
pub const USD: &str = "USD";

/// `{code, symbol, rate_from_usd, warning}`, in that order. `configured` is what
/// the settings ask for.
#[must_use]
pub fn active_currency_payload(configured: &str) -> Value {
    let asked = configured.trim().to_ascii_uppercase();
    let warning = if asked != USD && is_iso_code(&asked) {
        Value::from(format!(
            "Costs are in US dollars. There are no exchange rates here to show them in {asked}."
        ))
    } else {
        Value::Null
    };
    let mut payload = Map::new();
    payload.insert("code".to_owned(), Value::from(USD));
    payload.insert("symbol".to_owned(), Value::from("$"));
    payload.insert("rate_from_usd".to_owned(), Value::from(1.0_f64));
    payload.insert("warning".to_owned(), warning);
    Value::Object(payload)
}

/// Three letters.
fn is_iso_code(code: &str) -> bool {
    code.len() == 3 && code.bytes().all(|b| b.is_ascii_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dollars_are_dollars() {
        for configured in ["USD", "usd", "", "us", "euros"] {
            assert_eq!(
                stax_memory::pyjson::dumps_http(&active_currency_payload(configured)),
                r#"{"code":"USD","symbol":"$","rate_from_usd":1.0,"warning":null}"#
            );
        }
    }

    #[test]
    fn another_currency_gets_dollars_and_the_reason() {
        let payload = active_currency_payload("gbp");
        assert_eq!(payload["code"], USD);
        assert_eq!(payload["rate_from_usd"], 1.0);
        assert!(payload["warning"].as_str().unwrap().contains("GBP"));
    }
}

//! The price table, `assets/data/models.toml`, read and checked.
//!
//! The table is compiled in, so an entry that cannot be used is a mistake in the
//! repo: loading fails and names it, instead of pricing the model at nothing.

use std::collections::HashSet;
use std::fmt;
use std::path::Path;

use super::Rates;
use super::toml_lite::{self, Table, Value};

/// What a model costs from one day on.
#[derive(Debug, Clone, PartialEq)]
pub struct Price {
    /// The first day, `YYYY-MM-DD`. Empty for a model's first price.
    pub from: String,
    /// Dollars per million tokens.
    pub rates: Rates,
}

/// What a request costs more when its prompt is long.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Long {
    /// It is when it has more tokens than this, cached ones included.
    pub above: i64,
    /// What that multiplies every price of what is sent by.
    pub input: f64,
    /// What it multiplies the price of the output by.
    pub output: f64,
}

/// One `[[model]]` entry: the names of a model and what it costs.
#[derive(Debug, Clone, PartialEq)]
pub struct Model {
    /// What people call it.
    pub name: String,
    /// The names agents log for it, in lower case.
    pub ids: Vec<String>,
    /// Who offers it, if that is a model they have people use today.
    pub vendor: Option<String>,
    /// What fast mode multiplies every price by; 1 without one.
    pub fast: f64,
    /// Its prices for long prompts, when they are others.
    pub long: Option<Long>,
    /// Its prices, oldest first. Never empty.
    pub prices: Vec<Price>,
}

impl Model {
    /// The rates in effect at `at`, a date or a timestamp.
    #[must_use]
    pub fn rates_at(&self, at: &str) -> Rates {
        let price = self.prices.iter().rfind(|price| price.from.as_str() <= at);
        price.unwrap_or(&self.prices[0]).rates
    }
}

/// The price table.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Manifest {
    checked: String,
    models: Vec<Model>,
}

/// Why a price table did not load.
#[derive(Debug)]
pub enum ManifestError {
    /// The file could not be read.
    Io(std::io::Error),
    /// The file is not TOML.
    Toml(toml_lite::TomlError),
    /// An entry cannot be used.
    Entry(String),
}

impl fmt::Display for ManifestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "reading models.toml: {e}"),
            Self::Toml(e) => write!(f, "parsing models.toml: {e}"),
            Self::Entry(what) => write!(f, "models.toml: {what}"),
        }
    }
}

impl std::error::Error for ManifestError {}

impl Manifest {
    /// Load the table at `path`.
    ///
    /// # Errors
    /// When the file cannot be read, is not TOML or has an unusable entry.
    pub fn load(path: &Path) -> Result<Self, ManifestError> {
        Self::parse(&std::fs::read_to_string(path).map_err(ManifestError::Io)?)
    }

    /// Read a table from its text.
    ///
    /// # Errors
    /// When the text is not TOML or has an unusable entry.
    pub fn parse(text: &str) -> Result<Self, ManifestError> {
        let doc = toml_lite::parse(text).map_err(ManifestError::Toml)?;
        let mut seen = HashSet::new();
        let mut models = Vec::new();
        for entry in doc.array("model").unwrap_or_default() {
            let model = read_model(entry).map_err(ManifestError::Entry)?;
            for id in &model.ids {
                if !seen.insert(id.clone()) {
                    return Err(ManifestError::Entry(format!("{id} is listed twice")));
                }
            }
            models.push(model);
        }
        let checked = doc.get("checked").and_then(Value::as_str);
        Ok(Self {
            checked: checked.unwrap_or_default().to_owned(),
            models,
        })
    }

    /// The day the prices were last compared with the vendors' own pages.
    #[must_use]
    pub fn checked(&self) -> &str {
        &self.checked
    }

    /// Every model, in file order.
    #[must_use]
    pub fn models(&self) -> &[Model] {
        &self.models
    }
}

fn read_model(entry: &Table) -> Result<Model, String> {
    let ids: Vec<String> = entry
        .get("ids")
        .and_then(Value::as_array)
        .unwrap_or_default()
        .iter()
        .filter_map(|id| Some(id.as_str()?.to_owned()))
        .collect();
    let Some(name) = ids.first() else {
        return Err("a model without ids".to_owned());
    };
    if let Some(id) = ids.iter().find(|id| **id != id.to_lowercase()) {
        return Err(format!("{id} is not in lower case"));
    }
    let mut prices: Vec<Price> = Vec::new();
    for row in entry.array("price").unwrap_or_default() {
        let rate = |key: &str| {
            row.get(key)
                .and_then(Value::as_number)
                .ok_or_else(|| format!("{name} has a price without `{key}`"))
        };
        let from = row.get("from").and_then(Value::as_str).unwrap_or_default();
        if from.is_empty() != prices.is_empty()
            || prices.last().is_some_and(|last| last.from.as_str() >= from)
        {
            return Err(format!("{name}: prices go oldest first, each with a date"));
        }
        prices.push(Price {
            from: from.to_owned(),
            rates: Rates {
                input: rate("input")?,
                output: rate("output")?,
                cache_write: rate("cache_write")?,
                cache_write_1h: rate("cache_write_1h").or_else(|_| rate("cache_write"))?,
                cache_read: rate("cache_read")?,
            },
        });
    }
    if prices.is_empty() {
        return Err(format!("{name} has no price"));
    }
    let text = |key: &str| Some(entry.get(key)?.as_str()?.to_owned());
    let number = |key: &str| entry.get(key).and_then(Value::as_number);
    let long = match (
        number("long_prompt"),
        number("long_input"),
        number("long_output"),
    ) {
        (None, None, None) => None,
        #[allow(clippy::cast_possible_truncation)]
        (Some(above), Some(input), Some(output)) => Some(Long {
            above: above as i64,
            input,
            output,
        }),
        _ => {
            return Err(format!(
                "{name}: long_prompt, long_input and long_output go together"
            ));
        }
    };
    Ok(Model {
        name: text("name").unwrap_or_else(|| name.clone()),
        vendor: text("vendor"),
        fast: number("fast").unwrap_or(1.0),
        long,
        ids,
        prices,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRICE: &str = "[[model.price]]\ninput = 1\noutput = 5\ncache_write = 1\ncache_read = 0.1";

    fn error(text: &str) -> String {
        Manifest::parse(text).expect_err("unusable").to_string()
    }

    #[test]
    fn an_event_costs_what_its_own_day_did() {
        let table = Manifest::parse(&format!(
            "[[model]]\nids = [\"m\"]\n{PRICE}\n\
             [[model.price]]\nfrom = \"2027-01-01\"\n\
             input = 2\noutput = 10\ncache_write = 2.5\ncache_read = 0.2"
        ))
        .expect("parses");
        let model = &table.models()[0];
        assert_eq!((model.fast, model.long), (1.0, None));
        for (at, input) in [
            ("2026-12-31T23:59:59.999Z", 1.0),
            ("2027-01-01", 2.0),
            ("2027-01-01T00:00:00Z", 2.0),
            ("2028-06-01", 2.0),
            ("", 1.0),
        ] {
            assert_eq!(model.rates_at(at).input, input, "{at}");
        }
    }

    #[test]
    fn a_mistake_in_the_table_is_named() {
        assert_eq!(
            error("[[model]]\nname = \"M\""),
            "models.toml: a model without ids"
        );
        assert_eq!(
            error("[[model]]\nids = [\"m\"]"),
            "models.toml: m has no price"
        );
        assert_eq!(
            error(&format!("[[model]]\nids = [\"M\"]\n{PRICE}")),
            "models.toml: M is not in lower case"
        );
        assert_eq!(
            error("[[model]]\nids = [\"m\"]\n[[model.price]]\ninput = 1\noutput = \"free\""),
            "models.toml: m has a price without `output`"
        );
        let twice = format!("[[model]]\nids = [\"m\"]\n{PRICE}\n");
        assert_eq!(error(&twice.repeat(2)), "models.toml: m is listed twice");
        assert_eq!(
            error(&format!(
                "[[model]]\nids = [\"m\"]\nlong_prompt = 200000\n{PRICE}"
            )),
            "models.toml: m: long_prompt, long_input and long_output go together"
        );
        let undated = "models.toml: m: prices go oldest first, each with a date";
        assert_eq!(error(&format!("{twice}{PRICE}")), undated);
        let dated = PRICE.replace("input", "from = \"2027-01-01\"\ninput");
        assert_eq!(error(&format!("{twice}{dated}\n{dated}")), undated);
    }
}

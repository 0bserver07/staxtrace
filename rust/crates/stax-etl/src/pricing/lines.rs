//! Which listed model a logged name means.
//!
//! Agents spell one model many ways: `claude-opus-4-8`, `claude-opus-4.8`,
//! `us.anthropic.claude-opus-4-8-v1:0`, `claude-4.8-opus-high-thinking`. A name is
//! read as a line and a version, and finds the listed name that has the same two.
//!
//! A version newer than any listed one gets the price of the closest earlier one
//! of its line, so what a new model does is not free until the next release of
//! staxtrace lists it. A line without an earlier listed version has no price.

use std::collections::{HashMap, HashSet};

/// Words that say how a model was run or packaged, not which one it is.
const NO_MODEL: [&str; 10] = [
    "latest", "preview", "exp", "thinking", "none", "minimal", "low", "medium", "high", "xhigh",
];

/// More of them, unless the table has a model by that name: `qwen3.8-max` is
/// one, `gpt-5.6-sol-max` is GPT-5.6 Sol at its highest effort.
const MAYBE: [&str; 2] = ["fast", "max"];

/// What the table has for a name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Found<'a> {
    /// The listed name whose price applies.
    pub id: &'a str,
    /// Whether that is the same model, not an earlier version of it.
    pub same: bool,
    /// Whether the name asks for the model's fast mode.
    pub fast: bool,
}

/// The names of a price table, by line and version.
#[derive(Debug, Clone, Default)]
pub struct Lines {
    ids: HashSet<String>,
    lines: HashMap<String, Vec<(Vec<u32>, String)>>,
}

impl Lines {
    /// Index the names of a table. The first of a line and version is the one
    /// other spellings find.
    #[must_use]
    pub fn new<'a>(ids: impl IntoIterator<Item = &'a str>) -> Self {
        let mut found = Self::default();
        for id in ids {
            let (words, version) = words_and_version(id);
            let versions = found.lines.entry(words.join("-")).or_default();
            if !versions.iter().any(|(listed, _)| *listed == version) {
                versions.push((version, id.to_owned()));
            }
            found.ids.insert(id.to_owned());
        }
        for versions in found.lines.values_mut() {
            versions.sort();
        }
        found
    }

    /// The listed model `name` means, or the one that gives it a price.
    #[must_use]
    pub fn find(&self, name: &str) -> Option<Found<'_>> {
        if let Some(id) = self.ids.get(name) {
            let (same, fast) = (true, false);
            return Some(Found { id, same, fast });
        }
        let name = name.trim().to_lowercase();
        if let Some(id) = self.ids.get(&name) {
            let (same, fast) = (true, false);
            return Some(Found { id, same, fast });
        }
        let (mut words, version) = words_and_version(&name);
        let mut fast = false;
        loop {
            if let Some((id, same)) = self.at_or_before(&words.join("-"), &version) {
                return Some(Found { id, same, fast });
            }
            let extra = words.iter().rposition(|word| MAYBE.contains(word))?;
            fast |= words.remove(extra) == "fast";
        }
    }

    fn at_or_before(&self, line: &str, version: &[u32]) -> Option<(&str, bool)> {
        let versions = self.lines.get(line)?;
        let (listed, id) = versions
            .iter()
            .rfind(|(listed, _)| listed.as_slice() <= version)?;
        Some((id, listed == version))
    }
}

/// The words of a name and its version: `claude-opus-5-6` is 5.6 of
/// `claude`, `opus`.
///
/// The version is the first run of small numbers. Longer ones are dates, and the
/// numbers after them belong to those. What stands before the last `/` or
/// Bedrock's `anthropic.` is who served the model, and what follows a `:`, `[` or
/// `@` is a revision, a tag or a context size. The tag `free` counts as a word: a
/// provider's free copy of a model does not cost what the model does.
fn words_and_version(name: &str) -> (Vec<&str>, Vec<u32>) {
    let name = name.rsplit('/').next().unwrap_or_default();
    let name = name.rsplit("anthropic.").next().unwrap_or_default();
    let end = name.find([':', '[', '@']).unwrap_or(name.len());
    let (name, tag) = name.split_at(end);
    let mut words = Vec::new();
    let mut version = Vec::new();
    let mut version_ended = false;
    for word in name.split(['-', '.', '_', ' ']) {
        let digits = word.strip_prefix('v').unwrap_or(word);
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            version_ended = !version.is_empty();
            if !word.is_empty() && !NO_MODEL.contains(&word) {
                words.push(word);
            }
        } else if digits.len() > 2 {
            version_ended = true;
        } else if digits == word && !version_ended {
            version.extend(digits.parse::<u32>());
        }
    }
    if tag == ":free" {
        words.push("free");
    }
    while version.last() == Some(&0) {
        version.pop();
    }
    (words, version)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pricing::PricingEngine;

    #[test]
    fn a_new_version_is_priced_like_the_one_before_it() {
        let lines = Lines::new([
            "claude-opus-5-6",
            "claude-opus-5-5",
            "claude-opus-5",
            "gpt-6.3-astra",
            "gpt-6.2-sol",
        ]);
        for (name, like) in [
            ("claude-opus-5-7", Some("claude-opus-5-6")),
            ("claude-opus-5-10", Some("claude-opus-5-6")),
            ("claude-opus-6", Some("claude-opus-5-6")),
            ("claude-opus-6-20270301", Some("claude-opus-5-6")),
            ("claude-opus-5-4", Some("claude-opus-5")),
            ("gpt-6.4-astra", Some("gpt-6.3-astra")),
            // No earlier version, and lines the table does not have.
            ("claude-opus-4-6", None),
            ("claude-sonnet-6", None),
            ("claude-opus-6-mini", None),
            ("gpt-7", None),
            ("opus", None),
            ("", None),
        ] {
            let found = lines.find(name);
            assert_eq!(found.map(|f| f.id), like, "{name}");
            assert!(!found.is_some_and(|f| f.same), "{name}");
        }
    }

    /// The spellings the agents staxtrace reads are known to log.
    #[test]
    fn other_spellings_find_their_own_model() {
        let engine = PricingEngine::embedded();
        for (name, id) in [
            ("claude-sonnet-4.5", "claude-sonnet-4-5-20250929"),
            ("claude-sonnet-4-5", "claude-sonnet-4-5-20250929"),
            ("claude-4.5-sonnet-thinking", "claude-sonnet-4-5-20250929"),
            ("anthropic/claude-sonnet-4.5", "claude-sonnet-4-5-20250929"),
            ("claude-4.5-opus-high-thinking", "claude-opus-4-5-20251101"),
            ("claude-opus-4-5@20251101", "claude-opus-4-5-20251101"),
            ("us.anthropic.claude-opus-4-8-v1:0", "claude-opus-4-8"),
            ("openrouter/anthropic/claude-opus-4.6", "claude-opus-4-6"),
            ("claude-opus-5-6[1m]", "claude-opus-5-6"),
            ("claude-opus-5.6-max", "claude-opus-5-6"),
            ("claude-sonnet-4-0", "claude-sonnet-4-20250514"),
            ("claude-3-5-haiku-latest", "claude-3-5-haiku-20241022"),
            ("GLM-5.2", "glm-5.2"),
            ("glm-5.3:cloud", "glm-5.3"),
            ("z-ai/glm-4.5-air", "glm-4.5-air"),
            ("gpt-5-2025-08-07", "gpt-5"),
            ("gpt-5.2-high", "gpt-5.2"),
            ("gpt-5.2-xhigh", "gpt-5.2"),
            ("gpt-5.1-codex-max-high", "gpt-5.1-codex-max"),
            ("gpt-5.6-sol-max", "gpt-5.6-sol"),
            ("gpt-4o-2024-08-06", "gpt-4o"),
            ("gemini-3-pro", "gemini-3-pro-preview"),
            ("gemini-3.0-pro", "gemini-3-pro-preview"),
            ("gemini-2.5-pro-preview-05-06", "gemini-2.5-pro"),
            ("gemini-2.5-flash-preview-09-2025", "gemini-2.5-flash"),
            ("google/gemini-3-flash", "gemini-3-flash-preview"),
            ("grok-4-1-fast", "grok-4.1-fast"),
            ("moonshotai/kimi-k3.1-pro", "kimi-k3.1-pro"),
        ] {
            let found = engine.find(name).map(|f| (f.id, f.same));
            assert_eq!(found, Some((id, true)), "{name}");
        }
    }

    #[test]
    fn a_later_version_in_another_spelling_finds_the_one_before() {
        let engine = PricingEngine::embedded();
        for (name, id) in [
            ("claude-opus-5.7", "claude-opus-5-6"),
            ("eu.anthropic.claude-haiku-6-v1:0", "claude-haiku-5-5"),
            ("gpt-6.4-astra-high", "gpt-6.3-astra"),
            ("grok-4.8-build", "grok-4.7-build"),
            ("composer-3", "composer-2.5"),
        ] {
            let found = engine.find(name).map(|f| (f.id, f.same));
            assert_eq!(found, Some((id, false)), "{name}");
        }
    }

    #[test]
    fn a_name_that_says_nothing_known_has_no_price() {
        let engine = PricingEngine::embedded();
        for name in [
            "big-pickle",
            "deepseek-v4-flash-free",
            "deepseek/deepseek-v4-flash:free",
            "kiro-auto",
            "<synthetic>",
            "N/A",
            "fast",
        ] {
            assert_eq!(engine.find(name), None, "{name}");
        }
    }

    #[test]
    fn a_fast_model_is_its_own_or_the_fast_mode_of_another() {
        let engine = PricingEngine::embedded();
        let find = |name| engine.find(name).map(|f| (f.id, f.fast));
        assert_eq!(
            find("claude-opus-4-7-thinking-xhigh-fast"),
            Some(("claude-opus-4-7", true))
        );
        assert_eq!(find("composer-2-fast"), Some(("composer-2-fast", false)));
        assert_eq!(find("claude-opus-4-7"), Some(("claude-opus-4-7", false)));
    }
}

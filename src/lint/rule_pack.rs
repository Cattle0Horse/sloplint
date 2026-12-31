//! Serde + `toml` parser for declarative `[[rule]]` packs (`schema/rules.schema.json`).

use std::collections::{BTreeMap, HashSet};

use serde::Deserialize;

use super::{
    DeclarativeMatcher, DeclarativeRule, MatchPosition, RuleScope, Severity, StopBoundary,
    WordEntry,
};

pub const RULES_SCHEMA_URL: &str =
    "https://raw.githubusercontent.com/Cattle0Horse/sloplint/main/schema/rules.schema.json";

/// Canonical keys accepted inside a `[[rule]]` table (locked in sync with `schema/rules.schema.json`).
#[doc(hidden)]
pub const RULE_TABLE_KEYS: &[&str] = &[
    "id",
    "severity",
    "scope",
    "at",
    "case-sensitive",
    "words",
    "notes",
    "sequence",
    "max-gap",
    "stop-at",
    "allow-phrases",
    "unless",
    "message",
    "hint",
    "agent-hint",
    "bad",
    "ok",
];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub(crate) struct RawDeclarativeRule {
    pub(crate) id: String,
    pub(crate) severity: Option<Severity>,
    pub(crate) scope: Option<Vec<RuleScope>>,
    pub(crate) at: Option<MatchPosition>,
    pub(crate) case_sensitive: Option<bool>,
    #[serde(default)]
    pub(crate) words: Vec<String>,
    #[serde(default)]
    pub(crate) notes: BTreeMap<String, String>,
    pub(crate) sequence: Option<Vec<String>>,
    pub(crate) max_gap: Option<usize>,
    pub(crate) stop_at: Option<StopBoundary>,
    #[serde(default)]
    pub(crate) allow_phrases: Vec<String>,
    #[serde(default)]
    pub(crate) unless: Vec<String>,
    pub(crate) message: Option<String>,
    pub(crate) hint: Option<String>,
    pub(crate) agent_hint: Option<String>,
    #[serde(default)]
    pub(crate) bad: Vec<String>,
    #[serde(default)]
    pub(crate) ok: Vec<String>,
}

impl RawDeclarativeRule {
    pub(crate) fn into_rule(self) -> Result<DeclarativeRule, String> {
        validate_rule_id(&self.id)?;
        let id = self.id;

        check_no_empty_strings(&id, "words", &self.words)?;
        check_no_empty_strings(&id, "allow-phrases", &self.allow_phrases)?;
        check_no_empty_strings(&id, "unless", &self.unless)?;
        check_no_empty_strings(&id, "bad", &self.bad)?;
        check_no_empty_strings(&id, "ok", &self.ok)?;
        if self.notes.keys().any(String::is_empty) {
            return Err(format!(
                "rule `{id}`: `[rule.notes]` cannot have empty keys"
            ));
        }
        if let Some(ref msg) = self.message
            && msg.trim().is_empty()
        {
            return Err(format!("rule `{id}`: `message` cannot be empty"));
        }

        let has_words = !self.words.is_empty() || !self.notes.is_empty();
        let has_sequence = self.sequence.is_some();

        if has_words && has_sequence {
            return Err(format!(
                "rule `{id}` cannot combine `words`/`notes` with `sequence`"
            ));
        }
        if !has_words && !has_sequence {
            return Err(format!(
                "rule `{id}` must specify `words`, `notes`, or `sequence`"
            ));
        }
        if has_words && (self.max_gap.is_some() || self.stop_at.is_some()) {
            return Err(format!(
                "rule `{id}` uses `max-gap` or `stop-at`, which only apply to `sequence` rules"
            ));
        }

        let case_sensitive = self.case_sensitive.unwrap_or(true);
        let matcher = if let Some(tokens) = self.sequence {
            check_no_empty_strings(&id, "sequence", &tokens)?;
            if tokens.len() < 2 {
                return Err(format!(
                    "rule `{id}`: `sequence` must contain at least 2 tokens"
                ));
            }
            DeclarativeMatcher::Sequence {
                tokens,
                max_gap: self.max_gap.unwrap_or(32),
                stop_at: self.stop_at.unwrap_or(StopBoundary::Sentence),
                case_sensitive,
            }
        } else {
            let mut entries = Vec::new();
            let mut seen = HashSet::new();
            for word in self.words {
                if seen.insert(word.clone()) {
                    let note = self.notes.get(&word).filter(|s| !s.is_empty()).cloned();
                    entries.push(WordEntry { term: word, note });
                }
            }
            for (term, raw_note) in self.notes {
                if seen.insert(term.clone()) {
                    let note = (!raw_note.is_empty()).then_some(raw_note);
                    entries.push(WordEntry { term, note });
                }
            }
            DeclarativeMatcher::Words {
                entries,
                case_sensitive,
            }
        };

        let scopes = match self.scope {
            Some(list) => {
                if list.is_empty() {
                    return Err(format!("rule `{id}`: `scope` cannot be empty"));
                }
                let mut dedup = Vec::with_capacity(list.len());
                for s in list {
                    if !dedup.contains(&s) {
                        dedup.push(s);
                    }
                }
                dedup
            }
            None => vec![RuleScope::Prose, RuleScope::Comment],
        };

        Ok(DeclarativeRule {
            id,
            severity: self.severity.unwrap_or(Severity::Error),
            scopes,
            position: self.at.unwrap_or(MatchPosition::Any),
            matcher,
            allow_phrases: self.allow_phrases,
            unless: self.unless,
            message: self.message,
            hint: self.hint,
            agent_hint: self.agent_hint,
            bad: self.bad,
            ok: self.ok,
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRulesFile {
    rule: Vec<RawDeclarativeRule>,
}

/// Parses a standalone external rule pack TOML file (`schema/rules.schema.json`).
pub fn parse_rules_file(input: &str) -> Result<Vec<DeclarativeRule>, String> {
    let body = input.strip_prefix('\u{FEFF}').unwrap_or(input);
    let parsed: RawRulesFile = toml::from_str(body).map_err(|err| err.to_string())?;
    if parsed.rule.is_empty() {
        return Err("rules file must define at least one `[[rule]]`".to_string());
    }

    let mut rules = Vec::with_capacity(parsed.rule.len());
    let mut seen_ids = HashSet::new();
    for raw in parsed.rule {
        let rule = raw.into_rule()?;
        if !seen_ids.insert(rule.id.clone()) {
            return Err(format!("duplicate rule id `{}` in rules file", rule.id));
        }
        rules.push(rule);
    }
    Ok(rules)
}

fn check_no_empty_strings(id: &str, field: &str, list: &[String]) -> Result<(), String> {
    if list.iter().any(String::is_empty) {
        return Err(format!(
            "rule `{id}`: `{field}` cannot contain empty strings"
        ));
    }
    Ok(())
}

fn validate_rule_id(id: &str) -> Result<(), String> {
    if id.is_empty() {
        return Err("`rule.id` cannot be empty".to_string());
    }
    if id == "*" {
        return Err("`rule.id` cannot be `*` (reserved wildcard)".to_string());
    }
    let valid = id
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
    if !valid || !id.as_bytes()[0].is_ascii_lowercase() {
        return Err(format!(
            "invalid `rule.id` `{id}` (must start with lowercase ASCII letter and contain only `a-z`, `0-9`, `-`, `_`)"
        ));
    }
    Ok(())
}

/// Returns `" (did you mean `<candidate>`?)"` when `input` is close to a known candidate.
pub(crate) fn format_did_you_mean(input: &str, candidates: &[&str]) -> String {
    suggest_closest(input, candidates)
        .map(|best| format!(" (did you mean `{best}`?)"))
        .unwrap_or_default()
}

fn suggest_closest<'a>(input: &str, candidates: &[&'a str]) -> Option<&'a str> {
    let max_dist = if input.len() <= 4 { 1 } else { 3 };
    let mut best: Option<(&'a str, usize)> = None;
    for &candidate in candidates {
        let dist = edit_distance(input, candidate);
        if dist <= max_dist && best.is_none_or(|(_, best_dist)| dist < best_dist) {
            best = Some((candidate, dist));
        }
    }
    best.map(|(cand, _)| cand)
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b_chars.len()).collect();
    let mut curr = vec![0; b_chars.len() + 1];
    for (i, &ac) in a_chars.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &bc) in b_chars.iter().enumerate() {
            let cost = usize::from(ac != bc);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b_chars.len()]
}

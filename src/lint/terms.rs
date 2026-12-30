//! Pure TOML `[terms]` and `words` dictionary parser and shared TOML primitives.

use std::collections::{HashMap, HashSet};

use super::BannedTerm;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TermsDictionary {
    pub terms: Vec<BannedTerm>,
    pub allow_phrases: Vec<String>,
}

/// Parses a standalone term dictionary file supporting top-level `words = [...]`,
/// `allow-phrases = [...]`, and/or `[terms]` (`"term" = "optional note"`).
pub fn parse_terms_dictionary(input: &str) -> Result<TermsDictionary, String> {
    let mut section = "";
    let mut saw_any = false;
    let mut saw_terms_table = false;
    let mut saw_words_key = false;
    let mut saw_allow_phrases_key = false;
    let mut plain_words: Vec<String> = Vec::new();
    let mut allow_phrases: Vec<String> = Vec::new();
    let mut mapped_terms: Vec<BannedTerm> = Vec::new();
    let mut seen_mapped_keys: HashSet<String> = HashSet::new();

    let lines: Vec<&str> = input
        .strip_prefix('\u{FEFF}')
        .unwrap_or(input)
        .lines()
        .collect();

    let mut idx = 0;
    while idx < lines.len() {
        let line_no = idx + 1;
        let line = strip_toml_comment(lines[idx]).trim();
        if line.is_empty() {
            idx += 1;
            continue;
        }
        if line.starts_with('[') {
            if !line.ends_with(']') || line.starts_with("[[") {
                return Err(format!("line {line_no}: invalid table header `{line}`"));
            }
            let table = line[1..line.len() - 1].trim();
            if table != "terms" {
                return Err(format!(
                    "line {line_no}: unknown table `[{table}]` (expected `[terms]`)"
                ));
            }
            if saw_terms_table {
                return Err(format!("line {line_no}: duplicate table `[terms]`"));
            }
            saw_terms_table = true;
            section = "terms";
            saw_any = true;
            idx += 1;
            continue;
        }

        if section == "terms" {
            let (term, note) = parse_term_assignment(line, line_no)?;
            if !seen_mapped_keys.insert(term.clone()) {
                return Err(format!(
                    "line {line_no}: duplicate term `{term}` in `[terms]`"
                ));
            }
            mapped_terms.push(BannedTerm { term, note });
            idx += 1;
            continue;
        }

        // Top-level keys: only `words = [...]` and `allow-phrases = [...]` are permitted outside `[terms]`.
        let Some((raw_key, raw_rhs)) = line.split_once('=') else {
            return Err(format!(
                "line {line_no}: expected `words = [...]`, `allow-phrases = [...]`, or `[terms]` table"
            ));
        };
        let key = raw_key.trim();
        match key {
            "words" => {
                if saw_words_key {
                    return Err(format!("line {line_no}: duplicate key `words`"));
                }
                saw_words_key = true;
            }
            "allow-phrases" => {
                if saw_allow_phrases_key {
                    return Err(format!("line {line_no}: duplicate key `allow-phrases`"));
                }
                saw_allow_phrases_key = true;
            }
            _ => {
                return Err(format!(
                    "line {line_no}: unknown top-level key `{key}` (expected `words`, `allow-phrases`, or `[terms]`)"
                ));
            }
        }

        let mut rhs = raw_rhs.trim().to_string();
        if rhs.starts_with('[') && !array_is_closed(&rhs) {
            loop {
                idx += 1;
                if idx >= lines.len() {
                    return Err(format!("line {line_no}: unterminated array for `{key}`"));
                }
                let next_part = strip_toml_comment(lines[idx]).trim();
                if !next_part.is_empty() {
                    rhs.push(' ');
                    rhs.push_str(next_part);
                }
                if array_is_closed(&rhs) {
                    break;
                }
            }
        }
        if !rhs.starts_with('[') || !rhs.ends_with(']') {
            return Err(format!(
                "line {line_no}: `{key}` must be an array of strings"
            ));
        }
        let parsed = parse_string_array(&rhs[1..rhs.len() - 1], line_no)?;
        for item in parsed {
            if item.is_empty() {
                return Err(format!(
                    "line {line_no}: `{key}` cannot contain empty strings"
                ));
            }
            if key == "words" {
                plain_words.push(item);
            } else {
                allow_phrases.push(item);
            }
        }
        saw_any = true;
        idx += 1;
    }

    if !saw_any {
        return Err("missing required `words`, `allow-phrases`, or `[terms]` table".to_string());
    }

    let mut merged: Vec<BannedTerm> = Vec::new();
    let mut index_by_term: HashMap<String, usize> = HashMap::new();
    for word in plain_words {
        if !index_by_term.contains_key(&word) {
            let pos = merged.len();
            index_by_term.insert(word.clone(), pos);
            merged.push(BannedTerm {
                term: word,
                note: None,
            });
        }
    }
    for entry in mapped_terms {
        if let Some(&pos) = index_by_term.get(&entry.term) {
            merged[pos].note = entry.note;
        } else {
            let pos = merged.len();
            index_by_term.insert(entry.term.clone(), pos);
            merged.push(entry);
        }
    }

    let mut dedup_phrases = Vec::new();
    let mut seen_phrases: HashSet<String> = HashSet::new();
    for phrase in allow_phrases {
        if seen_phrases.insert(phrase.clone()) {
            dedup_phrases.push(phrase);
        }
    }

    Ok(TermsDictionary {
        terms: merged,
        allow_phrases: dedup_phrases,
    })
}

/// Parses a standalone term dictionary file and returns its resolved banned terms.
pub fn parse_terms_toml(input: &str) -> Result<Vec<BannedTerm>, String> {
    parse_terms_dictionary(input).map(|dict| dict.terms)
}

/// Parses a single TOML `"term" = "note"` entry (also used by `[banned-terms.terms]`).
pub(crate) fn parse_term_assignment(
    line: &str,
    line_no: usize,
) -> Result<(String, Option<String>), String> {
    let (key, rest) = parse_toml_key(line, line_no)?;
    if key.is_empty() {
        return Err(format!("line {line_no}: banned term key cannot be empty"));
    }
    let rest = rest.trim_start();
    let Some(after_eq) = rest.strip_prefix('=') else {
        return Err(format!("line {line_no}: expected `=` after key `{key}`"));
    };
    let val_raw = after_eq.trim();
    let (val, trailing) = parse_toml_string(val_raw, line_no)?;
    if !trailing.trim().is_empty() {
        return Err(format!(
            "line {line_no}: unexpected trailing content `{}`",
            trailing.trim()
        ));
    }
    let note = if val.is_empty() { None } else { Some(val) };
    Ok((key, note))
}

pub(crate) fn parse_toml_key(line: &str, line_no: usize) -> Result<(String, &str), String> {
    let trimmed = line.trim_start();
    if trimmed.starts_with('"') || trimmed.starts_with('\'') {
        return parse_toml_string(trimmed, line_no);
    }
    let end = trimmed
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .unwrap_or(trimmed.len());
    if end == 0 {
        return Err(format!("line {line_no}: invalid key in `{trimmed}`"));
    }
    Ok((trimmed[..end].to_string(), &trimmed[end..]))
}

pub(crate) fn parse_toml_string(raw: &str, line_no: usize) -> Result<(String, &str), String> {
    let bytes = raw.as_bytes();
    let Some(&quote) = bytes.first() else {
        return Err(format!("line {line_no}: expected string"));
    };
    match quote {
        b'"' => {
            let mut i = 1;
            let mut out = String::new();
            while i < bytes.len() {
                match bytes[i] {
                    b'"' => return Ok((out, &raw[i + 1..])),
                    b'\\' => {
                        i += 1;
                        let Some(&esc) = bytes.get(i) else {
                            return Err(format!("line {line_no}: unterminated escape"));
                        };
                        i += 1;
                        match esc {
                            b'"' => out.push('"'),
                            b'\\' => out.push('\\'),
                            b'b' => out.push('\u{08}'),
                            b'f' => out.push('\u{0C}'),
                            b'n' => out.push('\n'),
                            b'r' => out.push('\r'),
                            b't' => out.push('\t'),
                            b'u' => {
                                let ch = parse_unicode_escape(raw, &mut i, 4, line_no)?;
                                out.push(ch);
                            }
                            b'U' => {
                                let ch = parse_unicode_escape(raw, &mut i, 8, line_no)?;
                                out.push(ch);
                            }
                            _ => {
                                return Err(format!(
                                    "line {line_no}: unsupported escape `\\{}`",
                                    esc as char
                                ));
                            }
                        }
                    }
                    0x00..=0x08 | 0x0A..=0x1F | 0x7F => {
                        return Err(format!("line {line_no}: unescaped control character"));
                    }
                    _ => {
                        // `raw` is already valid UTF-8 and `i` stays on a char boundary.
                        let ch = raw[i..].chars().next().ok_or_else(|| "EOF".to_string())?;
                        out.push(ch);
                        i += ch.len_utf8();
                    }
                }
            }
            Err(format!("line {line_no}: unterminated double-quoted string"))
        }
        b'\'' => {
            let mut i = 1;
            while i < bytes.len() && bytes[i] != b'\'' {
                if matches!(bytes[i], 0x00..=0x08 | 0x0A..=0x1F | 0x7F) {
                    return Err(format!(
                        "line {line_no}: unescaped control character in literal string"
                    ));
                }
                i += 1;
            }
            if i >= bytes.len() {
                return Err(format!("line {line_no}: unterminated literal string"));
            }
            Ok((raw[1..i].to_string(), &raw[i + 1..]))
        }
        other => Err(format!(
            "line {line_no}: expected quoted string, found `{}`",
            other as char
        )),
    }
}

fn parse_unicode_escape(
    raw: &str,
    pos: &mut usize,
    digits: usize,
    line_no: usize,
) -> Result<char, String> {
    if *pos + digits > raw.len() || !raw.is_char_boundary(*pos + digits) {
        return Err(format!("line {line_no}: incomplete Unicode escape"));
    }
    let hex = &raw[*pos..*pos + digits];
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("line {line_no}: invalid Unicode escape `{hex}`"));
    }
    let code = u32::from_str_radix(hex, 16)
        .map_err(|_| format!("line {line_no}: invalid Unicode escape `{hex}`"))?;
    let ch = char::from_u32(code)
        .ok_or_else(|| format!("line {line_no}: invalid Unicode scalar `U+{code:04X}`"))?;
    *pos += digits;
    Ok(ch)
}

pub(crate) fn strip_toml_comment(line: &str) -> &str {
    let bytes = line.as_bytes();
    let mut i = 0;
    let mut in_double = false;
    let mut in_single = false;
    while i < bytes.len() {
        let b = bytes[i];
        if in_double {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
        } else if in_single {
            if b == b'\'' {
                in_single = false;
            }
        } else {
            match b {
                b'"' => in_double = true,
                b'\'' => in_single = true,
                b'#' => return &line[..i],
                _ => {}
            }
        }
        i += 1;
    }
    line
}

pub(crate) fn array_is_closed(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    let mut in_double = false;
    let mut in_single = false;
    let mut depth = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if in_double {
            if b == b'\\' {
                i += 2;
                continue;
            }
            if b == b'"' {
                in_double = false;
            }
        } else if in_single {
            if b == b'\'' {
                in_single = false;
            }
        } else {
            match b {
                b'"' => in_double = true,
                b'\'' => in_single = true,
                b'[' => depth += 1,
                b']' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return true;
                    }
                }
                _ => {}
            }
        }
        i += 1;
    }
    false
}

pub(crate) fn parse_string_array(inner: &str, line_no: usize) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    let mut rest = inner;

    loop {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        let (item, after) = parse_toml_string(rest, line_no)?;
        out.push(item);
        rest = after.trim_start();
        if rest.is_empty() {
            break;
        }
        if let Some(next) = rest.strip_prefix(',') {
            rest = next;
        } else {
            return Err(format!("line {line_no}: expected `,` between array items"));
        }
    }

    Ok(out)
}

//! Pure rule checkers operating on masked prose or comment segments.

use super::{CompiledLintPlan, Diagnostic, DisableFilter, RuleId, is_han};

/// Checks `zh-slash` on a line where code spans, HTML comments, link URLs, and bare URLs
/// have been masked to equal-char-count `0x1F` sentinels.
pub(super) fn check_zh_slash(
    masked: &str,
    line_no: usize,
    col_offset: usize,
    plan: &CompiledLintPlan<'_>,
    disabled: &DisableFilter,
    out: &mut Vec<Diagnostic>,
) {
    if !plan.zh_slash || disabled.suppresses(RuleId::ZhSlash) || !masked.contains('/') {
        return;
    }

    let chars: Vec<(usize, char)> = masked.char_indices().collect();
    for idx in 0..chars.len() {
        if chars[idx].1 != '/' {
            continue;
        }
        // Skip `//` or `/*` / `*/` leftovers.
        if (idx > 0 && matches!(chars[idx - 1].1, '/' | '*'))
            || (idx + 1 < chars.len() && matches!(chars[idx + 1].1, '/' | '*'))
        {
            continue;
        }

        let Some((left_idx, left_ws)) = prev_non_space(&chars, idx) else {
            continue;
        };
        let Some((right_idx, right_ws)) = next_non_space(&chars, idx) else {
            continue;
        };

        let left_ch = chars[left_idx].1;
        let right_ch = chars[right_idx].1;
        let left_han = is_han(left_ch);
        let right_han = is_han(right_ch);

        let flagged = if left_han && right_han {
            // Bare relative file paths like `docs/<cjk>/<cjk>.md` have no spacing around `/`.
            left_ws || right_ws || !looks_like_file_path(&chars, idx)
        } else if plan.zh_slash_mixed
            && left_ws == right_ws
            && ((left_han && right_ch.is_ascii_alphanumeric())
                || (left_ch.is_ascii_alphanumeric() && right_han))
        {
            // Symmetric spacing only: skips trailing directory slashes (`src/ <cjk>`) and
            // leading route slashes (`<cjk> /posts`), and skips file paths like `docs/<cjk>.md`.
            left_ws || !looks_like_file_path(&chars, idx)
        } else {
            false
        };

        if !flagged {
            continue;
        }

        let (span_byte_start, full_span) =
            extract_full_slash_span(masked, &chars, left_idx, right_idx);
        let slash_rel_byte = chars[idx].0 - span_byte_start;
        if is_slash_allowed(full_span, slash_rel_byte, plan.zh_slash_allow) {
            continue;
        }

        let snippet = extract_slash_snippet(masked, &chars, left_idx, right_idx);
        out.push(Diagnostic {
            rule: RuleId::ZhSlash,
            line: line_no,
            col: col_offset + idx + 1,
            message: format!("中文行文请用顿号、「与」或「或」替代「/」：{snippet}"),
            snippet,
        });
    }
}

/// Checks `banned-terms` in a single pass using the precompiled Aho-Corasick automaton.
pub(super) fn check_banned_terms(
    text: &str,
    line_no: usize,
    col_offset: usize,
    plan: &CompiledLintPlan<'_>,
    disabled: &DisableFilter,
    out: &mut Vec<Diagnostic>,
) {
    if !plan.banned_terms
        || plan.compiled_terms.is_empty()
        || disabled.suppresses(RuleId::BannedTerms)
    {
        return;
    }

    let Some(ref automaton) = plan.compiled_terms.automaton else {
        return;
    };

    let entries = &plan.compiled_terms.entries;
    let allow_is_ascii = &plan.compiled_terms.allow_is_ascii;
    let banned_count = entries.len();

    let mut raw_matches: Vec<(usize, usize, usize)> = Vec::new();
    let mut allow_spans: Vec<(usize, usize)> = Vec::new();
    for mat in automaton.find_overlapping_iter(text) {
        let pid = mat.pattern().as_usize();
        if pid < banned_count {
            raw_matches.push((mat.start(), mat.end(), pid));
        } else {
            let start = mat.start();
            let end = mat.end();
            if allow_is_ascii[pid - banned_count] && !has_ascii_word_boundaries(text, start, end) {
                continue;
            }
            allow_spans.push((start, end));
        }
    }
    if raw_matches.is_empty() {
        return;
    }

    // Prune dominated allow-spans (NOT coalescing adjacent ones, so separate phrases like
    // `"A"` and `"B"` never merge to falsely exempt a banned term spanning the boundary).
    // Retained intervals have strictly increasing `start` and strictly increasing `end`,
    // allowing an O(A + B) single sweep for exact single-phrase coverage.
    let active_allows = prune_dominated_spans(allow_spans);

    // Sort by `(start, pid)` so column counting is a single linear sweep and
    // per-pattern non-overlap tracking skips rejected boundary hits cleanly.
    raw_matches.sort_unstable_by_key(|&(start, _, pid)| (start, pid));

    let mut last_emitted_end = vec![0usize; entries.len()];
    let mut byte_cursor = 0usize;
    let mut char_cursor = 0usize;
    let mut allow_idx = 0usize;

    for (byte_start, byte_end, pid) in raw_matches {
        if byte_start < last_emitted_end[pid] {
            continue;
        }

        if !active_allows.is_empty() {
            while allow_idx + 1 < active_allows.len()
                && active_allows[allow_idx + 1].0 <= byte_start
            {
                allow_idx += 1;
            }
            let (as_start, as_end) = active_allows[allow_idx];
            if as_start <= byte_start && byte_end <= as_end {
                continue;
            }
        }

        let entry = &entries[pid];
        if entry.is_ascii && !has_ascii_word_boundaries(text, byte_start, byte_end) {
            continue;
        }

        last_emitted_end[pid] = byte_end;

        if byte_start > byte_cursor {
            char_cursor += text[byte_cursor..byte_start].chars().count();
            byte_cursor = byte_start;
        }

        let message = match entry.note.as_deref() {
            Some(detail) => format!("避免使用「{}」：{detail}", entry.term),
            None => format!("避免使用「{}」", entry.term),
        };

        out.push(Diagnostic {
            rule: RuleId::BannedTerms,
            line: line_no,
            col: col_offset + char_cursor + 1,
            message,
            snippet: entry.term.clone(),
        });
    }
}

fn has_ascii_word_boundaries(text: &str, byte_start: usize, byte_end: usize) -> bool {
    let prev_is_ident = text[..byte_start]
        .chars()
        .next_back()
        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
    let next_is_ident = text[byte_end..]
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
    !prev_is_ident && !next_is_ident
}

fn prune_dominated_spans(mut spans: Vec<(usize, usize)>) -> Vec<(usize, usize)> {
    if spans.len() <= 1 {
        return spans;
    }
    spans.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)));
    let mut kept: Vec<(usize, usize)> = Vec::with_capacity(spans.len());
    let mut max_end = 0usize;
    for (start, end) in spans {
        if end > max_end {
            kept.push((start, end));
            max_end = end;
        }
    }
    kept
}

/// Checks `forbid-cjk-comments` on an extracted code comment line.
pub(super) fn check_forbid_cjk_comment(
    text: &str,
    line_no: usize,
    col_offset: usize,
    enabled: bool,
    disabled: &DisableFilter,
    out: &mut Vec<Diagnostic>,
) {
    if !enabled || disabled.suppresses(RuleId::ForbidCjkComments) {
        return;
    }
    if let Some((idx, _)) = text.chars().enumerate().find(|&(_, ch)| is_han(ch)) {
        out.push(Diagnostic {
            rule: RuleId::ForbidCjkComments,
            line: line_no,
            col: col_offset + idx + 1,
            message: "该路径下的源码注释禁止包含中文字符".to_string(),
            snippet: text.trim().chars().take(60).collect(),
        });
    }
}

pub(super) fn is_markdown_list_item(line: &str) -> bool {
    let mut rest = line.trim_start();
    while let Some(after_bq) = rest.strip_prefix('>') {
        rest = after_bq.trim_start();
    }
    if let Some(after_bullet) = rest.strip_prefix(['-', '*', '+']) {
        return after_bullet.starts_with([' ', '\t']);
    }
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if digits > 0 {
        let after = &rest[digits..];
        if let Some(after_delim) = after.strip_prefix(['.', ')']) {
            return after_delim.starts_with([' ', '\t']);
        }
    }
    false
}

fn prev_non_space(chars: &[(usize, char)], idx: usize) -> Option<(usize, bool)> {
    let mut i = idx;
    let mut saw_space = false;
    while i > 0 {
        i -= 1;
        if chars[i].1 == ' ' || chars[i].1 == '\t' {
            saw_space = true;
            continue;
        }
        return Some((i, saw_space));
    }
    None
}

fn next_non_space(chars: &[(usize, char)], idx: usize) -> Option<(usize, bool)> {
    let mut i = idx + 1;
    let mut saw_space = false;
    while i < chars.len() {
        if chars[i].1 == ' ' || chars[i].1 == '\t' {
            saw_space = true;
            i += 1;
            continue;
        }
        return Some((i, saw_space));
    }
    None
}

fn looks_like_file_path(chars: &[(usize, char)], slash_idx: usize) -> bool {
    let mut start = slash_idx;
    while start > 0 && !is_token_boundary(chars[start - 1].1) {
        start -= 1;
    }
    let mut end = slash_idx + 1;
    while end < chars.len() && !is_token_boundary(chars[end].1) {
        end += 1;
    }
    let token: String = chars[start..end].iter().map(|(_, c)| *c).collect();
    if token.starts_with("./") || token.starts_with("../") || token.starts_with('/') {
        return true;
    }

    let Some((stem, ext)) = token.rsplit_once('.') else {
        return false;
    };
    if ext.is_empty() || ext.len() > 5 || !ext.chars().all(|c| c.is_ascii_alphanumeric()) {
        return false;
    }

    // Distinguish product/framework names like `<cjk>/Node.js` or `<cjk>/Next.js` from real
    // paths like `docs/<cjk>.md` or `docs/<cjk>/<cjk>.md`: a single-slash token with CJK on the
    // left and a capitalized ASCII name on the right (e.g. `Node.js`, `Vue.js`) is prose.
    let slash_count = token.bytes().filter(|&b| b == b'/').count();
    if slash_count == 1
        && let Some((left, right)) = token.split_once('/')
        && left.chars().any(is_han)
        && right.chars().next().is_some_and(|c| c.is_ascii_uppercase())
    {
        return false;
    }

    !stem.ends_with('/')
}

fn is_token_boundary(ch: char) -> bool {
    ch == '\u{001F}'
        || ch.is_whitespace()
        || matches!(
            ch,
            '（' | '）'
                | '('
                | ')'
                | '【'
                | '】'
                | '['
                | ']'
                | '「'
                | '」'
                | '“'
                | '”'
                | '"'
                | '\''
                | '，'
                | '、'
                | '。'
                | '；'
                | '：'
                | '！'
                | '？'
                | '《'
                | '》'
                | ','
                | ';'
                | ':'
                | '`'
        )
}

/// Extracts `(byte_start, full_clause)` around a slash for `zh-slash.allow` matching.
fn extract_full_slash_span<'a>(
    masked: &'a str,
    chars: &[(usize, char)],
    left_idx: usize,
    right_idx: usize,
) -> (usize, &'a str) {
    let mut start = left_idx;
    while start > 0 && !is_allow_boundary(chars[start - 1].1) {
        start -= 1;
    }
    let mut end = right_idx;
    while end + 1 < chars.len() && !is_allow_boundary(chars[end + 1].1) {
        end += 1;
    }
    let byte_start = chars[start].0;
    let byte_end = chars[end].0 + chars[end].1.len_utf8();
    (byte_start, &masked[byte_start..byte_end])
}

/// Returns `true` only when an allowlist phrase covers the specific `/` at `slash_rel_byte`.
fn is_slash_allowed(full_span: &str, slash_rel_byte: usize, allowlist: &[String]) -> bool {
    for allowed in allowlist {
        if allowed.is_empty() {
            continue;
        }
        let mut search = 0;
        while let Some(pos) = full_span[search..].find(allowed.as_str()) {
            let match_start = search + pos;
            let match_end = match_start + allowed.len();
            if match_start <= slash_rel_byte && slash_rel_byte < match_end {
                return true;
            }
            search = match_start + 1;
            while search < full_span.len() && !full_span.is_char_boundary(search) {
                search += 1;
            }
        }
    }
    false
}

fn is_allow_boundary(ch: char) -> bool {
    ch == '\u{001F}'
        || matches!(
            ch,
            '（' | '）'
                | '('
                | ')'
                | '【'
                | '】'
                | '['
                | ']'
                | '「'
                | '」'
                | '“'
                | '”'
                | '"'
                | '\''
                | '，'
                | '、'
                | '。'
                | '；'
                | '：'
                | '！'
                | '？'
                | '《'
                | '》'
                | ','
                | ';'
                | ':'
                | '`'
        )
}

fn extract_slash_snippet(
    masked: &str,
    chars: &[(usize, char)],
    left_idx: usize,
    right_idx: usize,
) -> String {
    let mut start = left_idx;
    let mut steps = 0;
    while start > 0
        && steps < 6
        && !is_token_boundary(chars[start - 1].1)
        && chars[start - 1].1 != '/'
    {
        start -= 1;
        steps += 1;
    }
    let mut end = right_idx;
    steps = 0;
    while end + 1 < chars.len()
        && steps < 6
        && !is_token_boundary(chars[end + 1].1)
        && chars[end + 1].1 != '/'
    {
        end += 1;
        steps += 1;
    }
    let byte_start = chars[start].0;
    let byte_end = chars[end].0 + chars[end].1.len_utf8();
    masked[byte_start..byte_end].to_string()
}

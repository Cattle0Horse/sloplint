//! Built-in and declarative rule checkers plus in-memory example verification.

use super::{
    BuiltinRule, CommentStyle, CompiledDeclarativeRule, CompiledLintPlan, CompiledMatcher,
    DeclarativeRule, Diagnostic, FileKind, FileLintOverrides, MatchPosition, RuleScope, Severity,
    StopBoundary, is_han,
};

#[derive(Debug, Clone, Copy)]
pub(super) struct SegmentCtx<'a> {
    pub(super) scope: RuleScope,
    pub(super) line_no: usize,
    /// 0-based Unicode scalar column offset of `text` within `raw_line`.
    pub(super) col_offset: usize,
    pub(super) raw_line: &'a str,
    pub(super) is_paragraph_start: bool,
    pub(super) is_paragraph_end: bool,
}

/// Checks `zh-slash` on a line where code spans, HTML comments, link URLs, and bare URLs
/// have been masked to equal-char-count `0x1F` sentinels.
pub(super) fn check_zh_slash(
    masked: &str,
    ctx: &SegmentCtx<'_>,
    plan: &CompiledLintPlan<'_>,
    out: &mut Vec<Diagnostic>,
) {
    if !plan.zh_slash.is_enabled() || !masked.contains('/') {
        return;
    }

    let chars: Vec<(usize, char)> = masked.char_indices().collect();
    for idx in 0..chars.len() {
        if chars[idx].1 != '/' {
            continue;
        }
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
            left_ws || right_ws || !looks_like_file_path(&chars, idx)
        } else if plan.zh_slash_mixed
            && left_ws == right_ws
            && ((left_han && right_ch.is_ascii_alphanumeric())
                || (left_ch.is_ascii_alphanumeric() && right_han))
        {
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
            rule: BuiltinRule::ZhSlash.as_str().to_string(),
            severity: plan.zh_slash,
            line: ctx.line_no,
            col: ctx.col_offset + idx + 1,
            message: format!("中文行文请用顿号、「与」或「或」替代「/」：{snippet}"),
            snippet,
            line_text: ctx.raw_line.to_string(),
        });
    }
}

/// Checks `forbid-cjk-comments` on an extracted code comment line.
pub(super) fn check_forbid_cjk_comment(
    text: &str,
    ctx: &SegmentCtx<'_>,
    severity: Severity,
    out: &mut Vec<Diagnostic>,
) {
    if !severity.is_enabled() {
        return;
    }
    if let Some((idx, _)) = text.chars().enumerate().find(|&(_, ch)| is_han(ch)) {
        out.push(Diagnostic {
            rule: BuiltinRule::ForbidCjkComments.as_str().to_string(),
            severity,
            line: ctx.line_no,
            col: ctx.col_offset + idx + 1,
            message: "CJK characters are forbidden in source comments under this path".to_string(),
            snippet: text.trim().chars().take(60).collect(),
            line_text: ctx.raw_line.to_string(),
        });
    }
}

const CHAT_URL_ARTIFACTS: &[&str] = &[
    "utm_source=chatgpt.com",
    "utm_source=openai",
    "referrer=chatgpt.com",
];

const CHAT_PREAMBLES_ASCII: &[&str] = &[
    "certainly! here",
    "certainly, here",
    "of course! here",
    "of course, here",
    "sure! here",
    "sure, here",
    "great question!",
    "that's a great question",
    "here's a comprehensive",
    "here is a comprehensive",
    "as an ai language model",
    "as a large language model",
    "i hope this helps!",
    "let me know if you need anything else",
    "feel free to ask if you have any other questions",
];

const CHAT_PREAMBLES_CJK: &[&str] = &[
    "好的，以下是",
    "好的，这是",
    "当然，以下是",
    "没问题，以下是",
    "作为一个人工智能",
    "作为大型语言模型",
    "希望这对你有帮助",
    "如果你还有其他问题，随时告诉我",
];

/// Checks `chat-artifacts` on raw (unmasked) lines for invisible chars, chatbot referral URLs,
/// PUA citation delimiters, and unedited assistant preambles.
pub(super) fn check_chat_artifacts(
    text: &str,
    ctx: &SegmentCtx<'_>,
    plan: &CompiledLintPlan<'_>,
    check_preambles: bool,
    out: &mut Vec<Diagnostic>,
) {
    if !plan.chat_artifacts.is_enabled() {
        return;
    }

    // 1. Invisible machine-inserted characters & ChatGPT PUA citation markers.
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    for (idx, &(_, ch)) in chars.iter().enumerate() {
        let label = match ch {
            '\u{200B}' => Some("invisible zero-width space (U+200B)"),
            '\u{200C}' => Some("invisible zero-width non-joiner (U+200C)"),
            '\u{200D}' => {
                // Allow ZWJ inside emoji sequences (adjacent to non-ASCII symbols >= U+2600).
                let prev_emoji = idx > 0 && (chars[idx - 1].1 as u32) >= 0x2600;
                let next_emoji = idx + 1 < chars.len() && (chars[idx + 1].1 as u32) >= 0x2600;
                if prev_emoji && next_emoji {
                    None
                } else {
                    Some("stray zero-width joiner (U+200D)")
                }
            }
            '\u{202F}' => Some("narrow no-break space (U+202F)"),
            '\u{2060}' => Some("invisible word joiner (U+2060)"),
            '\u{FEFF}' if ctx.line_no > 1 || ctx.col_offset > 0 || idx > 0 => {
                Some("mid-file byte-order mark (U+FEFF)")
            }
            '\u{E200}'..='\u{E202}' => Some("chatbot private-use citation delimiter"),
            _ => None,
        };
        if let Some(desc) = label {
            out.push(Diagnostic {
                rule: BuiltinRule::ChatArtifacts.as_str().to_string(),
                severity: plan.chat_artifacts,
                line: ctx.line_no,
                col: ctx.col_offset + idx + 1,
                message: format!("pasted chat artifact: {desc}"),
                snippet: format!("U+{:04X}", ch as u32),
                line_text: ctx.raw_line.to_string(),
            });
            break; // One invisible-character diagnostic per line avoids flooding.
        }
    }

    // 2. Chatbot referral parameters inside URLs (skip inline code spans so docs can mention
    // the parameter name in backticks without triggering a false positive, while bare URLs
    // and Markdown link targets `[text](https://...?utm_source=chatgpt.com)` remain flagged).
    let no_inline_code = super::markdown::mask_inline_code_spans(text);
    let lower = no_inline_code.to_ascii_lowercase();
    for &pat in CHAT_URL_ARTIFACTS {
        if let Some(pos) = lower.find(pat) {
            let col = ctx.col_offset + no_inline_code[..pos].chars().count() + 1;
            let snippet = no_inline_code[pos..pos + pat.len()].to_string();
            out.push(Diagnostic {
                rule: BuiltinRule::ChatArtifacts.as_str().to_string(),
                severity: plan.chat_artifacts,
                line: ctx.line_no,
                col,
                message: format!("pasted chatbot referral parameter `{snippet}`"),
                snippet,
                line_text: ctx.raw_line.to_string(),
            });
        }
    }

    // 3. Unedited assistant reply preambles (only outside inline code spans).
    if check_preambles {
        let trimmed = strip_leading_prose_prefix(text);
        let prefix_chars = text[..text.len() - trimmed.len()].chars().count();
        let trimmed_lower = trimmed.to_ascii_lowercase();

        for &pat in CHAT_PREAMBLES_ASCII {
            if trimmed_lower.starts_with(pat) && has_ascii_right_boundary(&trimmed_lower, pat.len())
            {
                let snippet = trimmed[..pat.len()].to_string();
                out.push(Diagnostic {
                    rule: BuiltinRule::ChatArtifacts.as_str().to_string(),
                    severity: plan.chat_artifacts,
                    line: ctx.line_no,
                    col: ctx.col_offset + prefix_chars + 1,
                    message: format!("unedited assistant reply phrase `{snippet}`"),
                    snippet,
                    line_text: ctx.raw_line.to_string(),
                });
                return;
            }
        }
        for &pat in CHAT_PREAMBLES_CJK {
            if trimmed.starts_with(pat) {
                out.push(Diagnostic {
                    rule: BuiltinRule::ChatArtifacts.as_str().to_string(),
                    severity: plan.chat_artifacts,
                    line: ctx.line_no,
                    col: ctx.col_offset + prefix_chars + 1,
                    message: format!("unedited assistant reply phrase `{pat}`"),
                    snippet: pat.to_string(),
                    line_text: ctx.raw_line.to_string(),
                });
                return;
            }
        }
    }
}

const ELISION_PATTERNS_ASCII: &[&str] = &[
    "rest of the code",
    "rest of code",
    "remaining code",
    "existing code",
    "code unchanged",
    "rest of implementation",
    "omitted for brevity",
    "code omitted",
    "existing implementation remains",
    "replace with your actual implementation",
    "your implementation here",
];

const ELISION_PATTERNS_CJK: &[&str] = &[
    "其余代码省略",
    "其余部分省略",
    "此处省略",
    "省略其余代码",
    "省略其他代码",
    "代码同上略",
    "其余逻辑不变",
];

/// Checks `elision-comments` on extracted code comment lines.
pub(super) fn check_elision_comment(
    text: &str,
    ctx: &SegmentCtx<'_>,
    plan: &CompiledLintPlan<'_>,
    out: &mut Vec<Diagnostic>,
) {
    if !plan.elision_comments.is_enabled() {
        return;
    }

    let trimmed = text.trim();
    if trimmed.is_empty() {
        return;
    }
    let leading_chars = text[..text.len() - text.trim_start().len()].chars().count();
    let lower = trimmed.to_ascii_lowercase();

    // Strong signal: starts with `...` or `…` followed by elision wording.
    let starts_ellipsis = lower.starts_with("...") || trimmed.starts_with('…');
    if starts_ellipsis {
        let after = lower.trim_start_matches('.').trim_start_matches('…').trim();
        for suffix in [
            "unchanged",
            "same as before",
            "more code",
            "other methods",
            "other fields",
            "previous code",
            "省略",
        ] {
            if after.starts_with(suffix) {
                out.push(Diagnostic {
                    rule: BuiltinRule::ElisionComments.as_str().to_string(),
                    severity: plan.elision_comments,
                    line: ctx.line_no,
                    col: ctx.col_offset + leading_chars + 1,
                    message: format!("placeholder elision comment `{trimmed}`"),
                    snippet: trimmed.chars().take(60).collect(),
                    line_text: ctx.raw_line.to_string(),
                });
                return;
            }
        }
    }

    for &pat in ELISION_PATTERNS_ASCII {
        if let Some(pos) = lower.find(pat)
            && has_ascii_word_boundaries(&lower, pos, pos + pat.len())
        {
            let col = ctx.col_offset + leading_chars + trimmed[..pos].chars().count() + 1;
            let snippet = trimmed[pos..pos + pat.len()].to_string();
            out.push(Diagnostic {
                rule: BuiltinRule::ElisionComments.as_str().to_string(),
                severity: plan.elision_comments,
                line: ctx.line_no,
                col,
                message: format!("placeholder elision comment `{snippet}`"),
                snippet,
                line_text: ctx.raw_line.to_string(),
            });
            return;
        }
    }

    for &pat in ELISION_PATTERNS_CJK {
        if let Some(pos) = trimmed.find(pat) {
            let col = ctx.col_offset + leading_chars + trimmed[..pos].chars().count() + 1;
            out.push(Diagnostic {
                rule: BuiltinRule::ElisionComments.as_str().to_string(),
                severity: plan.elision_comments,
                line: ctx.line_no,
                col,
                message: format!("placeholder elision comment `{pat}`"),
                snippet: pat.to_string(),
                line_text: ctx.raw_line.to_string(),
            });
            return;
        }
    }
}

/// Runs all active declarative rules matching `ctx.scope` on `text`.
pub(super) fn check_declarative_rules(
    text: &str,
    ctx: &SegmentCtx<'_>,
    plan: &CompiledLintPlan<'_>,
    out: &mut Vec<Diagnostic>,
) {
    if plan.custom_rules.is_empty() || text.is_empty() {
        return;
    }

    for rule in &plan.custom_rules {
        if !rule.applies_to(ctx.scope) {
            continue;
        }
        if matches_unless(text, rule) {
            continue;
        }
        match &rule.matcher {
            CompiledMatcher::Words {
                automaton,
                entries,
                allow_is_ascii,
            } => {
                let Some(ac) = automaton else {
                    continue;
                };
                run_words_rule(text, ctx, rule, ac, entries, allow_is_ascii, out);
            }
            CompiledMatcher::Sequence {
                tokens,
                tokens_lower,
                tokens_is_ascii,
                max_gap,
                stop_at,
                case_sensitive,
                allow_automaton,
                allow_is_ascii,
            } => {
                run_sequence_rule(
                    text,
                    ctx,
                    rule,
                    SequenceSpec {
                        tokens,
                        tokens_lower,
                        tokens_is_ascii,
                        max_gap: *max_gap,
                        stop_at: *stop_at,
                        case_sensitive: *case_sensitive,
                        allow_automaton: allow_automaton.as_ref(),
                        allow_is_ascii,
                    },
                    out,
                );
            }
        }
    }
}

fn matches_unless(text: &str, rule: &CompiledDeclarativeRule) -> bool {
    if rule.unless.is_empty() {
        return false;
    }
    if rule.case_sensitive {
        rule.unless.iter().any(|u| text.contains(u.as_str()))
    } else {
        let lower = text.to_lowercase();
        rule.unless_lower.iter().any(|u| lower.contains(u.as_str()))
    }
}

fn run_words_rule(
    text: &str,
    ctx: &SegmentCtx<'_>,
    rule: &CompiledDeclarativeRule,
    automaton: &aho_corasick::AhoCorasick,
    entries: &[super::CompiledWordEntry],
    allow_is_ascii: &[bool],
    out: &mut Vec<Diagnostic>,
) {
    let word_count = entries.len();
    let mut raw_matches: Vec<(usize, usize, usize)> = Vec::new();
    let mut allow_spans: Vec<(usize, usize)> = Vec::new();

    for mat in automaton.find_overlapping_iter(text) {
        let pid = mat.pattern().as_usize();
        if pid < word_count {
            raw_matches.push((mat.start(), mat.end(), pid));
        } else {
            let start = mat.start();
            let end = mat.end();
            if allow_is_ascii[pid - word_count] && !has_ascii_word_boundaries(text, start, end) {
                continue;
            }
            allow_spans.push((start, end));
        }
    }
    if raw_matches.is_empty() {
        return;
    }

    let active_allows = prune_dominated_spans(allow_spans);
    raw_matches.sort_unstable_by_key(|&(start, _, pid)| (start, pid));

    let mut last_emitted_end = vec![0usize; entries.len()];
    let mut byte_cursor = 0usize;
    let mut char_cursor = 0usize;
    let mut allow_idx = 0usize;

    for (byte_start, byte_end, pid) in raw_matches {
        if byte_start < last_emitted_end[pid] {
            continue;
        }
        if is_covered_by_allow(&active_allows, &mut allow_idx, byte_start, byte_end) {
            continue;
        }
        let entry = &entries[pid];
        if entry.is_ascii && !has_ascii_word_boundaries(text, byte_start, byte_end) {
            continue;
        }
        if !matches_position(text, byte_start, byte_end, rule.position, ctx) {
            continue;
        }

        last_emitted_end[pid] = byte_end;
        if byte_start > byte_cursor {
            char_cursor += text[byte_cursor..byte_start].chars().count();
            byte_cursor = byte_start;
        }

        let matched = &text[byte_start..byte_end];
        let message = render_rule_message(rule, matched, entry.note.as_deref());
        out.push(Diagnostic {
            rule: rule.id.clone(),
            severity: rule.severity,
            line: ctx.line_no,
            col: ctx.col_offset + char_cursor + 1,
            message,
            snippet: matched.to_string(),
            line_text: ctx.raw_line.to_string(),
        });
    }
}

struct SequenceSpec<'a> {
    tokens: &'a [String],
    tokens_lower: &'a [String],
    tokens_is_ascii: &'a [bool],
    max_gap: usize,
    stop_at: StopBoundary,
    case_sensitive: bool,
    allow_automaton: Option<&'a aho_corasick::AhoCorasick>,
    allow_is_ascii: &'a [bool],
}

fn run_sequence_rule(
    text: &str,
    ctx: &SegmentCtx<'_>,
    rule: &CompiledDeclarativeRule,
    spec: SequenceSpec<'_>,
    out: &mut Vec<Diagnostic>,
) {
    if spec.tokens.len() < 2 {
        return;
    }

    let haystack_owned = if spec.case_sensitive {
        None
    } else {
        Some(text.to_lowercase())
    };
    let haystack = haystack_owned.as_deref().unwrap_or(text);
    let needles = if spec.case_sensitive {
        spec.tokens
    } else {
        spec.tokens_lower
    };

    // Precompute allow spans once if configured.
    let active_allows = if let Some(ac) = spec.allow_automaton {
        let mut spans = Vec::new();
        for mat in ac.find_overlapping_iter(text) {
            let pid = mat.pattern().as_usize();
            if spec.allow_is_ascii[pid] && !has_ascii_word_boundaries(text, mat.start(), mat.end())
            {
                continue;
            }
            spans.push((mat.start(), mat.end()));
        }
        prune_dominated_spans(spans)
    } else {
        Vec::new()
    };

    let first = &needles[0];
    if first.is_empty() {
        return;
    }

    let mut search = 0usize;
    let mut allow_idx = 0usize;
    while let Some(rel) = haystack[search..].find(first.as_str()) {
        let start = search + rel;
        let first_end = start + first.len();

        if spec.tokens_is_ascii[0] && !has_ascii_word_boundaries(haystack, start, first_end) {
            search = next_char_boundary(haystack, start);
            continue;
        }

        // Match remaining tokens sequentially within `max_gap` Unicode scalar characters each.
        let mut cursor = first_end;
        let mut matched_end = Some(first_end);
        for k in 1..needles.len() {
            let needle = &needles[k];
            let next_hit = find_within_gap(
                haystack,
                cursor,
                needle,
                spec.tokens_is_ascii[k],
                spec.max_gap,
                spec.stop_at,
            );
            if let Some(end_pos) = next_hit {
                cursor = end_pos;
                matched_end = Some(end_pos);
            } else {
                matched_end = None;
                break;
            }
        }

        if let Some(end) = matched_end {
            // Map byte indices back safely when lowercase preserved UTF-8 lengths, or fall back to
            // clamping on char boundaries for rare multi-byte case expansions.
            let orig_start = clamp_char_boundary(text, start);
            let orig_end = clamp_char_boundary(text, end);

            let allowed = is_covered_by_allow(&active_allows, &mut allow_idx, orig_start, orig_end);
            if !allowed && matches_position(text, orig_start, orig_end, rule.position, ctx) {
                let matched = &text[orig_start..orig_end];
                let col = ctx.col_offset + text[..orig_start].chars().count() + 1;
                let message = render_rule_message(rule, matched, None);
                out.push(Diagnostic {
                    rule: rule.id.clone(),
                    severity: rule.severity,
                    line: ctx.line_no,
                    col,
                    message,
                    snippet: matched.to_string(),
                    line_text: ctx.raw_line.to_string(),
                });
                search = end;
                continue;
            }
        }

        search = next_char_boundary(haystack, start);
    }
}

fn find_within_gap(
    haystack: &str,
    start: usize,
    needle: &str,
    needle_is_ascii: bool,
    max_gap: usize,
    stop_at: StopBoundary,
) -> Option<usize> {
    if needle.is_empty() || start > haystack.len() {
        return None;
    }
    let slice = &haystack[start..];

    for (gap_chars, (rel_byte, ch)) in slice.char_indices().enumerate() {
        if gap_chars > max_gap {
            return None;
        }
        let abs = start + rel_byte;
        if haystack[abs..].starts_with(needle) {
            let end = abs + needle.len();
            if !needle_is_ascii || has_ascii_word_boundaries(haystack, abs, end) {
                return Some(end);
            }
        }
        if is_stop_char(ch, stop_at) {
            return None;
        }
    }
    None
}

fn is_stop_char(ch: char, stop_at: StopBoundary) -> bool {
    match stop_at {
        StopBoundary::Line => ch == '\n',
        StopBoundary::Sentence => matches!(ch, '.' | '!' | '?' | '。' | '！' | '？' | '\n'),
        StopBoundary::Clause => {
            matches!(
                ch,
                ',' | ';' | ':' | '.' | '!' | '?' | '，' | '；' | '：' | '。' | '！' | '？' | '\n'
            )
        }
    }
}

fn matches_position(
    text: &str,
    byte_start: usize,
    byte_end: usize,
    position: MatchPosition,
    ctx: &SegmentCtx<'_>,
) -> bool {
    match position {
        MatchPosition::Any => true,
        MatchPosition::LineStart => is_at_line_start(text, byte_start),
        MatchPosition::SentenceStart => is_at_sentence_start(text, byte_start),
        MatchPosition::ParagraphStart => {
            ctx.is_paragraph_start && is_at_line_start(text, byte_start)
        }
        MatchPosition::ParagraphEnd => ctx.is_paragraph_end && is_at_line_end(text, byte_end),
    }
}

fn is_at_line_start(text: &str, byte_start: usize) -> bool {
    let prefix = strip_leading_prose_prefix(&text[..byte_start]);
    prefix.chars().all(|c| c.is_whitespace() || c == '\u{001F}')
}

fn is_at_sentence_start(text: &str, byte_start: usize) -> bool {
    if is_at_line_start(text, byte_start) {
        return true;
    }
    let before = text[..byte_start].trim_end_matches(|c: char| {
        c.is_whitespace() || matches!(c, '"' | '\'' | '「' | '“' | '(' | '（')
    });
    before
        .chars()
        .next_back()
        .is_some_and(|c| matches!(c, '.' | '!' | '?' | '。' | '！' | '？' | '；' | ';'))
}

fn is_at_line_end(text: &str, byte_end: usize) -> bool {
    text[byte_end..].chars().all(|c| {
        c.is_whitespace()
            || c == '\u{001F}'
            || matches!(
                c,
                '.' | '!' | '?' | '。' | '！' | '？' | '"' | '\'' | '」' | '”' | ')' | '）'
            )
    })
}

fn strip_leading_prose_prefix(line: &str) -> &str {
    let mut rest = line.trim_start();
    // Skip Markdown list bullet (`- `, `* `, `+ `, `1. `) and heading prefix (`## `).
    if let Some(after) = rest.strip_prefix(['-', '*', '+'])
        && after.starts_with([' ', '\t'])
    {
        rest = after.trim_start();
    } else {
        let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
        if digits > 0
            && let Some(after) = rest[digits..].strip_prefix(['.', ')'])
            && after.starts_with([' ', '\t'])
        {
            rest = after.trim_start();
        }
    }
    rest
}

fn render_rule_message(
    rule: &CompiledDeclarativeRule,
    matched: &str,
    note: Option<&str>,
) -> String {
    let base = match rule.message.as_deref() {
        Some(template) => template.replace("{match}", matched),
        None => format!("avoid `{matched}`"),
    };
    match note {
        Some(detail) if !detail.is_empty() => format!("{base}：{detail}"),
        _ => base,
    }
}

fn is_covered_by_allow(
    active_allows: &[(usize, usize)],
    allow_idx: &mut usize,
    start: usize,
    end: usize,
) -> bool {
    if active_allows.is_empty() {
        return false;
    }
    while *allow_idx + 1 < active_allows.len() && active_allows[*allow_idx + 1].0 <= start {
        *allow_idx += 1;
    }
    let (as_start, as_end) = active_allows[*allow_idx];
    as_start <= start && end <= as_end
}

pub(super) fn has_ascii_word_boundaries(text: &str, byte_start: usize, byte_end: usize) -> bool {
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

fn has_ascii_right_boundary(text: &str, byte_end: usize) -> bool {
    !text[byte_end..]
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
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

fn next_char_boundary(s: &str, mut pos: usize) -> usize {
    pos += 1;
    while pos < s.len() && !s.is_char_boundary(pos) {
        pos += 1;
    }
    pos.min(s.len())
}

fn clamp_char_boundary(s: &str, mut pos: usize) -> usize {
    if pos >= s.len() {
        return s.len();
    }
    while pos > 0 && !s.is_char_boundary(pos) {
        pos -= 1;
    }
    pos
}

/// Verifies a declarative rule's own `bad` and `ok` example fixtures.
pub(super) fn verify_declarative_rule_examples(rule: &DeclarativeRule) -> Vec<String> {
    if rule.bad.is_empty() && rule.ok.is_empty() {
        return Vec::new();
    }

    let mut test_rule = rule.clone();
    test_rule.severity = Severity::Error;
    let plan = CompiledLintPlan::compile(super::LintPlanSpec {
        zh_slash: Severity::Off,
        zh_slash_mixed: false,
        zh_slash_allow: &[],
        list_semicolons: Severity::Off,
        list_semicolons_max: 2,
        chat_artifacts: Severity::Off,
        elision_comments: Severity::Off,
        suppressions: super::SuppressionPolicy {
            require_reason: false,
            unused: Severity::Off,
            hotspot_threshold: 0,
        },
        custom_rules: std::slice::from_ref(&test_rule),
    });
    let overrides = FileLintOverrides::default();

    let mut failures = Vec::new();

    for (idx, sample) in rule.bad.iter().enumerate() {
        let (kind, prepared) = prepare_example_sample(sample, &rule.scopes);
        let report = plan.lint_report(&prepared, kind, &overrides);
        let hit = report.diagnostics.iter().any(|d| d.rule == rule.id);
        if !hit {
            failures.push(format!(
                "rule `{}`: bad example #{} was not flagged: `{sample}`",
                rule.id,
                idx + 1
            ));
        }
    }

    for (idx, sample) in rule.ok.iter().enumerate() {
        let (kind, prepared) = prepare_example_sample(sample, &rule.scopes);
        let report = plan.lint_report(&prepared, kind, &overrides);
        if let Some(diag) = report.diagnostics.iter().find(|d| d.rule == rule.id) {
            failures.push(format!(
                "rule `{}`: ok example #{} was falsely flagged (`{}`): `{sample}`",
                rule.id,
                idx + 1,
                diag.snippet
            ));
        }
    }

    failures
}

fn prepare_example_sample(sample: &str, scopes: &[RuleScope]) -> (FileKind, String) {
    let trimmed = sample.trim_start();
    if scopes == [RuleScope::Comment] {
        if trimmed.starts_with("//") || trimmed.starts_with("/*") {
            return (FileKind::Comments(CommentStyle::Slash), sample.to_string());
        }
        if trimmed.starts_with('#') {
            return (FileKind::Comments(CommentStyle::Hash), sample.to_string());
        }
        return (
            FileKind::Comments(CommentStyle::Slash),
            format!("// {sample}"),
        );
    }
    (FileKind::Markdown, sample.to_string())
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

//! Pure in-memory Markdown/MDX scanner with zero-copy `Cow` char-preserving masking
//! for inline code spans, HTML comments, link destinations, and bare URLs.

use std::borrow::Cow;

use super::{CompiledLintPlan, Diagnostic, DisableFilter, FileLintOverrides, RuleId, rules};

const UTF8_BOM: &str = "\u{FEFF}";

struct PendingListItem {
    start_line: usize,
    first_semi_line: Option<usize>,
    first_semi_col: Option<usize>,
    semicolon_count: usize,
    raw_snippet: String,
    disabled: DisableFilter,
}

impl PendingListItem {
    fn flush(self, plan: &CompiledLintPlan<'_>, out: &mut Vec<Diagnostic>) {
        if !plan.list_semicolons
            || self.disabled.suppresses(RuleId::ListSemicolons)
            || self.semicolon_count <= plan.list_semicolons_max
        {
            return;
        }
        out.push(Diagnostic {
            rule: RuleId::ListSemicolons,
            line: self.first_semi_line.unwrap_or(self.start_line),
            col: self.first_semi_col.unwrap_or(1),
            message: format!(
                "单条列表项包含 {} 个中文分号（上限 {}），建议按主题拆分为独立条目",
                self.semicolon_count, plan.list_semicolons_max
            ),
            snippet: self.raw_snippet,
        });
    }
}

pub(super) fn lint_markdown(
    content: &str,
    plan: &CompiledLintPlan<'_>,
    overrides: &FileLintOverrides,
) -> Vec<Diagnostic> {
    let body = content.strip_prefix(UTF8_BOM).unwrap_or(content);
    let lines: Vec<&str> = body.lines().collect();

    let (start_line, archived) = inspect_frontmatter(&lines);
    if archived && plan.skip_archived_decisions {
        return Vec::new();
    }

    let mut diagnostics = Vec::new();
    let mut active_fence: Option<(u8, usize)> = None;
    let mut in_html_comment = false;
    let mut file_disabled = overrides.ignored_rules.clone();
    let mut block_disabled: Option<DisableFilter> = None;
    let mut next_line_disabled: Option<DisableFilter> = None;
    let mut pending_list_item: Option<PendingListItem> = None;

    for (idx, &raw_line) in lines.iter().enumerate().skip(start_line) {
        let line_no = idx + 1;
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let pending_next = next_line_disabled.take();

        if let Some((fence_char, fence_len)) = active_fence {
            let trimmed = strip_blockquote_prefix(line).trim_start();
            if is_closing_fence(trimmed, fence_char, fence_len) {
                active_fence = None;
            }
            continue;
        }

        // Only recognize opening code fences outside multi-line HTML comments.
        if !in_html_comment {
            let trimmed = strip_blockquote_prefix(line).trim_start();
            if let Some(fence) = parse_opening_fence(trimmed) {
                if let Some(item) = pending_list_item.take() {
                    item.flush(plan, &mut diagnostics);
                }
                active_fence = Some(fence);
                continue;
            }
        }

        // Parse HTML comments while respecting inline code spans first so
        // `` `<!-- sloplint-disable -->` `` never corrupts comment state or directives.
        let (no_comments, directives) =
            strip_html_comments_and_directives(line, &mut in_html_comment);

        let mut line_disabled = file_disabled.clone();
        if let Some(ref block) = block_disabled {
            line_disabled.merge(block);
        }
        if let Some(next_filter) = pending_next {
            line_disabled.merge(&next_filter);
        }

        for directive in directives {
            match directive {
                Directive::DisableFile(filter) => {
                    file_disabled.merge(&filter);
                    line_disabled.merge(&filter);
                }
                Directive::DisableLine(filter) => line_disabled.merge(&filter),
                Directive::DisableNextLine(filter) => {
                    next_line_disabled
                        .get_or_insert_with(DisableFilter::default)
                        .merge(&filter);
                }
                Directive::DisableBlock(filter) => {
                    block_disabled
                        .get_or_insert_with(DisableFilter::default)
                        .merge(&filter);
                    line_disabled.merge(&filter);
                }
                Directive::EnableBlock => {
                    block_disabled = None;
                }
            }
        }

        // Skip Markdown link reference definitions `[id]: https://...`.
        if is_link_reference_def(&no_comments) {
            if let Some(item) = pending_list_item.take() {
                item.flush(plan, &mut diagnostics);
            }
            continue;
        }

        // `banned-terms` runs with comments and link URLs masked, while preserving inline code
        // text so retired repo identifiers (e.g. `originalMarkdown`) are still caught.
        let masked_urls = mask_urls_and_link_targets(&no_comments);
        rules::check_banned_terms(
            &masked_urls,
            line_no,
            0,
            plan,
            &line_disabled,
            &mut diagnostics,
        );

        // `zh-slash` and `list-semicolons` additionally mask inline code spans.
        let masked_prose = mask_inline_code_spans(&masked_urls);
        rules::check_zh_slash(
            &masked_prose,
            line_no,
            0,
            plan,
            &line_disabled,
            &mut diagnostics,
        );

        if plan.list_semicolons {
            if rules::is_markdown_list_item(&masked_prose) {
                if let Some(item) = pending_list_item.take() {
                    item.flush(plan, &mut diagnostics);
                }
                let (count, first_col) = count_chinese_semicolons(&masked_prose);
                pending_list_item = Some(PendingListItem {
                    start_line: line_no,
                    first_semi_line: first_col.map(|_| line_no),
                    first_semi_col: first_col,
                    semicolon_count: count,
                    raw_snippet: line.trim().chars().take(60).collect(),
                    disabled: line_disabled,
                });
            } else if is_list_continuation_line(&masked_prose) {
                if let Some(ref mut item) = pending_list_item {
                    let (count, first_col) = count_chinese_semicolons(&masked_prose);
                    item.semicolon_count += count;
                    if item.first_semi_col.is_none()
                        && let Some(col) = first_col
                    {
                        item.first_semi_line = Some(line_no);
                        item.first_semi_col = Some(col);
                    }
                    item.disabled.merge(&line_disabled);
                }
            } else if let Some(item) = pending_list_item.take() {
                item.flush(plan, &mut diagnostics);
            }
        }
    }

    if let Some(item) = pending_list_item.take() {
        item.flush(plan, &mut diagnostics);
    }

    diagnostics.retain(|d| !file_disabled.suppresses(d.rule));
    diagnostics
}

fn count_chinese_semicolons(masked: &str) -> (usize, Option<usize>) {
    let mut count = 0;
    let mut first_col = None;
    for (idx, ch) in masked.chars().enumerate() {
        if ch == '；' {
            if first_col.is_none() {
                first_col = Some(idx + 1);
            }
            count += 1;
        }
    }
    (count, first_col)
}

fn is_list_continuation_line(masked_line: &str) -> bool {
    let after_bq = strip_blockquote_prefix(masked_line);
    if !after_bq.starts_with([' ', '\t']) {
        return false;
    }
    let trimmed = after_bq.trim();
    if trimmed.is_empty() || trimmed.chars().all(|c| c == '\u{001F}') {
        return false;
    }
    if trimmed.starts_with(['#', '|']) {
        return false;
    }
    !is_thematic_break(trimmed)
}

fn is_thematic_break(trimmed: &str) -> bool {
    let mut marker = None;
    let mut count = 0usize;
    for ch in trimmed.chars() {
        if ch == ' ' || ch == '\t' {
            continue;
        }
        if matches!(ch, '-' | '*' | '_') {
            if let Some(prev) = marker {
                if prev != ch {
                    return false;
                }
            } else {
                marker = Some(ch);
            }
            count += 1;
        } else {
            return false;
        }
    }
    count >= 3
}

/// Returns `(first_body_line_index, is_archived_decision)`.
fn inspect_frontmatter(lines: &[&str]) -> (usize, bool) {
    let Some(&first) = lines.first() else {
        return (0, false);
    };
    let first_trimmed = first.strip_suffix('\r').unwrap_or(first);
    let (delimiter, is_toml) = if first_trimmed == "---"
        || first_trimmed.starts_with("---") && first_trimmed[3..].trim().is_empty()
    {
        ("---", false)
    } else if first_trimmed == "+++"
        || first_trimmed.starts_with("+++") && first_trimmed[3..].trim().is_empty()
    {
        ("+++", true)
    } else {
        return (0, false);
    };

    let mut archived = false;
    let mut in_toml_subtable = false;
    for (idx, &raw) in lines.iter().enumerate().skip(1) {
        let raw_no_cr = raw.strip_suffix('\r').unwrap_or(raw);
        let trimmed = raw_no_cr.trim();
        if trimmed == delimiter {
            return (idx + 1, archived);
        }
        if is_toml {
            if trimmed.starts_with('[') {
                in_toml_subtable = true;
                continue;
            }
            if !in_toml_subtable
                && let Some(rest) = trimmed.strip_prefix("status")
                && let Some(after_eq) = rest.trim_start().strip_prefix('=')
            {
                let val = after_eq
                    .split('#')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .trim_matches(['"', '\'']);
                if matches!(val, "superseded" | "rejected") {
                    archived = true;
                }
            }
        } else if !raw_no_cr.starts_with([' ', '\t'])
            && let Some(rest) = raw_no_cr.strip_prefix("status:")
        {
            let val = rest
                .split('#')
                .next()
                .unwrap_or("")
                .trim()
                .trim_matches(['"', '\'']);
            if matches!(val, "superseded" | "rejected") {
                archived = true;
            }
        }
    }

    (0, false)
}

enum Directive {
    DisableFile(DisableFilter),
    DisableLine(DisableFilter),
    DisableNextLine(DisableFilter),
    DisableBlock(DisableFilter),
    EnableBlock,
}

fn strip_html_comments_and_directives<'a>(
    line: &'a str,
    in_comment: &mut bool,
) -> (Cow<'a, str>, Vec<Directive>) {
    if !*in_comment && !line.contains("<!--") {
        return (Cow::Borrowed(line), Vec::new());
    }

    let bytes = line.as_bytes();
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut directives = Vec::new();
    let mut pos = 0;

    while pos < bytes.len() {
        if *in_comment {
            if let Some(end_rel) = find_bytes(&bytes[pos..], b"-->") {
                let inner_end = pos + end_rel;
                let end = inner_end + 3;
                parse_directive_comment(&line[pos..inner_end], &mut directives);
                ranges.push((pos, end));
                pos = end;
                *in_comment = false;
            } else {
                parse_directive_comment(&line[pos..], &mut directives);
                ranges.push((pos, bytes.len()));
                break;
            }
        } else {
            match bytes[pos] {
                b'\\' if pos + 1 < bytes.len() && bytes[pos + 1].is_ascii_punctuation() => {
                    pos += 2;
                }
                b'`' => {
                    pos = skip_code_span(bytes, pos);
                }
                b'<' if bytes[pos..].starts_with(b"<!--") => {
                    let start = pos;
                    if let Some(end_rel) = find_bytes(&bytes[start + 4..], b"-->") {
                        let inner_end = start + 4 + end_rel;
                        let end = inner_end + 3;
                        parse_directive_comment(&line[start + 4..inner_end], &mut directives);
                        ranges.push((start, end));
                        pos = end;
                    } else {
                        parse_directive_comment(&line[start + 4..], &mut directives);
                        ranges.push((start, bytes.len()));
                        *in_comment = true;
                        break;
                    }
                }
                _ => pos += 1,
            }
        }
    }

    (mask_ranges(line, &ranges), directives)
}

fn parse_directive_comment(inner: &str, out: &mut Vec<Directive>) {
    let trimmed = inner.trim();
    if let Some(rest) = trimmed.strip_prefix("sloplint-disable-file") {
        if rest.is_empty() || rest.starts_with(char::is_whitespace) {
            out.push(Directive::DisableFile(DisableFilter::parse_rule_list(rest)));
        }
    } else if let Some(rest) = trimmed.strip_prefix("sloplint-disable-next-line") {
        if rest.is_empty() || rest.starts_with(char::is_whitespace) {
            out.push(Directive::DisableNextLine(DisableFilter::parse_rule_list(
                rest,
            )));
        }
    } else if let Some(rest) = trimmed.strip_prefix("sloplint-disable-line") {
        if rest.is_empty() || rest.starts_with(char::is_whitespace) {
            out.push(Directive::DisableLine(DisableFilter::parse_rule_list(rest)));
        }
    } else if let Some(rest) = trimmed.strip_prefix("sloplint-disable") {
        if rest.is_empty() || rest.starts_with(char::is_whitespace) {
            out.push(Directive::DisableBlock(DisableFilter::parse_rule_list(
                rest,
            )));
        }
    } else if trimmed == "sloplint-enable" {
        out.push(Directive::EnableBlock);
    }
}

/// Masks Markdown link destinations `](...)`, autolinks `<https://...>`, and bare URLs
/// while preserving exact Unicode scalar column positions via `Cow`.
pub(super) fn mask_urls_and_link_targets(line: &str) -> Cow<'_, str> {
    if !line.contains("](") && !line.contains("://") {
        return Cow::Borrowed(line);
    }

    let bytes = line.as_bytes();
    let mut ranges: Vec<(usize, usize)> = Vec::new();

    // 1. Collect Markdown inline link targets `](...)`, skipping inside inline code spans.
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_punctuation() {
            i += 2;
            continue;
        }
        if bytes[i] == b'`' {
            i = skip_code_span(bytes, i);
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b']' && bytes[i + 1] == b'(' {
            let start = i + 2;
            let mut depth = 1usize;
            let mut j = start;
            while j < bytes.len() && depth > 0 {
                match bytes[j] {
                    b'\\' if j + 1 < bytes.len() && bytes[j + 1].is_ascii_punctuation() => {
                        j += 2;
                    }
                    b'(' => {
                        depth += 1;
                        j += 1;
                    }
                    b')' => {
                        depth -= 1;
                        if depth == 0 && start < j {
                            ranges.push((start, j));
                        }
                        j += 1;
                    }
                    _ => j += 1,
                }
            }
            i = j;
            continue;
        }
        i += 1;
    }

    // 2. Collect autolinks `<scheme://...>` and bare URLs `https?://...` / `file://...`
    // in linear time without redundant UTF-8 re-validation.
    let mut pos = 0;
    while pos < bytes.len() {
        if bytes[pos] == b'\\' && pos + 1 < bytes.len() && bytes[pos + 1].is_ascii_punctuation() {
            pos += 2;
            continue;
        }
        if bytes[pos] == b'`' {
            pos = skip_code_span(bytes, pos);
            continue;
        }
        if let Some(scheme_len) = match_url_scheme(&bytes[pos..]) {
            let start = pos;
            let mut end = pos + scheme_len;
            let mut open_parens = 0usize;
            while end < bytes.len() {
                let Some(ch) = line[end..].chars().next() else {
                    break;
                };
                if ch == '(' {
                    open_parens += 1;
                    end += 1;
                    continue;
                }
                if ch == ')' {
                    if open_parens > 0 {
                        open_parens -= 1;
                        end += 1;
                        continue;
                    }
                    break;
                }
                if is_url_terminator(ch) {
                    break;
                }
                end += ch.len_utf8();
            }
            if start < end {
                ranges.push((start, end));
            }
            pos = end;
            continue;
        }
        let step = if bytes[pos].is_ascii() {
            1
        } else {
            line[pos..].chars().next().map_or(1, char::len_utf8)
        };
        pos += step;
    }

    mask_ranges(line, &ranges)
}

/// Masks inline code spans `` `...` `` with equal-char-count `0x1F` sentinels.
pub(super) fn mask_inline_code_spans(line: &str) -> Cow<'_, str> {
    if !line.contains('`') {
        return Cow::Borrowed(line);
    }

    let bytes = line.as_bytes();
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_punctuation() {
            i += 2;
            continue;
        }
        if bytes[i] != b'`' {
            i += 1;
            continue;
        }
        let ticks = bytes[i..].iter().take_while(|&&b| b == b'`').count();
        let start = i;
        let search = i + ticks;
        if let Some(close_end) = find_closing_ticks(bytes, search, ticks) {
            ranges.push((start, close_end));
            i = close_end;
        } else {
            i = search;
        }
    }

    mask_ranges(line, &ranges)
}

/// Replaces sorted or overlapping byte ranges with an equal number of Unicode scalar
/// `'\u{001F}'` sentinels so 1-based char columns stay exact across multi-byte UTF-8 spans.
fn mask_ranges<'a>(line: &'a str, ranges: &[(usize, usize)]) -> Cow<'a, str> {
    if ranges.is_empty() {
        return Cow::Borrowed(line);
    }
    let mut sorted: Vec<(usize, usize)> = ranges.to_vec();
    sorted.sort_unstable_by_key(|&(start, _)| start);

    let mut out = String::with_capacity(line.len());
    let mut cursor = 0;
    for (raw_start, raw_end) in sorted {
        let start = raw_start.max(cursor).min(line.len());
        let end = raw_end.min(line.len());
        if start >= end {
            continue;
        }
        out.push_str(&line[cursor..start]);
        let char_count = line[start..end].chars().count();
        for _ in 0..char_count {
            out.push('\u{001F}');
        }
        cursor = end;
    }
    out.push_str(&line[cursor..]);
    Cow::Owned(out)
}

fn skip_code_span(buf: &[u8], start: usize) -> usize {
    let ticks = buf[start..].iter().take_while(|&&b| b == b'`').count();
    find_closing_ticks(buf, start + ticks, ticks).unwrap_or(start + ticks)
}

fn find_closing_ticks(buf: &[u8], mut pos: usize, ticks: usize) -> Option<usize> {
    while pos < buf.len() {
        if buf[pos] == b'`' {
            let run = buf[pos..].iter().take_while(|&&b| b == b'`').count();
            if run == ticks {
                return Some(pos + run);
            }
            pos += run;
        } else {
            pos += 1;
        }
    }
    None
}

fn match_url_scheme(slice: &[u8]) -> Option<usize> {
    for prefix in [b"https://".as_slice(), b"http://", b"file://"] {
        if slice.len() >= prefix.len() && slice[..prefix.len()].eq_ignore_ascii_case(prefix) {
            return Some(prefix.len());
        }
    }
    None
}

fn is_url_terminator(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(
            ch,
            ')' | ']'
                | '>'
                | '"'
                | '\''
                | '`'
                | ','
                | ';'
                | '、'
                | '，'
                | '。'
                | '；'
                | '：'
                | '（'
                | '）'
                | '【'
                | '】'
                | '「'
                | '」'
                | '“'
                | '”'
        )
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn strip_blockquote_prefix(mut line: &str) -> &str {
    loop {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix('>') {
            line = rest;
        } else {
            return line;
        }
    }
}

fn parse_opening_fence(rest: &str) -> Option<(u8, usize)> {
    let first = *rest.as_bytes().first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let count = rest.bytes().take_while(|&b| b == first).count();
    if count < 3 {
        return None;
    }
    if first == b'`' && rest.as_bytes()[count..].contains(&b'`') {
        return None;
    }
    Some((first, count))
}

fn is_closing_fence(rest: &str, fence_char: u8, min_len: usize) -> bool {
    let count = rest.bytes().take_while(|&b| b == fence_char).count();
    count >= min_len && rest[count..].trim().is_empty()
}

fn is_link_reference_def(line: &str) -> bool {
    let trimmed = line.trim_start();
    if !trimmed.starts_with('[') {
        return false;
    }
    let Some(close) = trimmed.find("]:") else {
        return false;
    };
    if close <= 1 || trimmed[1..close].contains('[') {
        return false;
    }
    let after = trimmed[close + 2..].trim();
    if after.is_empty() {
        return false;
    }
    if let Some(after_lt) = after.strip_prefix('<') {
        let Some(gt_idx) = after_lt.find('>') else {
            return false;
        };
        let trailing = after_lt[gt_idx + 1..].trim();
        return trailing.is_empty() || trailing.starts_with(['"', '\'', '(']);
    }

    let mut parts = after.split_whitespace();
    let Some(dest) = parts.next() else {
        return false;
    };
    let trailing = after[dest.len()..].trim();
    if !trailing.is_empty() && !trailing.starts_with(['"', '\'', '(']) {
        return false;
    }
    dest.contains("://")
        || dest.starts_with("mailto:")
        || dest.starts_with('/')
        || dest.starts_with("./")
        || dest.starts_with("../")
        || dest.starts_with('#')
}

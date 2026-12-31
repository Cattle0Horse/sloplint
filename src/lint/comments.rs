//! String- and regex-aware comment extractor for `#`, `//`, `/* */`, Rust, Go, CSS, and Astro files.
//! Scans both English and CJK comments with audited inline suppression directives.

use super::{
    CommentStyle, CompiledLintPlan, DisableFilter, FileLintOverrides, LintReport, RuleScope,
    SuppressionTracker, contains_han,
    markdown::{mask_inline_code_spans, mask_urls_and_link_targets},
    rules::{self, SegmentCtx},
};

struct CommentChunk<'a> {
    line: usize,
    /// 0-based Unicode scalar column offset of `text` within the source line.
    col_offset: usize,
    text: &'a str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SlashDialect {
    Generic,
    Rust,
    Go,
    Css,
}

pub(super) fn lint_comments(
    content: &str,
    style: CommentStyle,
    plan: &CompiledLintPlan<'_>,
    overrides: &FileLintOverrides,
) -> LintReport {
    let body = content.strip_prefix('\u{FEFF}').unwrap_or(content);
    let raw_lines: Vec<&str> = body
        .lines()
        .map(|l| l.strip_suffix('\r').unwrap_or(l))
        .collect();

    let chunks = match style {
        CommentStyle::Hash => extract_hash_comments(body),
        CommentStyle::Slash => extract_slash_comments(body, SlashDialect::Generic),
        CommentStyle::Rust => extract_slash_comments(body, SlashDialect::Rust),
        CommentStyle::Go => extract_slash_comments(body, SlashDialect::Go),
        CommentStyle::Css => extract_slash_comments(body, SlashDialect::Css),
        CommentStyle::Astro => extract_astro_comments(body),
    };

    let mut diagnostics = Vec::new();
    let mut tracker = SuppressionTracker::default();
    let mut file_directive_ids: Vec<usize> = Vec::new();
    let mut next_line_directive: Option<(usize, usize)> = None;

    for chunk in chunks {
        let raw_line = raw_lines
            .get(chunk.line.saturating_sub(1))
            .copied()
            .unwrap_or(chunk.text);

        if let Some((target_line, _)) = next_line_directive
            && chunk.line > target_line
        {
            next_line_directive = None;
        }

        let mut active_ids = file_directive_ids.clone();
        if let Some((target_line, id)) = next_line_directive
            && target_line == chunk.line
        {
            active_ids.push(id);
        }

        // Strip trailing inline `sloplint-ignore[...]: reason` before running lint rules
        // so the directive reason text itself is never flagged by rules like `forbid-cjk-comments`.
        let effective_text = match parse_comment_directive(chunk.text) {
            Some(CommentDirective::IgnoreFile {
                col_chars,
                filter,
                reason,
            }) => {
                let id = tracker.register(
                    chunk.line,
                    chunk.col_offset + col_chars + 1,
                    filter,
                    reason,
                    raw_line,
                );
                file_directive_ids.push(id);
                continue;
            }
            Some(CommentDirective::IgnoreNextLine {
                col_chars,
                filter,
                reason,
            }) => {
                let id = tracker.register(
                    chunk.line,
                    chunk.col_offset + col_chars + 1,
                    filter,
                    reason,
                    raw_line,
                );
                next_line_directive = Some((chunk.line + 1, id));
                continue;
            }
            Some(CommentDirective::Inline {
                byte_idx,
                col_chars,
                filter,
                reason,
            }) => {
                let id = tracker.register(
                    chunk.line,
                    chunk.col_offset + col_chars + 1,
                    filter,
                    reason,
                    raw_line,
                );
                active_ids.push(id);
                &chunk.text[..byte_idx]
            }
            None => chunk.text,
        };

        if effective_text.trim().is_empty() {
            continue;
        }

        let mut candidates = Vec::new();

        // 1. `Raw` scope inside comment (catches URL tracking residue and invisible chars).
        let raw_ctx = SegmentCtx {
            scope: RuleScope::Raw,
            line_no: chunk.line,
            col_offset: chunk.col_offset,
            raw_line,
            is_paragraph_start: true,
            is_paragraph_end: true,
        };
        rules::check_chat_artifacts(effective_text, &raw_ctx, plan, true, &mut candidates);
        rules::check_declarative_rules(effective_text, &raw_ctx, plan, &mut candidates);

        // 2. `Comment` scope: runs on BOTH English and CJK comments.
        let comment_ctx = SegmentCtx {
            scope: RuleScope::Comment,
            line_no: chunk.line,
            col_offset: chunk.col_offset,
            raw_line,
            is_paragraph_start: true,
            is_paragraph_end: true,
        };
        rules::check_elision_comment(effective_text, &comment_ctx, plan, &mut candidates);

        if contains_han(effective_text) {
            rules::check_forbid_cjk_comment(
                effective_text,
                &comment_ctx,
                overrides.forbid_cjk_comments,
                &mut candidates,
            );
        }

        let masked_urls = mask_urls_and_link_targets(effective_text);
        let masked_prose = mask_inline_code_spans(&masked_urls);

        if contains_han(effective_text) {
            rules::check_zh_slash(&masked_prose, &comment_ctx, plan, &mut candidates);
        }
        rules::check_declarative_rules(&masked_prose, &comment_ctx, plan, &mut candidates);

        for diag in candidates {
            if !tracker.is_suppressed(&diag.rule, &overrides.ignored_rules, &active_ids) {
                diagnostics.push(diag);
            }
        }
    }

    let suppressions = tracker.finalize(
        &file_directive_ids,
        &overrides.ignored_rules,
        plan.suppressions,
        &mut diagnostics,
    );

    LintReport {
        diagnostics,
        suppressions,
    }
}

enum CommentDirective {
    IgnoreFile {
        col_chars: usize,
        filter: DisableFilter,
        reason: Option<String>,
    },
    IgnoreNextLine {
        col_chars: usize,
        filter: DisableFilter,
        reason: Option<String>,
    },
    Inline {
        byte_idx: usize,
        col_chars: usize,
        filter: DisableFilter,
        reason: Option<String>,
    },
}

/// Parses at most one `sloplint-ignore*` directive outside inline backtick spans,
/// masking once to locate the keyword and extracting `[rules]: reason` from the original
/// unmasked comment text so backticks inside reason text are preserved verbatim.
fn parse_comment_directive(text: &str) -> Option<CommentDirective> {
    if !text.contains("sloplint-ignore") {
        return None;
    }
    let masked = mask_inline_code_spans(text);
    let locate = |keyword: &str| -> Option<(usize, usize, &str)> {
        let masked_idx = masked.find(keyword)?;
        let col_chars = masked[..masked_idx].chars().count();
        let orig_byte_idx = text
            .char_indices()
            .nth(col_chars)
            .map_or(text.len(), |(b, _)| b);
        let after = text.get(orig_byte_idx + keyword.len()..)?;
        Some((orig_byte_idx, col_chars, after))
    };

    if let Some((_, col_chars, after)) = locate("sloplint-ignore-file") {
        let (filter, reason) = parse_bracket_rules_and_reason(after);
        return Some(CommentDirective::IgnoreFile {
            col_chars,
            filter,
            reason,
        });
    }
    if let Some((_, col_chars, after)) = locate("sloplint-ignore-next-line") {
        let (filter, reason) = parse_bracket_rules_and_reason(after);
        return Some(CommentDirective::IgnoreNextLine {
            col_chars,
            filter,
            reason,
        });
    }
    if let Some((byte_idx, col_chars, after)) = locate("sloplint-ignore") {
        let (filter, reason) = parse_bracket_rules_and_reason(after);
        return Some(CommentDirective::Inline {
            byte_idx,
            col_chars,
            filter,
            reason,
        });
    }
    None
}

fn parse_bracket_rules_and_reason(rest: &str) -> (DisableFilter, Option<String>) {
    let trimmed = rest.trim_start();
    let (filter, after_rules) = if let Some(after_open) = trimmed.strip_prefix('[')
        && let Some(close) = after_open.find(']')
    {
        (
            DisableFilter::parse_rule_list(&after_open[..close]),
            &after_open[close + 1..],
        )
    } else {
        (DisableFilter::all(), trimmed)
    };

    let reason = after_rules
        .trim_start()
        .strip_prefix(':')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    (filter, reason)
}

fn extract_hash_comments(body: &str) -> Vec<CommentChunk<'_>> {
    let mut chunks = Vec::new();
    let mut in_triple: Option<&'static [u8]> = None;

    for (idx, raw_line) in body.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
        let bytes = line.as_bytes();
        let mut i = 0;
        let mut in_double = false;
        let mut in_single = false;
        let mut in_backtick = false;

        while i < bytes.len() {
            if let Some(delim) = in_triple {
                if bytes[i..].starts_with(delim) {
                    in_triple = None;
                    i += 3;
                } else if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }
            if in_double {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'"' {
                    in_double = false;
                }
                i += 1;
                continue;
            }
            if in_single {
                if bytes[i] == b'\\'
                    && i + 1 < bytes.len()
                    && bytes[i + 1] == b'\''
                    && bytes[i + 2..].contains(&b'\'')
                {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'\'' {
                    in_single = false;
                }
                i += 1;
                continue;
            }
            if in_backtick {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 2;
                    continue;
                }
                if bytes[i] == b'`' {
                    in_backtick = false;
                }
                i += 1;
                continue;
            }

            if bytes[i..].starts_with(b"\"\"\"") {
                in_triple = Some(b"\"\"\"");
                i += 3;
                continue;
            }
            if bytes[i..].starts_with(b"'''") {
                in_triple = Some(b"'''");
                i += 3;
                continue;
            }

            match bytes[i] {
                b'"' => in_double = true,
                b'\'' => {
                    if i == 0 || !bytes[i - 1].is_ascii_alphanumeric() {
                        in_single = true;
                    }
                }
                b'`' => in_backtick = true,
                b'#' => {
                    if is_shell_or_url_hash(bytes, i) {
                        i += 1;
                        continue;
                    }
                    let rest = &line[i + 1..];
                    if (line_no == 1 && rest.starts_with('!')) || rest.starts_with(':') {
                        break;
                    }
                    let col_offset = line[..i + 1].chars().count();
                    chunks.push(CommentChunk {
                        line: line_no,
                        col_offset,
                        text: rest,
                    });
                    break;
                }
                _ => {}
            }
            i += 1;
        }
    }

    chunks
}

fn is_shell_or_url_hash(bytes: &[u8], hash_idx: usize) -> bool {
    if hash_idx > 0 && bytes[hash_idx - 1] == b'$' {
        return true;
    }
    if hash_idx >= 2 && bytes[hash_idx - 2] == b'$' && bytes[hash_idx - 1] == b'{' {
        return true;
    }
    let mut start = hash_idx;
    while start > 0 && !matches!(bytes[start - 1], b' ' | b'\t' | b'"' | b'\'' | b'(' | b'<') {
        start -= 1;
    }
    bytes[start..hash_idx]
        .windows(3)
        .any(|window| window == b"://")
}

fn extract_slash_comments(body: &str, dialect: SlashDialect) -> Vec<CommentChunk<'_>> {
    extract_slash_comments_with_offset(body, 0, 0, dialect)
}

fn extract_slash_comments_with_offset(
    body: &str,
    line_offset: usize,
    first_line_col_offset: usize,
    dialect: SlashDialect,
) -> Vec<CommentChunk<'_>> {
    let mut chunks = Vec::new();
    let bytes = body.as_bytes();
    let mut i = 0;
    let mut line_no = line_offset + 1;
    let mut line_start = 0;
    let mut block_comment_depth: usize = 0;
    let mut in_double_string = false;
    let mut in_backtick = false;
    let mut in_raw_rust_string: Option<usize> = None;
    let mut regex_allowed = true;

    let col_base = |cur_line: usize| -> usize {
        if cur_line == line_offset + 1 {
            first_line_col_offset
        } else {
            0
        }
    };

    while i < bytes.len() {
        if bytes[i] == b'\n' {
            line_no += 1;
            line_start = i + 1;
            i += 1;
            continue;
        }

        if let Some(hashes) = in_raw_rust_string {
            if bytes[i] == b'"' && count_hashes(bytes, i + 1) >= hashes {
                i += 1 + hashes;
                in_raw_rust_string = None;
                regex_allowed = false;
            } else {
                i += 1;
            }
            continue;
        }

        if in_double_string {
            if bytes[i] == b'\\' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                    line_no += 1;
                    line_start = i + 2;
                    i += 2;
                } else if i + 2 < bytes.len() && bytes[i + 1] == b'\r' && bytes[i + 2] == b'\n' {
                    line_no += 1;
                    line_start = i + 3;
                    i += 3;
                } else if i + 1 < bytes.len() {
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }
            if bytes[i] == b'"' {
                in_double_string = false;
                regex_allowed = false;
            }
            i += 1;
            continue;
        }

        if block_comment_depth > 0 {
            let chunk_start = i;
            let mut end = i;
            let mut closed_now = false;
            while end < bytes.len() && bytes[end] != b'\n' {
                if dialect == SlashDialect::Rust
                    && end + 1 < bytes.len()
                    && bytes[end] == b'/'
                    && bytes[end + 1] == b'*'
                {
                    block_comment_depth += 1;
                    end += 2;
                    continue;
                }
                if end + 1 < bytes.len() && bytes[end] == b'*' && bytes[end + 1] == b'/' {
                    block_comment_depth -= 1;
                    if block_comment_depth == 0 {
                        closed_now = true;
                        break;
                    }
                    end += 2;
                    continue;
                }
                end += 1;
            }
            let raw_text = body[chunk_start..end]
                .strip_suffix('\r')
                .unwrap_or(&body[chunk_start..end]);
            let trimmed_prefix = raw_text.trim_start_matches([' ', '\t', '*']);
            let prefix_len = raw_text.len() - trimmed_prefix.len();
            let col_offset =
                col_base(line_no) + body[line_start..chunk_start + prefix_len].chars().count();
            if !trimmed_prefix.is_empty() {
                chunks.push(CommentChunk {
                    line: line_no,
                    col_offset,
                    text: trimmed_prefix,
                });
            }
            i = if closed_now { end + 2 } else { end };
            continue;
        }

        if in_backtick {
            if dialect != SlashDialect::Go && bytes[i] == b'\\' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                    line_no += 1;
                    line_start = i + 2;
                    i += 2;
                } else if i + 2 < bytes.len() && bytes[i + 1] == b'\r' && bytes[i + 2] == b'\n' {
                    line_no += 1;
                    line_start = i + 3;
                    i += 3;
                } else if i + 1 < bytes.len() {
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }
            if bytes[i] == b'`' {
                in_backtick = false;
                regex_allowed = false;
            }
            i += 1;
            continue;
        }

        if dialect == SlashDialect::Rust && bytes[i] == b'r' && is_rust_raw_prefix(bytes, i) {
            let hashes = count_hashes(bytes, i + 1);
            if i + 1 + hashes < bytes.len() && bytes[i + 1 + hashes] == b'"' {
                in_raw_rust_string = Some(hashes);
                i += 2 + hashes;
                continue;
            }
        }

        match bytes[i] {
            b'"' => {
                if dialect == SlashDialect::Rust {
                    in_double_string = true;
                    i += 1;
                } else {
                    i = skip_quoted_single_line(bytes, i, b'"', &mut line_no, &mut line_start);
                    regex_allowed = false;
                }
            }
            b'\'' => {
                if dialect == SlashDialect::Rust {
                    if let Some(next_i) = skip_rust_char_literal(body, i) {
                        i = next_i;
                    } else {
                        i += 1;
                    }
                } else {
                    i = skip_quoted_single_line(bytes, i, b'\'', &mut line_no, &mut line_start);
                }
                regex_allowed = false;
            }
            b'`' if matches!(dialect, SlashDialect::Generic | SlashDialect::Go) => {
                in_backtick = true;
                i += 1;
            }
            b'/' if dialect != SlashDialect::Css && i + 1 < bytes.len() && bytes[i + 1] == b'/' => {
                let mut start = i + 2;
                if start < bytes.len() && matches!(bytes[start], b'/' | b'!') {
                    start += 1;
                }
                let mut end = start;
                while end < bytes.len() && bytes[end] != b'\n' {
                    end += 1;
                }
                let text = body[start..end]
                    .strip_suffix('\r')
                    .unwrap_or(&body[start..end]);
                let col_offset = col_base(line_no) + body[line_start..start].chars().count();
                chunks.push(CommentChunk {
                    line: line_no,
                    col_offset,
                    text,
                });
                i = end;
            }
            b'/' if i + 1 < bytes.len() && bytes[i + 1] == b'*' => {
                block_comment_depth = 1;
                i += 2;
            }
            b'/' if dialect == SlashDialect::Generic && regex_allowed => {
                if let Some(end) = scan_js_regex_literal(bytes, i) {
                    i = end;
                    regex_allowed = false;
                } else {
                    i += 1;
                    regex_allowed = true;
                }
            }
            b' ' | b'\t' | b'\r' => {
                i += 1;
            }
            b'(' | b'[' | b'{' | b',' | b';' | b':' | b'=' | b'!' | b'?' | b'&' | b'|' | b'^'
            | b'~' | b'+' | b'-' | b'*' | b'%' | b'<' | b'>' | b'/' => {
                regex_allowed = true;
                i += 1;
            }
            b')' | b']' | b'}' => {
                regex_allowed = false;
                i += 1;
            }
            b if b.is_ascii_alphabetic() || b == b'_' || b == b'$' => {
                let start = i;
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'$')
                {
                    i += 1;
                }
                let ident = &body[start..i];
                regex_allowed = is_js_regex_prefix_keyword(ident);
            }
            b if b.is_ascii_digit() => {
                while i < bytes.len()
                    && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'.')
                {
                    i += 1;
                }
                regex_allowed = false;
            }
            _ => {
                i += 1;
            }
        }
    }

    chunks
}

fn is_rust_raw_prefix(bytes: &[u8], r_idx: usize) -> bool {
    if r_idx == 0 {
        return true;
    }
    let prev = bytes[r_idx - 1];
    if !is_ident_byte(prev) {
        return true;
    }
    matches!(prev, b'b' | b'c') && (r_idx == 1 || !is_ident_byte(bytes[r_idx - 2]))
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_js_regex_prefix_keyword(ident: &str) -> bool {
    matches!(
        ident,
        "return"
            | "throw"
            | "case"
            | "in"
            | "of"
            | "typeof"
            | "void"
            | "delete"
            | "yield"
            | "await"
            | "new"
            | "else"
            | "do"
    )
}

fn scan_js_regex_literal(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start + 1;
    let mut in_class = false;
    while i < bytes.len() {
        match bytes[i] {
            b'\n' | b'\r' => return None,
            b'\\' => {
                if i + 1 >= bytes.len() || matches!(bytes[i + 1], b'\n' | b'\r') {
                    return None;
                }
                i += 2;
            }
            b'[' => {
                in_class = true;
                i += 1;
            }
            b']' => {
                in_class = false;
                i += 1;
            }
            b'/' if !in_class => {
                i += 1;
                while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                    i += 1;
                }
                return Some(i);
            }
            _ => i += 1,
        }
    }
    None
}

fn extract_astro_comments(body: &str) -> Vec<CommentChunk<'_>> {
    let mut chunks = Vec::new();

    if let Some(after_open) = body
        .strip_prefix("---\n")
        .or_else(|| body.strip_prefix("---\r\n"))
    {
        let open_len = body.len() - after_open.len();
        if let Some(close_rel) = find_astro_frontmatter_close(after_open) {
            let fm = &after_open[..close_rel];
            chunks.extend(extract_slash_comments_with_offset(
                fm,
                1,
                0,
                SlashDialect::Generic,
            ));
            let rest = &body[open_len + close_rel..];
            let rest_line_offset = body[..open_len + close_rel]
                .bytes()
                .filter(|&b| b == b'\n')
                .count();
            extract_astro_tag_blocks(rest, rest_line_offset, &mut chunks);
            return chunks;
        }
    }

    extract_astro_tag_blocks(body, 0, &mut chunks);
    chunks
}

fn find_astro_frontmatter_close(after_open: &str) -> Option<usize> {
    let mut offset = 0;
    for raw in after_open.split_inclusive('\n') {
        if raw.trim() == "---" {
            return Some(offset);
        }
        offset += raw.len();
    }
    None
}

fn extract_astro_tag_blocks<'a>(
    rest: &'a str,
    base_line_offset: usize,
    out: &mut Vec<CommentChunk<'a>>,
) {
    let bytes = rest.as_bytes();
    let mut pos = 0;

    while pos < bytes.len() {
        if bytes[pos..].starts_with(b"<!--") {
            if let Some(end_rel) = find_bytes(&bytes[pos + 4..], b"-->") {
                pos += 4 + end_rel + 3;
                continue;
            }
            break;
        }

        if bytes[pos] != b'<' {
            pos += 1;
            continue;
        }

        let matched = if match_astro_open_tag(bytes, pos, b"script") {
            Some((b"script".as_slice(), SlashDialect::Generic))
        } else if match_astro_open_tag(bytes, pos, b"style") {
            Some((b"style".as_slice(), SlashDialect::Css))
        } else {
            None
        };

        let Some((tag_name, dialect)) = matched else {
            pos += 1;
            continue;
        };

        let Some((gt_idx, self_closing)) = find_html_tag_close(bytes, pos + 1 + tag_name.len())
        else {
            break;
        };
        let body_start = gt_idx + 1;
        if self_closing {
            pos = body_start;
            continue;
        }

        let Some((close_start, close_end)) = find_astro_close_tag(bytes, body_start, tag_name)
        else {
            break;
        };

        let block = &rest[body_start..close_start];
        let before = &rest[..body_start];
        let line_offset = base_line_offset + before.bytes().filter(|&b| b == b'\n').count();
        let last_nl = before.rfind('\n').map_or(0, |nl| nl + 1);
        let first_line_col_offset = before[last_nl..].chars().count();

        out.extend(extract_slash_comments_with_offset(
            block,
            line_offset,
            first_line_col_offset,
            dialect,
        ));
        pos = close_end;
    }
}

fn match_astro_open_tag(bytes: &[u8], pos: usize, tag_name: &[u8]) -> bool {
    let start = pos + 1;
    let end = start + tag_name.len();
    if end > bytes.len() || !bytes[start..end].eq_ignore_ascii_case(tag_name) {
        return false;
    }
    bytes
        .get(end)
        .is_some_and(|&b| b == b'>' || b == b'/' || matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
}

fn find_html_tag_close(bytes: &[u8], mut i: usize) -> Option<(usize, bool)> {
    let mut quote: Option<u8> = None;
    while i < bytes.len() {
        let b = bytes[i];
        if let Some(q) = quote {
            if b == q {
                quote = None;
            }
        } else {
            match b {
                b'"' | b'\'' => quote = Some(b),
                b'>' => {
                    let mut back = i;
                    while back > 0 && bytes[back - 1].is_ascii_whitespace() {
                        back -= 1;
                    }
                    let self_closing = back > 0 && bytes[back - 1] == b'/';
                    return Some((i, self_closing));
                }
                _ => {}
            }
        }
        i += 1;
    }
    None
}

fn find_astro_close_tag(bytes: &[u8], start: usize, tag_name: &[u8]) -> Option<(usize, usize)> {
    let mut i = start;
    while i + 2 + tag_name.len() < bytes.len() {
        if bytes[i] == b'<'
            && bytes[i + 1] == b'/'
            && bytes[i + 2..i + 2 + tag_name.len()].eq_ignore_ascii_case(tag_name)
        {
            let mut j = i + 2 + tag_name.len();
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'>' {
                return Some((i, j + 1));
            }
        }
        i += 1;
    }
    None
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

fn count_hashes(bytes: &[u8], mut pos: usize) -> usize {
    let mut count = 0;
    while pos < bytes.len() && bytes[pos] == b'#' {
        count += 1;
        pos += 1;
    }
    count
}

fn skip_quoted_single_line(
    bytes: &[u8],
    start: usize,
    quote: u8,
    line_no: &mut usize,
    line_start: &mut usize,
) -> usize {
    let mut i = start + 1;
    while i < bytes.len() && bytes[i] != b'\n' {
        if bytes[i] == b'\\' {
            if i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
                *line_no += 1;
                *line_start = i + 2;
                i += 2;
                continue;
            }
            if i + 2 < bytes.len() && bytes[i + 1] == b'\r' && bytes[i + 2] == b'\n' {
                *line_no += 1;
                *line_start = i + 3;
                i += 3;
                continue;
            }
            if i + 1 < bytes.len() {
                i += 2;
                continue;
            }
        }
        if bytes[i] == quote {
            return i + 1;
        }
        i += 1;
    }
    i
}

fn skip_rust_char_literal(body: &str, start: usize) -> Option<usize> {
    let rest = &body[start + 1..];
    let mut chars = rest.char_indices();
    let (_, first) = chars.next()?;
    if first == '\n' || first == '\r' || first == '\'' {
        return None;
    }
    if first == '\\' {
        for (rel, ch) in chars {
            if ch == '\n' || ch == '\r' {
                return None;
            }
            if ch == '\'' {
                return Some(start + 1 + rel + 1);
            }
            if rel > 10 {
                return None;
            }
        }
        None
    } else {
        let (rel, next) = chars.next()?;
        if next == '\'' {
            Some(start + 1 + rel + 1)
        } else {
            None
        }
    }
}

//! String- and regex-aware comment extractor for `#`, `//`, `/* */`, Rust, Go, CSS, and Astro files.

use super::{
    CommentStyle, CompiledLintPlan, Diagnostic, DisableFilter, FileLintOverrides, contains_han,
    markdown::{mask_inline_code_spans, mask_urls_and_link_targets},
    rules,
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
) -> Vec<Diagnostic> {
    let body = content.strip_prefix('\u{FEFF}').unwrap_or(content);
    let chunks = match style {
        CommentStyle::Hash => extract_hash_comments(body),
        CommentStyle::Slash => extract_slash_comments(body, SlashDialect::Generic),
        CommentStyle::Rust => extract_slash_comments(body, SlashDialect::Rust),
        CommentStyle::Go => extract_slash_comments(body, SlashDialect::Go),
        CommentStyle::Css => extract_slash_comments(body, SlashDialect::Css),
        CommentStyle::Astro => extract_astro_comments(body),
    };

    let mut diagnostics = Vec::new();
    let mut file_disabled = overrides.ignored_rules.clone();
    let mut next_line_disabled: Option<(usize, DisableFilter)> = None;

    for chunk in chunks {
        // Keep `next_line_disabled` active across every comment chunk on `target_line`
        // (e.g. multiple block comments on the same line); clear once we move past it.
        if let Some((target_line, _)) = &next_line_disabled
            && chunk.line > *target_line
        {
            next_line_disabled = None;
        }

        if let Some(file_filter) = parse_ignore_file(chunk.text) {
            file_disabled.merge(&file_filter);
            continue;
        }
        if let Some(next_filter) = parse_ignore_next_line(chunk.text) {
            next_line_disabled = Some((chunk.line + 1, next_filter));
            continue;
        }

        let mut disabled = file_disabled.clone();
        if let Some((target_line, filter)) = &next_line_disabled
            && *target_line == chunk.line
        {
            disabled.merge(filter);
        }
        if let Some(inline_filter) = parse_inline_ignore(chunk.text) {
            disabled.merge(&inline_filter);
        }

        // Skip pure ASCII comments quickly (also keeps zero false positives on English codebases).
        if !contains_han(chunk.text) {
            continue;
        }

        rules::check_forbid_cjk_comment(
            chunk.text,
            chunk.line,
            chunk.col_offset,
            overrides.forbid_cjk_comments,
            &disabled,
            &mut diagnostics,
        );

        let masked_urls = mask_urls_and_link_targets(chunk.text);
        rules::check_banned_terms(
            &masked_urls,
            chunk.line,
            chunk.col_offset,
            plan,
            &disabled,
            &mut diagnostics,
        );

        let masked_prose = mask_inline_code_spans(&masked_urls);
        rules::check_zh_slash(
            &masked_prose,
            chunk.line,
            chunk.col_offset,
            plan,
            &disabled,
            &mut diagnostics,
        );
    }

    diagnostics.retain(|d| !file_disabled.suppresses(d.rule));
    diagnostics
}

fn parse_ignore_file(text: &str) -> Option<DisableFilter> {
    let idx = text.find("sloplint-ignore-file")?;
    Some(parse_bracket_rules(
        &text[idx + "sloplint-ignore-file".len()..],
    ))
}

fn parse_ignore_next_line(text: &str) -> Option<DisableFilter> {
    let idx = text.find("sloplint-ignore-next-line")?;
    Some(parse_bracket_rules(
        &text[idx + "sloplint-ignore-next-line".len()..],
    ))
}

fn parse_inline_ignore(text: &str) -> Option<DisableFilter> {
    let idx = text.find("sloplint-ignore")?;
    let rest = &text[idx + "sloplint-ignore".len()..];
    if rest.starts_with("-next-line") || rest.starts_with("-file") {
        return None;
    }
    Some(parse_bracket_rules(rest))
}

fn parse_bracket_rules(rest: &str) -> DisableFilter {
    let trimmed = rest.trim_start();
    if let Some(after_open) = trimmed.strip_prefix('[')
        && let Some(close) = after_open.find(']')
    {
        return DisableFilter::parse_rule_list(&after_open[..close]);
    }
    DisableFilter::all()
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
                // Compare on raw byte slices so non-ASCII continuation bytes never panic.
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
                // Handle Python `\'` escapes when another closing `'` exists on the same line,
                // while still closing TOML literal strings like `'C:\dir\'`.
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
                    // Ignore apostrophes embedded in unquoted English words (e.g. YAML `don't`).
                    if i == 0 || !bytes[i - 1].is_ascii_alphanumeric() {
                        in_single = true;
                    }
                }
                b'`' => in_backtick = true,
                b'#' => {
                    // Skip shell `$#` / `${#var}` expansions and bare URL fragments `https://a#b`.
                    if is_shell_or_url_hash(bytes, i) {
                        i += 1;
                        continue;
                    }
                    let rest = &line[i + 1..];
                    // Skip shebangs (`#!`) and schema/tool directives (`#:schema ...`).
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
    // Check if `#` is part of an unquoted URL token containing `://`.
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
            // Go raw backtick strings have no escape sequences; JS template literals do.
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

        // Rust raw strings: `r#"..."#`, raw byte strings `br#"..."#`, raw C strings `cr#"..."#`.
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
                        i += 1; // Lifetime like `'a` or `'static`.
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
                // Skip doc-comment markers (`///` or `//!`).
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
    // Allow `br#"..."#` and `cr#"..."#` when `b`/`c` is not part of a longer identifier.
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

    // 1. Frontmatter `--- ... ---` (TypeScript/JavaScript comments).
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
        // Skip HTML comments so `<script>` inside `<!-- ... -->` is ignored.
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

        // Scan opening tag attributes respecting quoted strings so `>` inside attributes
        // does not prematurely terminate the opening tag.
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
    let bytes = body.as_bytes();
    if start + 2 >= bytes.len() {
        return None;
    }
    if bytes[start + 1] == b'\\' {
        // Escaped char like `'\''`, `'\n'`, `'\x7f'`, `'\u{1234}'`.
        let mut i = start + 2;
        while i < bytes.len() && i < start + 12 && bytes[i] != b'\n' {
            if bytes[i] == b'\'' {
                return Some(i + 1);
            }
            i += 1;
        }
        return None;
    }
    // `body` is valid UTF-8 and `start + 1` immediately follows ASCII `'`.
    let ch = body[start + 1..].chars().next()?;
    let end = start + 1 + ch.len_utf8();
    if bytes.get(end) == Some(&b'\'') {
        Some(end + 1)
    } else {
        None
    }
}

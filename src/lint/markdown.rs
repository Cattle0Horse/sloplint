//! Pure in-memory Markdown/MDX scanner powered by `pulldown-cmark`.
//!
//! Uses CommonMark + GFM event offsets to slice `prose`, `inline-code`, `heading`, and `raw`
//! scopes, skip code blocks and blockquotes (including indented code blocks and lazy blockquote
//! continuations), track nested `Tag::Item` semicolons, and audit HTML suppression directives
//! while preserving exact 1-based Unicode scalar line/column positions.

use std::{borrow::Cow, collections::BTreeMap, ops::Range};

use pulldown_cmark::{Event, LinkType, Options, Parser, Tag, TagEnd};

use super::{
    BuiltinRule, CompiledLintPlan, Diagnostic, DisableFilter, FileLintOverrides, LintReport,
    RuleScope, SuppressionTracker,
    rules::{self, SegmentCtx},
};

const UTF8_BOM: &str = "\u{FEFF}";

struct LineIndex<'a> {
    body: &'a str,
    starts: Vec<usize>,
    ends: Vec<usize>,
}

impl<'a> LineIndex<'a> {
    fn new(body: &'a str) -> Self {
        let mut starts = Vec::new();
        let mut ends = Vec::new();
        let bytes = body.as_bytes();
        let mut pos = 0;

        while pos < bytes.len() {
            let start = pos;
            let nl = bytes[pos..]
                .iter()
                .position(|&b| b == b'\n')
                .map_or(bytes.len(), |rel| pos + rel);
            let mut end = nl;
            if end > start && bytes[end - 1] == b'\r' {
                end -= 1;
            }
            starts.push(start);
            ends.push(end);
            pos = if nl < bytes.len() {
                nl + 1
            } else {
                bytes.len()
            };
        }

        Self { body, starts, ends }
    }

    fn len(&self) -> usize {
        self.starts.len()
    }

    fn raw_line(&self, line_idx: usize) -> &'a str {
        &self.body[self.starts[line_idx]..self.ends[line_idx]]
    }

    fn line_of_byte(&self, byte_pos: usize) -> usize {
        self.starts
            .partition_point(|&start| start <= byte_pos)
            .saturating_sub(1)
    }

    fn line_span(&self, range: &Range<usize>) -> Option<(usize, usize)> {
        if self.starts.is_empty() || range.start >= range.end {
            return None;
        }
        let first = self.line_of_byte(range.start);
        let last = self.line_of_byte(range.end.saturating_sub(1));
        Some((first, last))
    }

    fn clamp_to_line(&self, line_idx: usize, range: &Range<usize>) -> Option<(usize, usize)> {
        let line_start = self.starts[line_idx];
        let line_end = self.ends[line_idx];
        let s = range.start.max(line_start);
        let e = range.end.min(line_end);
        (s < e).then_some((s - line_start, e - line_start))
    }

    fn col_1based(&self, line_idx: usize, abs_byte: usize) -> usize {
        let line_start = self.starts[line_idx];
        let line_end = self.ends[line_idx];
        let clamped = abs_byte.clamp(line_start, line_end);
        self.body[line_start..clamped].chars().count() + 1
    }
}

#[derive(Default)]
struct LineInfo {
    /// Inside leading frontmatter or a fenced/indented code block (skip all checks).
    skip_all: bool,
    /// Inside a Markdown blockquote (skip prose/heading/inline-code/list-semicolons and preambles).
    in_blockquote: bool,
    /// Whether this line carries emitted non-HTML prose, heading, table, or list content.
    has_prose: bool,
    is_paragraph_start: bool,
    is_paragraph_end: bool,
    /// Line-local byte span of heading content (`Heading` scope).
    heading_span: Option<(usize, usize)>,
    /// Innermost non-blockquote `Tag::Item` ID owning this line's prose (for `list-semicolons`).
    list_item_id: Option<usize>,
    /// Line-local byte ranges of `<!-- ... -->` HTML comments (masked before all scopes).
    comment_masks: Vec<(usize, usize)>,
    /// Line-local byte ranges of inline code, link/image targets, autolinks, and inline HTML tags
    /// (masked before `Prose`, `Heading`, and `list-semicolons`).
    prose_masks: Vec<(usize, usize)>,
    /// Line-local inner byte spans of inline code spans (for `InlineCode` scope).
    inline_codes: Vec<(usize, usize)>,
    /// Suppression directives triggered on this line.
    directives: Vec<Directive>,
}

struct LinkFrame {
    range: Range<usize>,
    link_type: LinkType,
    label_end: usize,
}

struct ItemFrame {
    id: usize,
    tight_first: Option<usize>,
    tight_last: Option<usize>,
}

impl ItemFrame {
    fn flush_tight_paragraph(&mut self, lines: &mut [LineInfo]) {
        if let (Some(first), Some(last)) = (self.tight_first.take(), self.tight_last.take()) {
            lines[first].is_paragraph_start = true;
            lines[last].is_paragraph_end = true;
        }
    }
}

struct PendingListItem {
    start_line: usize,
    first_semi_line: Option<usize>,
    first_semi_col: Option<usize>,
    semicolon_count: usize,
    raw_snippet: String,
    raw_line: String,
    active_ids: Vec<usize>,
}

impl PendingListItem {
    fn flush(
        self,
        plan: &CompiledLintPlan<'_>,
        config_ignored: &DisableFilter,
        tracker: &mut SuppressionTracker,
        out: &mut Vec<Diagnostic>,
    ) {
        if !plan.list_semicolons.is_enabled() || self.semicolon_count <= plan.list_semicolons_max {
            return;
        }
        let rule_id = BuiltinRule::ListSemicolons.as_str();
        if tracker.is_suppressed(rule_id, config_ignored, &self.active_ids) {
            return;
        }
        out.push(Diagnostic {
            rule: rule_id.to_string(),
            severity: plan.list_semicolons,
            line: self.first_semi_line.unwrap_or(self.start_line),
            col: self.first_semi_col.unwrap_or(1),
            message: format!(
                "单条列表项包含 {} 个中文分号（上限 {}），建议按主题拆分为独立条目",
                self.semicolon_count, plan.list_semicolons_max
            ),
            snippet: self.raw_snippet,
            line_text: self.raw_line,
        });
    }
}

pub(super) fn lint_markdown(
    content: &str,
    plan: &CompiledLintPlan<'_>,
    overrides: &FileLintOverrides,
) -> LintReport {
    let body = content.strip_prefix(UTF8_BOM).unwrap_or(content);
    let index = LineIndex::new(body);
    if index.len() == 0 {
        return LintReport::default();
    }

    let line_infos = collect_markdown_structure(body, &index);

    let mut diagnostics = Vec::new();
    let mut tracker = SuppressionTracker::default();
    let mut file_directive_ids: Vec<usize> = Vec::new();
    let mut block_directive_ids: Vec<usize> = Vec::new();
    let mut next_line_directive_ids: Vec<usize> = Vec::new();
    let mut list_items: BTreeMap<usize, PendingListItem> = BTreeMap::new();

    for (line_idx, info) in line_infos.into_iter().enumerate() {
        let line_no = line_idx + 1;
        let line = index.raw_line(line_idx);
        let pending_next = std::mem::take(&mut next_line_directive_ids);

        if info.skip_all {
            continue;
        }

        let mut line_directive_ids: Vec<usize> = Vec::new();
        line_directive_ids.extend_from_slice(&file_directive_ids);
        line_directive_ids.extend_from_slice(&block_directive_ids);
        line_directive_ids.extend_from_slice(&pending_next);

        for directive in info.directives {
            match directive {
                Directive::Disable {
                    kind,
                    line_no: origin_line,
                    col,
                    filter,
                    reason,
                } => {
                    let origin_raw = index.raw_line(origin_line - 1);
                    let id = tracker.register(origin_line, col, filter, reason, origin_raw);
                    match kind {
                        DisableKind::File => {
                            file_directive_ids.push(id);
                            line_directive_ids.push(id);
                        }
                        DisableKind::Line => line_directive_ids.push(id),
                        DisableKind::NextLine => next_line_directive_ids.push(id),
                        DisableKind::Block => {
                            block_directive_ids.push(id);
                            line_directive_ids.push(id);
                        }
                    }
                }
                Directive::EnableBlock => block_directive_ids.clear(),
            }
        }

        let no_comments = mask_ranges(line, &info.comment_masks);
        let is_heading = info.heading_span.is_some();
        let mut line_candidates = Vec::new();

        // 1. `Raw` scope: runs on non-code lines with HTML comments masked, preserving URLs and
        // invisible characters so `chat-artifacts` catches link targets and link reference defs.
        let raw_ctx = SegmentCtx {
            scope: RuleScope::Raw,
            line_no,
            col_offset: 0,
            raw_line: line,
            is_paragraph_start: info.is_paragraph_start || is_heading,
            is_paragraph_end: info.is_paragraph_end || is_heading,
        };
        rules::check_chat_artifacts(
            &no_comments,
            &raw_ctx,
            plan,
            info.has_prose && !info.in_blockquote,
            &mut line_candidates,
        );
        rules::check_declarative_rules(&no_comments, &raw_ctx, plan, &mut line_candidates);

        // 2. `InlineCode` scope: checks inner text of CommonMark code spans outside blockquotes.
        if !info.in_blockquote {
            for (span_start, span_end) in info.inline_codes {
                if span_start < span_end && span_end <= no_comments.len() {
                    let span_text = &no_comments[span_start..span_end];
                    let col_offset = no_comments[..span_start].chars().count();
                    let code_ctx = SegmentCtx {
                        scope: RuleScope::InlineCode,
                        line_no,
                        col_offset,
                        raw_line: line,
                        is_paragraph_start: info.is_paragraph_start || is_heading,
                        is_paragraph_end: info.is_paragraph_end || is_heading,
                    };
                    rules::check_declarative_rules(
                        span_text,
                        &code_ctx,
                        plan,
                        &mut line_candidates,
                    );
                }
            }
        }

        // Apply CommonMark structural masks (inline code, link/image targets, autolinks, inline
        // HTML tags) plus bare URL masking (CommonMark does not autolink bare URLs).
        let masked_structural = mask_ranges(&no_comments, &info.prose_masks);
        let masked_prose = mask_bare_urls(&masked_structural);

        // 3. `Heading` scope (both ATX and Setext headings, skipping blockquotes).
        if !info.in_blockquote
            && let Some((h_start, h_end)) = info.heading_span
            && h_start < h_end
            && h_end <= masked_prose.len()
        {
            let heading_slice = &masked_prose[h_start..h_end];
            let heading_col_offset = masked_prose[..h_start].chars().count();
            let heading_ctx = SegmentCtx {
                scope: RuleScope::Heading,
                line_no,
                col_offset: heading_col_offset,
                raw_line: line,
                is_paragraph_start: true,
                is_paragraph_end: true,
            };
            rules::check_declarative_rules(heading_slice, &heading_ctx, plan, &mut line_candidates);
        }

        // 4. `Prose` scope: runs on emitted non-blockquote content lines (skips code blocks,
        // blockquotes, link reference definitions, thematic breaks, and table delimiter rows).
        if info.has_prose && !info.in_blockquote {
            let prose_ctx = SegmentCtx {
                scope: RuleScope::Prose,
                line_no,
                col_offset: 0,
                raw_line: line,
                is_paragraph_start: info.is_paragraph_start || is_heading,
                is_paragraph_end: info.is_paragraph_end || is_heading,
            };
            rules::check_zh_slash(&masked_prose, &prose_ctx, plan, &mut line_candidates);
            rules::check_declarative_rules(&masked_prose, &prose_ctx, plan, &mut line_candidates);
        }

        emit_filtered(
            line_candidates,
            &overrides.ignored_rules,
            &line_directive_ids,
            &mut tracker,
            &mut diagnostics,
        );

        // 5. `list-semicolons`: aggregates Chinese semicolons per CommonMark `Tag::Item`.
        if plan.list_semicolons.is_enabled()
            && !info.in_blockquote
            && let Some(item_id) = info.list_item_id
        {
            let (count, first_col) = count_chinese_semicolons(&masked_prose);
            let entry = list_items
                .entry(item_id)
                .or_insert_with(|| PendingListItem {
                    start_line: line_no,
                    first_semi_line: None,
                    first_semi_col: None,
                    semicolon_count: 0,
                    raw_snippet: line.trim().chars().take(60).collect(),
                    raw_line: line.to_string(),
                    active_ids: Vec::new(),
                });
            entry.semicolon_count += count;
            if entry.first_semi_col.is_none()
                && let Some(col) = first_col
            {
                entry.first_semi_line = Some(line_no);
                entry.first_semi_col = Some(col);
            }
            for id in line_directive_ids {
                if !entry.active_ids.contains(&id) {
                    entry.active_ids.push(id);
                }
            }
        }
    }

    let had_list_items = !list_items.is_empty();
    for item in list_items.into_values() {
        item.flush(
            plan,
            &overrides.ignored_rules,
            &mut tracker,
            &mut diagnostics,
        );
    }
    if had_list_items {
        diagnostics.sort_by_key(|d| (d.line, d.col));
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

#[derive(Default)]
struct WalkState {
    in_code_block: usize,
    in_blockquote: usize,
    in_heading: usize,
    in_paragraph: usize,
    in_table: usize,
    in_html_block: usize,
    next_item_id: usize,
    item_stack: Vec<ItemFrame>,
    link_stack: Vec<LinkFrame>,
}

impl WalkState {
    fn flush_tight_item(&mut self, lines: &mut [LineInfo]) {
        if let Some(item) = self.item_stack.last_mut() {
            item.flush_tight_paragraph(lines);
        }
    }

    fn advance_link_label(&mut self, end: usize) {
        if let Some(top) = self.link_stack.last_mut() {
            top.label_end = top.label_end.max(end);
        }
    }

    fn record_inline_content(
        &mut self,
        index: &LineIndex<'_>,
        lines: &mut [LineInfo],
        range: &Range<usize>,
    ) {
        if self.in_blockquote > 0 {
            return;
        }
        let Some((first, last)) = index.line_span(range) else {
            return;
        };
        for (offset, info) in lines[first..=last].iter_mut().enumerate() {
            let line_idx = first + offset;
            let Some((s, e)) = index.clamp_to_line(line_idx, range) else {
                continue;
            };
            info.has_prose = true;

            if self.in_heading > 0 {
                info.heading_span = match info.heading_span {
                    Some((prev_s, prev_e)) => Some((prev_s.min(s), prev_e.max(e))),
                    None => Some((s, e)),
                };
            } else if self.in_table == 0
                && let Some(item) = self.item_stack.last_mut()
            {
                info.list_item_id = Some(item.id);
                if self.in_paragraph == 0 {
                    if item.tight_first.is_none() {
                        item.tight_first = Some(line_idx);
                    }
                    item.tight_last = Some(line_idx);
                }
            }
        }
    }
}

fn collect_markdown_structure(body: &str, index: &LineIndex<'_>) -> Vec<LineInfo> {
    let mut lines: Vec<LineInfo> = (0..index.len()).map(|_| LineInfo::default()).collect();

    // Handle YAML (`---`) and TOML (`+++`) frontmatter strictly at byte offset 0.
    // We intentionally do NOT enable pulldown-cmark's `ENABLE_YAML_STYLE_METADATA_BLOCKS`
    // because it follows Pandoc mid-document metadata syntax and would swallow prose sitting
    // between two `---` thematic breaks in the middle of a document.
    let fm_end = frontmatter_end_byte(body);
    if fm_end > 0
        && let Some((first, last)) = index.line_span(&(0..fm_end))
    {
        for info in &mut lines[first..=last] {
            info.skip_all = true;
        }
    }

    let options = Options::ENABLE_TABLES
        | Options::ENABLE_FOOTNOTES
        | Options::ENABLE_STRIKETHROUGH
        | Options::ENABLE_TASKLISTS
        | Options::ENABLE_GFM;

    let mut st = WalkState::default();

    for (event, rel_range) in Parser::new_ext(&body[fm_end..], options).into_offset_iter() {
        let range = (rel_range.start + fm_end)..(rel_range.end + fm_end);

        match event {
            Event::Start(tag) => match tag {
                Tag::CodeBlock(_) => {
                    st.flush_tight_item(&mut lines);
                    st.in_code_block += 1;
                    if let Some((first, last)) = index.line_span(&range) {
                        for info in &mut lines[first..=last] {
                            info.skip_all = true;
                        }
                    }
                }
                Tag::BlockQuote(_) => {
                    st.flush_tight_item(&mut lines);
                    st.in_blockquote += 1;
                    if let Some((first, last)) = index.line_span(&range) {
                        for info in &mut lines[first..=last] {
                            info.in_blockquote = true;
                        }
                    }
                }
                Tag::HtmlBlock => {
                    st.flush_tight_item(&mut lines);
                    st.in_html_block += 1;
                    if st.in_code_block == 0 {
                        record_html_comments(body, &range, index, &mut lines);
                    }
                }
                Tag::Heading { .. } => {
                    st.flush_tight_item(&mut lines);
                    st.in_heading += 1;
                }
                Tag::Paragraph => {
                    st.in_paragraph += 1;
                    if st.in_code_block == 0
                        && st.in_blockquote == 0
                        && let Some((first, last)) = index.line_span(&range)
                    {
                        lines[first].is_paragraph_start = true;
                        lines[last].is_paragraph_end = true;
                    }
                }
                Tag::Table(_) => {
                    st.flush_tight_item(&mut lines);
                    st.in_table += 1;
                }
                Tag::List(_) => st.flush_tight_item(&mut lines),
                Tag::Item if st.in_blockquote == 0 => {
                    let id = st.next_item_id;
                    st.next_item_id += 1;
                    st.item_stack.push(ItemFrame {
                        id,
                        tight_first: None,
                        tight_last: None,
                    });
                }
                Tag::Link { link_type, .. } | Tag::Image { link_type, .. }
                    if st.in_code_block == 0 =>
                {
                    if matches!(link_type, LinkType::Autolink | LinkType::Email) {
                        add_prose_mask(index, &mut lines, &range);
                    } else {
                        st.link_stack.push(LinkFrame {
                            label_end: range.start,
                            range,
                            link_type,
                        });
                    }
                }
                _ => {}
            },
            Event::End(tag_end) => match tag_end {
                TagEnd::CodeBlock => st.in_code_block = st.in_code_block.saturating_sub(1),
                TagEnd::BlockQuote(_) => st.in_blockquote = st.in_blockquote.saturating_sub(1),
                TagEnd::HtmlBlock => st.in_html_block = st.in_html_block.saturating_sub(1),
                TagEnd::Heading(_) => st.in_heading = st.in_heading.saturating_sub(1),
                TagEnd::Paragraph => st.in_paragraph = st.in_paragraph.saturating_sub(1),
                TagEnd::Table => st.in_table = st.in_table.saturating_sub(1),
                TagEnd::Item if st.in_blockquote == 0 => {
                    if let Some(mut item) = st.item_stack.pop() {
                        item.flush_tight_paragraph(&mut lines);
                    }
                }
                TagEnd::Link | TagEnd::Image if st.in_code_block == 0 => {
                    if let Some(frame) = st.link_stack.pop() {
                        mask_link_target(body, &frame, index, &mut lines);
                        st.advance_link_label(frame.range.end);
                    }
                }
                TagEnd::Emphasis | TagEnd::Strong | TagEnd::Strikethrough => {
                    st.advance_link_label(range.end);
                }
                _ => {}
            },
            Event::Code(_) if st.in_code_block == 0 => {
                st.advance_link_label(range.end);
                add_prose_mask(index, &mut lines, &range);
                st.record_inline_content(index, &mut lines, &range);
                if st.in_blockquote == 0 {
                    record_inline_code_inner(body, &range, index, &mut lines);
                }
            }
            Event::Text(_) | Event::FootnoteReference(_) | Event::TaskListMarker(_)
                if st.in_code_block == 0 && st.in_html_block == 0 =>
            {
                st.advance_link_label(range.end);
                st.record_inline_content(index, &mut lines, &range);
            }
            Event::InlineHtml(_) if st.in_code_block == 0 && st.in_html_block == 0 => {
                st.advance_link_label(range.end);
                if body[range.clone()].starts_with("<!--") {
                    record_html_comments(body, &range, index, &mut lines);
                } else {
                    add_prose_mask(index, &mut lines, &range);
                }
            }
            Event::Html(_) if st.in_code_block == 0 && st.in_html_block == 0 => {
                // `HtmlBlock` already scanned its full byte span at `Event::Start(Tag::HtmlBlock)`.
                record_html_comments(body, &range, index, &mut lines);
            }
            Event::SoftBreak | Event::HardBreak => st.advance_link_label(range.end),
            Event::Rule => st.flush_tight_item(&mut lines),
            _ => {}
        }
    }

    for mut item in st.item_stack {
        item.flush_tight_paragraph(&mut lines);
    }

    lines
}

fn record_inline_code_inner(
    body: &str,
    range: &Range<usize>,
    index: &LineIndex<'_>,
    lines: &mut [LineInfo],
) {
    let raw = &body[range.clone()];
    let ticks = raw.bytes().take_while(|&b| b == b'`').count();
    if ticks == 0 || range.len() <= ticks * 2 {
        return;
    }
    let inner = (range.start + ticks)..(range.end - ticks);
    let Some((first, last)) = index.line_span(&inner) else {
        return;
    };
    for (offset, info) in lines[first..=last].iter_mut().enumerate() {
        if let Some(local) = index.clamp_to_line(first + offset, &inner) {
            info.inline_codes.push(local);
        }
    }
}

fn mask_link_target(body: &str, frame: &LinkFrame, index: &LineIndex<'_>, lines: &mut [LineInfo]) {
    let (open_delim, close_byte) = match frame.link_type {
        LinkType::Inline => ("](", b')'),
        LinkType::Reference | LinkType::ReferenceUnknown => ("][", b']'),
        _ => return,
    };
    let tail_start = frame.label_end.clamp(frame.range.start, frame.range.end);
    if let Some(rel) = body[tail_start..frame.range.end].find(open_delim) {
        let start = tail_start + rel + open_delim.len();
        let mut end = frame.range.end;
        if end > start && body.as_bytes()[end - 1] == close_byte {
            end -= 1;
        }
        if start < end {
            add_prose_mask(index, lines, &(start..end));
        }
    }
}

fn add_prose_mask(index: &LineIndex<'_>, lines: &mut [LineInfo], range: &Range<usize>) {
    let Some((first, last)) = index.line_span(range) else {
        return;
    };
    for (offset, info) in lines[first..=last].iter_mut().enumerate() {
        if let Some(local) = index.clamp_to_line(first + offset, range) {
            info.prose_masks.push(local);
        }
    }
}

fn add_comment_mask(index: &LineIndex<'_>, lines: &mut [LineInfo], range: &Range<usize>) {
    let Some((first, last)) = index.line_span(range) else {
        return;
    };
    for (offset, info) in lines[first..=last].iter_mut().enumerate() {
        if let Some(local) = index.clamp_to_line(first + offset, range) {
            info.comment_masks.push(local);
        }
    }
}

fn record_html_comments(
    body: &str,
    range: &Range<usize>,
    index: &LineIndex<'_>,
    lines: &mut [LineInfo],
) {
    let slice = &body[range.clone()];
    let bytes = slice.as_bytes();
    let mut pos = 0;

    while pos < bytes.len() {
        let Some(rel_open) = find_bytes(&bytes[pos..], b"<!--") else {
            break;
        };
        let open = pos + rel_open;
        let inner_start = open + 4;
        let (inner_end, close_end) = match find_bytes(&bytes[inner_start..], b"-->") {
            Some(rel_close) => (inner_start + rel_close, inner_start + rel_close + 3),
            None => (bytes.len(), bytes.len()),
        };

        let abs_start = range.start + open;
        let abs_end = range.start + close_end;
        add_comment_mask(index, lines, &(abs_start..abs_end));

        let origin_line_idx = index.line_of_byte(abs_start);
        let end_line_idx = index.line_of_byte(abs_end.saturating_sub(1));
        let col = index.col_1based(origin_line_idx, abs_start);
        let inner = &slice[inner_start..inner_end];

        if let Some(directive) = parse_directive_comment(inner, origin_line_idx + 1, col) {
            let attach_idx = match directive {
                Directive::Disable {
                    kind: DisableKind::NextLine,
                    ..
                } => end_line_idx,
                _ => origin_line_idx,
            };
            lines[attach_idx].directives.push(directive);
        }

        pos = close_end;
    }
}

/// Returns the byte offset immediately after leading YAML (`---`) or TOML (`+++`) frontmatter,
/// or `0` if the document does not start with a closed frontmatter block.
fn frontmatter_end_byte(body: &str) -> usize {
    let bytes = body.as_bytes();
    let Some(first_nl) = bytes.iter().position(|&b| b == b'\n') else {
        return 0;
    };
    let first_line = body[..first_nl]
        .strip_suffix('\r')
        .unwrap_or(&body[..first_nl]);
    let delimiter = if first_line.starts_with("---") && first_line[3..].trim().is_empty() {
        "---"
    } else if first_line.starts_with("+++") && first_line[3..].trim().is_empty() {
        "+++"
    } else {
        return 0;
    };

    let mut pos = first_nl + 1;
    while pos < bytes.len() {
        let nl = bytes[pos..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(bytes.len(), |rel| pos + rel);
        let line = body[pos..nl].strip_suffix('\r').unwrap_or(&body[pos..nl]);
        let next_pos = if nl < bytes.len() {
            nl + 1
        } else {
            bytes.len()
        };
        if line.trim() == delimiter || (delimiter == "---" && line.trim() == "...") {
            return next_pos;
        }
        pos = next_pos;
    }
    0
}

fn emit_filtered(
    candidates: Vec<Diagnostic>,
    config_ignored: &DisableFilter,
    active_ids: &[usize],
    tracker: &mut SuppressionTracker,
    out: &mut Vec<Diagnostic>,
) {
    for diag in candidates {
        if !tracker.is_suppressed(&diag.rule, config_ignored, active_ids) {
            out.push(diag);
        }
    }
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

#[derive(Clone, Copy)]
enum DisableKind {
    File,
    Line,
    NextLine,
    Block,
}

enum Directive {
    Disable {
        kind: DisableKind,
        line_no: usize,
        col: usize,
        filter: DisableFilter,
        reason: Option<String>,
    },
    EnableBlock,
}

fn parse_directive_comment(inner: &str, line_no: usize, col: usize) -> Option<Directive> {
    let trimmed = inner.trim();
    if trimmed == "sloplint-enable" {
        return Some(Directive::EnableBlock);
    }
    const PREFIXES: &[(&str, DisableKind)] = &[
        ("sloplint-disable-file", DisableKind::File),
        ("sloplint-disable-next-line", DisableKind::NextLine),
        ("sloplint-disable-line", DisableKind::Line),
        ("sloplint-disable", DisableKind::Block),
    ];
    for &(prefix, kind) in PREFIXES {
        if let Some(rest) = trimmed.strip_prefix(prefix)
            && (rest.is_empty() || rest.starts_with(|c: char| c.is_whitespace() || c == ':'))
        {
            let (filter, reason) = split_rules_and_reason(rest);
            return Some(Directive::Disable {
                kind,
                line_no,
                col,
                filter,
                reason,
            });
        }
    }
    None
}

fn split_rules_and_reason(rest: &str) -> (DisableFilter, Option<String>) {
    let (rules_part, reason_part) = match rest.split_once(':') {
        Some((lhs, rhs)) => {
            let clean_reason = rhs.trim();
            (
                lhs.trim(),
                (!clean_reason.is_empty()).then(|| clean_reason.to_string()),
            )
        }
        None => (rest.trim(), None),
    };
    (DisableFilter::parse_rule_list(rules_part), reason_part)
}

/// Masks bare URLs (`https://...`, `http://...`, `file://...`) with equal-char-count `0x1F`
/// sentinels (CommonMark does not autolink bare URLs).
fn mask_bare_urls(line: &str) -> Cow<'_, str> {
    if !line.contains("://") {
        return Cow::Borrowed(line);
    }
    let mut ranges = Vec::new();
    collect_bare_url_ranges(line, &mut ranges);
    mask_ranges(line, &ranges)
}

/// Masks Markdown link targets `](...)` and bare URLs on single-line source comments while
/// preserving exact Unicode scalar column positions via `Cow`.
pub(super) fn mask_urls_and_link_targets(line: &str) -> Cow<'_, str> {
    if !line.contains("](") && !line.contains("://") {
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

    collect_bare_url_ranges(line, &mut ranges);
    mask_ranges(line, &ranges)
}

fn collect_bare_url_ranges(line: &str, ranges: &mut Vec<(usize, usize)>) {
    let bytes = line.as_bytes();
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
}

/// Masks inline code spans `` `...` `` with equal-char-count `0x1F` sentinels.
/// Shared by source-comment scanning and `chat-artifacts` URL filtering.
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

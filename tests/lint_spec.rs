use sloplint::{
    CommentStyle, DeclarativeMatcher, DeclarativeRule, Diagnostic, FileKind, LintOptions,
    MatchPosition, RULE_SUPPRESSION_REASON, RULE_UNUSED_SUPPRESSION, RuleScope, Severity,
    SuppressionPolicy, WordEntry, cluster_rule_hits, lint_text, lint_text_report, parse_rules_file,
    preview_impact, test_declarative_rule,
};

fn sample_rules() -> Vec<DeclarativeRule> {
    vec![
        DeclarativeRule {
            id: "zh-jargon".to_string(),
            severity: Severity::Error,
            scopes: vec![RuleScope::Prose, RuleScope::Comment],
            position: MatchPosition::Any,
            matcher: DeclarativeMatcher::Words {
                entries: vec![
                    WordEntry::new("最便宜层", Some("开销最小的层级")),
                    WordEntry::new("护栏", Some("静态检查或校验脚本")),
                    WordEntry::new("落点", Some("位置或归属位置")),
                    WordEntry::new("收口", Some("统一管理或归入")),
                    WordEntry::new("浮卡", Some("悬浮卡片")),
                ],
                case_sensitive: true,
            },
            allow_phrases: vec!["悬浮卡片".to_string(), "验收口径".to_string()],
            unless: Vec::new(),
            message: Some("避免使用「{match}」".to_string()),
            hint: None,
            agent_hint: None,
            bad: Vec::new(),
            ok: Vec::new(),
        },
        DeclarativeRule {
            id: "retired-ident".to_string(),
            severity: Severity::Error,
            scopes: vec![RuleScope::Prose, RuleScope::InlineCode, RuleScope::Comment],
            position: MatchPosition::Any,
            matcher: DeclarativeMatcher::Words {
                entries: vec![WordEntry::new("originalMarkdown", None::<&str>)],
                case_sensitive: true,
            },
            allow_phrases: Vec::new(),
            unless: Vec::new(),
            message: Some("避免使用旧名称 `{match}`".to_string()),
            hint: None,
            agent_hint: None,
            bad: Vec::new(),
            ok: Vec::new(),
        },
    ]
}

fn opts_with_sample_rules() -> LintOptions {
    LintOptions {
        custom_rules: sample_rules(),
        ..Default::default()
    }
}

#[test]
fn zh_slash_flags_chinese_and_mixed_slashes_while_sparing_code_urls_paths_and_blockquotes() {
    let md = "\
# 示例

- 这里有构建/浏览器隔离和隐含约束 / 不变量。
- 混合斜杠：Markdown/MDX/旁注、后端/Node.js 与 标准 API / 标识符。
- 允许的 ASCII 组合：PNG/JPEG、400/500、HTTP/HTTPS、2026/12/30。
- 行内代码豁免：`构建/浏览器`、`just verify --dry-run` / `just verify`、非 `.md`/`.mdx` 文件。
- 目录与路由斜杠豁免：检查 src/ 目录分层、访问 /posts 路由。
- 链接与路径豁免：[文档](docs/中文/指南.md)、https://example.com/中文/路径、docs/中文.md、docs/中文/指南.md。

> 引用块里的构建/浏览器和护栏默认跳过。

```md
代码块里的构建/浏览器和落点不检查。
```
";

    let diags = lint_text(md, FileKind::Markdown, &opts_with_sample_rules());
    let slash_diags: Vec<_> = diags.iter().filter(|d| d.rule == "zh-slash").collect();
    assert_eq!(
        slash_diags.len(),
        5,
        "unexpected slash diags: {slash_diags:#?}"
    );
    assert_eq!(slash_diags[0].line, 3);
    assert_eq!(slash_diags[1].line, 3);
    assert_eq!(slash_diags[2].line, 4);
    assert_eq!(slash_diags[3].line, 4);
    assert_eq!(slash_diags[4].line, 4);
    assert!(slash_diags.iter().any(|d| d.snippet.contains("Node.js")));
    // Blockquote line 10 must be skipped for prose rules.
    assert!(
        diags.iter().all(|d| d.line != 10),
        "blockquote leaked: {diags:#?}"
    );
}

#[test]
fn chat_artifacts_and_elision_comments_catch_bilingual_residue_with_zero_emoji_false_positives() {
    let md = "\
Certainly, here is your updated README.
Check https://example.com/docs?utm_source=chatgpt.com for details.
Hidden\u{200B}space and narrow\u{202F}space.
Emoji ZWJ family \u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467} is fine.
好的，以下是完整方案：
Docs mentioning `utm_source=chatgpt.com` in backticks are fine.
Links like [doc](https://example.com/?utm_source=chatgpt.com) are caught.
";
    let diags = lint_text(md, FileKind::Markdown, &LintOptions::default());
    let artifact_lines: Vec<usize> = diags
        .iter()
        .filter(|d| d.rule == "chat-artifacts")
        .map(|d| d.line)
        .collect();
    assert_eq!(
        artifact_lines,
        vec![1, 2, 3, 5, 7],
        "unexpected: {diags:#?}"
    );

    let code = "\
fn process() {
    // ... rest of the code unchanged
    // Handle retry backoff according to RFC 9110
    // 其余代码省略
    // ... unchanged
}
";
    let code_diags = lint_text(
        code,
        FileKind::Comments(CommentStyle::Rust),
        &LintOptions::default(),
    );
    let elision_lines: Vec<usize> = code_diags
        .iter()
        .filter(|d| d.rule == "elision-comments")
        .map(|d| d.line)
        .collect();
    assert_eq!(elision_lines, vec![2, 4, 5], "unexpected: {code_diags:#?}");
}

#[test]
fn declarative_rules_support_english_comments_case_insensitivity_positions_sequences_and_unless() {
    let rules_toml = r###"
[[rule]]
id = "en-ai-vocab"
severity = "warn"
scope = ["prose", "comment"]
case-sensitive = false
words = ["delve", "leverage"]
allow-phrases = ["financial leverage"]
message = "Avoid `{match}`"
bad = ["Delve into details.", "We leverage this."]
ok = ["Financial leverage ratio is 2x.", "The lever works."]

[[rule]]
id = "zh-summary-opener"
severity = "warn"
scope = ["prose"]
at = "paragraph-start"
words = ["综上所述", "总而言之"]
message = "段首避免套话「{match}」"
bad = ["综上所述，方案成立。"]
ok = ["文章讨论了「综上所述」这个词。"]

[[rule]]
id = "zh-antithesis"
severity = "warn"
scope = ["prose"]
sequence = ["不是", "而是"]
max-gap = 20
stop-at = "sentence"
message = "谨慎使用对立句式：{match}"
bad = ["这不是工具的问题，而是习惯的问题。"]
ok = ["这不是默认行为。另一个模块而是旧实现。"]

[[rule]]
id = "en-contrast"
severity = "warn"
scope = ["prose"]
case-sensitive = false
sequence = ["not just", "but"]
max-gap = 35
stop-at = "sentence"
message = "Avoid contrast template: {match}"
bad = ["It is not just faster, but also safer."]
ok = ["It is not just faster. Another part but wait."]

[[rule]]
id = "comment-hack"
severity = "warn"
scope = ["comment"]
case-sensitive = false
words = ["quick hack"]
unless = ["#", "https://"]
message = "Untracked hack comment"
bad = ["// quick hack to unblock build"]
ok = ["// quick hack tracked in #123"]

[[rule]]
id = "heading-filler"
severity = "warn"
scope = ["heading"]
words = ["Key Takeaways"]
message = "Avoid stock heading"
bad = ["## Key Takeaways"]
ok = ["Key Takeaways in body prose is ignored by heading-only rule."]
"###;

    let rules = parse_rules_file(rules_toml).expect("valid rules file");
    for rule in &rules {
        let failures = test_declarative_rule(rule);
        assert!(
            failures.is_empty(),
            "rule {} failed examples: {failures:#?}",
            rule.id
        );
    }

    let opts = LintOptions {
        custom_rules: rules,
        ..Default::default()
    };

    // 1. Pure English comments MUST be scanned (not skipped due to missing Han chars).
    let ts_src = "\
// Delve into the cache implementation
// quick hack for now
// quick hack tracked in #42
const x = 1;
";
    let ts_diags = lint_text(ts_src, FileKind::Comments(CommentStyle::Slash), &opts);
    let ts_hits: Vec<(usize, &str)> = ts_diags.iter().map(|d| (d.line, d.rule.as_str())).collect();
    assert_eq!(
        ts_hits,
        vec![(1, "en-ai-vocab"), (2, "comment-hack")],
        "unexpected ts diags: {ts_diags:#?}"
    );

    // 2. Scope isolation: `prose` skips inline code, `heading` only fires on headings,
    // `paragraph-start` skips continuation lines.
    let md = "\
## Key Takeaways

第一行正常开头，
综上所述继续同一段不触发段首规则。

综上所述，新段落开头触发。

Avoid `delve` in inline code, but Delve in prose and not just fast, but reliable.
";
    let md_diags = lint_text(md, FileKind::Markdown, &opts);
    let md_hits: Vec<(usize, &str)> = md_diags.iter().map(|d| (d.line, d.rule.as_str())).collect();
    assert_eq!(
        md_hits,
        vec![
            (1, "heading-filler"),
            (6, "zh-summary-opener"),
            (8, "en-ai-vocab"),
            (8, "en-contrast"),
        ],
        "unexpected md diags: {md_diags:#?}"
    );
}

#[test]
fn inline_code_scope_catches_retired_identifiers_while_prose_scope_skips_them() {
    let md = "正文里有 `护栏` 和 `originalMarkdown`，以及 myoriginalMarkdownVar。\n";
    let diags = lint_text(md, FileKind::Markdown, &opts_with_sample_rules());
    assert_eq!(diags.len(), 1, "unexpected diags: {diags:#?}");
    assert_eq!(diags[0].rule, "retired-ident");
    assert_eq!(diags[0].snippet, "originalMarkdown");
}

#[test]
fn suppression_audit_checks_missing_reasons_unused_directives_and_records_matches() {
    let md = "\
- 合法豁免：构建/浏览器 <!-- sloplint-disable-line zh-slash: 固定写法 -->
- 缺少理由：构建/浏览器 <!-- sloplint-disable-line zh-slash -->
- 无用豁免：干净行 <!-- sloplint-disable-line zh-slash: 历史遗留 -->
";
    let report = lint_text_report(md, FileKind::Markdown, &LintOptions::default());
    let hits: Vec<(usize, &str, Severity)> = report
        .diagnostics
        .iter()
        .map(|d| (d.line, d.rule.as_str(), d.severity))
        .collect();
    assert_eq!(
        hits,
        vec![
            (2, RULE_SUPPRESSION_REASON, Severity::Error),
            (3, RULE_UNUSED_SUPPRESSION, Severity::Warn),
        ],
        "unexpected audit diags: {:#?}",
        report.diagnostics
    );
    assert_eq!(report.suppressions.len(), 3);
    assert_eq!(report.suppressions[0].matched_count, 1);
    assert_eq!(report.suppressions[0].reason.as_deref(), Some("固定写法"));
    assert_eq!(report.suppressions[2].matched_count, 0);

    // Turning off `require_reason` and `unused` silences both audit rules cleanly.
    let relaxed = LintOptions {
        suppressions: SuppressionPolicy {
            require_reason: false,
            unused: Severity::Off,
            hotspot_threshold: 0,
        },
        ..Default::default()
    };
    assert!(lint_text(md, FileKind::Markdown, &relaxed).is_empty());
}

#[test]
fn comment_inline_ignore_reason_and_backtick_docs_are_handled_cleanly() {
    let src = "\
// 说明中文 sloplint-ignore[forbid-cjk-comments]: keep `I/O` 业务中文说明
// Docs mentioning `sloplint-ignore[zh-slash]: reason` in backticks must not trigger unused-suppression
// English comment
";
    let opts = LintOptions {
        forbid_cjk_comments: Severity::Error,
        ..Default::default()
    };
    let report = lint_text_report(src, FileKind::Comments(CommentStyle::Slash), &opts);
    assert!(
        report.diagnostics.is_empty(),
        "unexpected diags: {:#?}",
        report.diagnostics
    );
    assert_eq!(report.suppressions.len(), 1);
    assert_eq!(
        report.suppressions[0].reason.as_deref(),
        Some("keep `I/O` 业务中文说明")
    );
}

#[test]
fn list_semicolons_counts_prose_and_wrapped_continuations_without_sentinel_leak() {
    let md = "\
- 允许两个分号：第一；第二；第三。
- 行内代码分号不算：`a；b；c；d`；正常一；正常二。
- 含代码超限：`中文` 一；二；三；四。
- 软折行续行累计：第一；第二；
  第三；第四。
  - 子条目独立重新计数：甲；乙。

普通段落即使有四个分号也不会触发：一；二；三；四；五。
";

    let diags = lint_text(md, FileKind::Markdown, &LintOptions::default());
    assert_eq!(diags.len(), 2, "unexpected diags: {diags:#?}");
    assert_eq!(diags[0].rule, "list-semicolons");
    assert_eq!(diags[0].line, 3);
    assert!(!diags[0].snippet.contains('\u{001F}'));
    assert_eq!(diags[1].line, 4);
}

#[test]
fn rust_js_go_css_hash_and_astro_comment_scanners_preserve_dialect_fidelity() {
    let rust_src = r##"
fn demo<'a>(s: &'a str) -> char {
    let raw = r#"// 原始字符串里的护栏与构建/浏览器"#;
    let quote = '\'';
    /* 外层 /* 内层 */ 嵌套块注释里的落点 */
    /// 文档注释里的构建/浏览器
    let _ = (s, raw);
    quote
}
"##;
    let rust_lines: Vec<usize> = lint_text(
        rust_src,
        FileKind::Comments(CommentStyle::Rust),
        &opts_with_sample_rules(),
    )
    .iter()
    .map(|d| d.line)
    .collect();
    assert_eq!(rust_lines, vec![5, 6]);

    let ts_src = "\
const r1 = /`/;
const r2 = /\\/\\*/;
// 正则之后的真实注释：护栏
";
    let ts_diags = lint_text(
        ts_src,
        FileKind::Comments(CommentStyle::Slash),
        &opts_with_sample_rules(),
    );
    assert_eq!(ts_diags.len(), 1);
    assert_eq!(ts_diags[0].line, 3);

    let astro = "\
---
// 前置脚本里的落点
---
<SCRIPT data-expr=\"a > b\">// 单行脚本里的构建/浏览器</SCRIPT>
<style>/* 样式注释：护栏 */</style>
";
    let astro_lines: Vec<usize> = lint_text(
        astro,
        FileKind::Comments(CommentStyle::Astro),
        &opts_with_sample_rules(),
    )
    .iter()
    .map(|d| d.line)
    .collect();
    assert_eq!(astro_lines, vec![2, 4, 5]);

    // Go raw backtick strings must not be treated as comments; real `//` and `/* */` are scanned.
    let go_src = "\
package main
const s = `// 字符串里的构建/浏览器
/* 跨行原始字符串里的护栏 */`
// 真实 Go 注释：落点
";
    let go_lines: Vec<usize> = lint_text(
        go_src,
        FileKind::Comments(CommentStyle::Go),
        &opts_with_sample_rules(),
    )
    .iter()
    .map(|d| d.line)
    .collect();
    assert_eq!(go_lines, vec![4]);

    // CSS has only `/* */` comments; `//` inside url() is not a comment.
    let css_src = "\
.bg { background: url(https://example.com/构建/浏览器); }
/* CSS 块注释里的落点 */
";
    let css_lines: Vec<usize> = lint_text(
        css_src,
        FileKind::Comments(CommentStyle::Css),
        &opts_with_sample_rules(),
    )
    .iter()
    .map(|d| d.line)
    .collect();
    assert_eq!(css_lines, vec![2]);

    // Hash-comment languages (Python/YAML/Shell) ignore `#` inside strings and triple-quoted blocks.
    let py_src = "\
s = '# 字符串里的护栏'
doc = \"\"\"
# 三引号里的构建/浏览器
\"\"\"
# 真实注释里的落点
";
    let py_lines: Vec<usize> = lint_text(
        py_src,
        FileKind::Comments(CommentStyle::Hash),
        &opts_with_sample_rules(),
    )
    .iter()
    .map(|d| d.line)
    .collect();
    assert_eq!(py_lines, vec![5]);
}

#[test]
fn suppression_blocks_file_directives_and_comment_file_next_line_scopes_work() {
    // Markdown `disable` / `enable` block toggles and retroactive `disable-file`.
    let md = "\
第一行构建/浏览器。
<!-- sloplint-disable zh-slash: 区块豁免 -->
区块内构建/浏览器应跳过。
<!-- sloplint-enable -->
恢复后构建/浏览器应命中。
";
    let md_report = lint_text_report(md, FileKind::Markdown, &LintOptions::default());
    let md_lines: Vec<(usize, &str)> = md_report
        .diagnostics
        .iter()
        .map(|d| (d.line, d.rule.as_str()))
        .collect();
    assert_eq!(
        md_lines,
        vec![(1, "zh-slash"), (5, "zh-slash")],
        "unexpected block toggle diags: {:#?}",
        md_report.diagnostics
    );

    // Late `sloplint-disable-file` suppresses earlier diagnostics in the same file.
    let late_md = "\
前文构建/浏览器。
<!-- sloplint-disable-file zh-slash: 整份旧文档豁免 -->
后文构建/浏览器。
";
    let late_report = lint_text_report(late_md, FileKind::Markdown, &LintOptions::default());
    assert!(
        late_report.diagnostics.is_empty(),
        "unexpected late disable-file diags: {:#?}",
        late_report.diagnostics
    );
    assert_eq!(late_report.suppressions.len(), 1);
    assert_eq!(late_report.suppressions[0].matched_count, 2);

    // Comment `sloplint-ignore-next-line` and `sloplint-ignore-file`.
    let code_next = "\
// sloplint-ignore-next-line[forbid-cjk-comments]: 下一行中文注释豁免
// 这一行被豁免
// 这一行仍被拦截
";
    let cjk_opts = LintOptions {
        forbid_cjk_comments: Severity::Error,
        ..Default::default()
    };
    let next_report = lint_text_report(
        code_next,
        FileKind::Comments(CommentStyle::Slash),
        &cjk_opts,
    );
    let next_lines: Vec<(usize, &str)> = next_report
        .diagnostics
        .iter()
        .map(|d| (d.line, d.rule.as_str()))
        .collect();
    assert_eq!(next_lines, vec![(3, "forbid-cjk-comments")]);

    let code_file = "\
// 第一行中文注释
// sloplint-ignore-file[forbid-cjk-comments]: 整文件中文注释豁免
// 第三行中文注释
";
    let file_report = lint_text_report(
        code_file,
        FileKind::Comments(CommentStyle::Slash),
        &cjk_opts,
    );
    assert!(
        file_report.diagnostics.is_empty(),
        "unexpected ignore-file diags: {:#?}",
        file_report.diagnostics
    );
    assert_eq!(file_report.suppressions[0].matched_count, 2);
}

#[test]
fn match_positions_and_sequence_clause_line_and_allow_phrases_work() {
    let rules_toml = r###"
[[rule]]
id = "line-opener"
severity = "warn"
scope = ["prose"]
at = "line-start"
words = ["注意"]

[[rule]]
id = "sentence-opener"
severity = "warn"
scope = ["prose"]
at = "sentence-start"
words = ["总之"]

[[rule]]
id = "para-closer"
severity = "warn"
scope = ["prose"]
at = "paragraph-end"
words = ["拭目以待"]

[[rule]]
id = "clause-seq"
severity = "warn"
scope = ["prose"]
sequence = ["不仅", "而且", "还"]
max-gap = 12
stop-at = "clause"
allow-phrases = ["不仅如此而且还行"]
"###;
    let rules = parse_rules_file(rules_toml).expect("valid rules");
    let opts = LintOptions {
        custom_rules: rules,
        ..Default::default()
    };

    let md = "\
第一行，不是行首注意。
注意这是行首。总之这是句首。中间的总之不算。
中间行的拭目以待不算段尾，
这一段结尾拭目以待。

这里不仅快而且还稳。
这里不仅快，而且还稳。
固定写法不仅如此而且还行。
";
    let diags = lint_text(md, FileKind::Markdown, &opts);
    let hits: Vec<(usize, &str)> = diags.iter().map(|d| (d.line, d.rule.as_str())).collect();
    assert_eq!(
        hits,
        vec![
            (2, "line-opener"),
            (2, "sentence-opener"),
            (4, "para-closer"),
            (6, "clause-seq"),
        ],
        "unexpected position/sequence diags: {diags:#?}"
    );
}

#[test]
fn clustering_trims_stop_words_groups_collocations_and_previews_impact() {
    let make_diag = |line_text: &str, snippet: &str| {
        let col = line_text[..line_text.find(snippet).unwrap()]
            .chars()
            .count()
            + 1;
        Diagnostic {
            rule: "zh-jargon".to_string(),
            severity: Severity::Error,
            line: 1,
            col,
            message: "avoid".to_string(),
            snippet: snippet.to_string(),
            line_text: line_text.to_string(),
        }
    };

    let d1 = make_diag("安装公路的安全护栏并验收", "护栏");
    let d2 = make_diag("检查安全护栏高度", "护栏");
    let d3 = make_diag("验收安全护栏标准", "护栏");
    let d4 = make_diag("给模型加上一道护栏", "护栏");
    let refs = vec![&d1, &d2, &d3, &d4];

    let clusters = cluster_rule_hits(&refs);
    assert_eq!(clusters[0].phrase, "安全护栏", "clusters: {clusters:#?}");
    assert_eq!(clusters[0].count, 3);

    let impact = preview_impact(&refs, "安全护栏", true);
    assert_eq!(impact.suppressed_indices, vec![0, 1, 2]);
    assert_eq!(impact.remaining_indices, vec![3]);

    // ASCII `preview_impact` must match `rules.rs` word-boundary semantics.
    let en_hit = make_diag("Financial leverage ratio is 2x", "leverage");
    let partial = preview_impact(&[&en_hit], "lever", false);
    assert!(partial.suppressed_indices.is_empty());
    let whole = preview_impact(&[&en_hit], "financial leverage", false);
    assert_eq!(whole.suppressed_indices, vec![0]);
}

#[test]
fn markdown_commonmark_edge_cases_are_parsed_accurately() {
    let heading_rule = DeclarativeRule {
        id: "heading-filler".to_string(),
        severity: Severity::Warn,
        scopes: vec![RuleScope::Heading],
        position: MatchPosition::Any,
        matcher: DeclarativeMatcher::Words {
            entries: vec![WordEntry::new("Key Takeaways", None::<&str>)],
            case_sensitive: true,
        },
        allow_phrases: Vec::new(),
        unless: Vec::new(),
        message: Some("Avoid stock heading".to_string()),
        hint: None,
        agent_hint: None,
        bad: Vec::new(),
        ok: Vec::new(),
    };
    let mut rules = sample_rules();
    rules.push(heading_rule);
    let opts = LintOptions {
        custom_rules: rules,
        ..Default::default()
    };

    let md = "\
---
title: 构建/浏览器与护栏在 YAML frontmatter 中应跳过
---

Key Takeaways
=============

> [!NOTE]
> GFM 引用块与懒惰续行：
构建/浏览器与护栏在懒惰续行中仍属引用块。

普通段落。

    缩进代码块里的构建/浏览器与护栏应跳过。

---
两个分隔线之间的构建/浏览器必须正常检查。
---

多行行内代码：`前缀
originalMarkdown 与 构建/浏览器
后缀` 不应触发 prose，但仍应触发 inline-code。

引用式链接：[文档][中文/标签] 与多行定义中的链接参数。

<!--
sloplint-disable-next-line zh-slash: 跨行注释豁免
-->
被跨行注释豁免的构建/浏览器。

文档提到 `<!-- sloplint-disable-line zh-slash: 示例 -->` 不应注册指令。

- 松散列表项第一段；第一；第二；

      列表内缩进代码块；三；四；

  松散列表项第二段；第三。

[中文/标签]:
  https://example.com/中文/路径?utm_source=chatgpt.com
";

    let report = lint_text_report(md, FileKind::Markdown, &opts);
    let hits: Vec<(usize, &str)> = report
        .diagnostics
        .iter()
        .map(|d| (d.line, d.rule.as_str()))
        .collect();

    assert_eq!(
        hits,
        vec![
            (5, "heading-filler"),
            (17, "zh-slash"),
            (21, "retired-ident"),
            (33, "list-semicolons"),
            (40, "chat-artifacts"),
        ],
        "unexpected diagnostics: {:#?}",
        report.diagnostics
    );
    assert!(report.diagnostics[1].snippet.contains("构建/浏览器"));
    assert_eq!(report.diagnostics[2].snippet, "originalMarkdown");
    assert_eq!(report.diagnostics[4].snippet, "utm_source=chatgpt.com");
    // Only the real multi-line HTML comment directive is registered (backtick example is ignored).
    assert_eq!(report.suppressions.len(), 1);
    assert_eq!(report.suppressions[0].matched_count, 1);
}

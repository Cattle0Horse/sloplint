use sloplint::{
    BannedTerm, CommentStyle, FileKind, LintOptions, RuleId, lint_text, parse_terms_dictionary,
    parse_terms_toml,
};

fn sample_terms() -> Vec<BannedTerm> {
    vec![
        BannedTerm::new("最便宜层", Some("开销最小的层级")),
        BannedTerm::new("护栏", Some("静态检查或校验脚本")),
        BannedTerm::new("落点", Some("位置或归属位置")),
        BannedTerm::new("收口", Some("统一管理或归入")),
        BannedTerm::new("棘轮", Some("增量收紧")),
        BannedTerm::new("originalMarkdown", None::<&str>),
    ]
}

fn opts_with_sample_terms() -> LintOptions {
    LintOptions {
        banned_terms_list: sample_terms(),
        ..Default::default()
    }
}

#[test]
fn zh_slash_flags_chinese_and_mixed_slashes_while_sparing_code_urls_and_ascii_pairs() {
    let md = "\
# 示例

- 这里有构建/浏览器隔离和隐含约束 / 不变量。
- 混合斜杠：Markdown/MDX/旁注、后端/Node.js 与 标准 API / 标识符。
- 允许的 ASCII 组合：PNG/JPEG、400/500、HTTP/HTTPS、2026/12/30。
- 行内代码豁免：`构建/浏览器`、`just verify --dry-run` / `just verify`、非 `.md`/`.mdx` 文件、在 `dev`/`preview` 使用。
- 目录与路由斜杠豁免：检查 src/ 目录分层、访问 /posts 路由。
- 链接与路径豁免：[文档](docs/中文/指南.md)、https://example.com/中文/路径、https://en.wikipedia.org/wiki/Rust_(语言)、docs/中文.md、docs/中文/指南.md。

```md
代码块里的构建/浏览器和落点不检查。
```
";

    let diags = lint_text(md, FileKind::Markdown, &opts_with_sample_terms());
    let slash_diags: Vec<_> = diags.iter().filter(|d| d.rule == RuleId::ZhSlash).collect();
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
}

#[test]
fn zh_slash_honors_mixed_toggle_long_allowlist_and_html_disable_directives() {
    let md = "\
- 混合：Markdown/MDX/旁注。
- 豁免词：输入参数 / 输出参数说明 保留，但同句里的 构建/浏览器 仍应拦截。
- 行内豁免：构建/浏览器 <!-- sloplint-disable-line zh-slash -->
<!-- sloplint-disable-next-line -->
- 下行豁免：构建/浏览器 与 落点
<!-- sloplint-disable -->
- 块级豁免：构建/浏览器 与 护栏
<!-- sloplint-enable -->
- 拼错规则名不能静默放行：测试/部署 <!-- sloplint-disable-line zh_slash -->
";

    let opts = LintOptions {
        zh_slash_mixed: false,
        zh_slash_allow: vec!["输入参数 / 输出参数说明".to_string()],
        banned_terms_list: sample_terms(),
        ..Default::default()
    };

    let diags = lint_text(md, FileKind::Markdown, &opts);
    assert_eq!(diags.len(), 2, "unexpected diags: {diags:#?}");
    assert_eq!(diags[0].line, 2);
    assert!(diags[0].snippet.contains("构建/浏览器"));
    assert_eq!(diags[1].line, 9);
    assert_eq!(diags[1].rule, RuleId::ZhSlash);
}

#[test]
fn markdown_inline_code_comments_columns_escaped_backticks_and_ref_defs() {
    // 1. Inline code containing `<!-- sloplint-disable -->` or `<!--` must not alter comment state.
    let md = "\
- 文档示例：`<!-- sloplint-disable -->` 和 `<!--` 都不应生效。
- 后续行依然检查：`中文` 构建/浏览器。
- 转义反引号不构成代码跨度：\\`测试/部署\\`。
[注]: HTML 注释中的 构建/浏览器 不能被当成链接引用跳过。
<!--
```md
注释里的代码围栏不能劫持状态
```
-->
- 注释关闭后继续检查：前端/后端。
";
    let diags = lint_text(md, FileKind::Markdown, &LintOptions::default());
    let lines: Vec<usize> = diags.iter().map(|d| d.line).collect();
    assert_eq!(lines, vec![2, 3, 4, 10], "unexpected diags: {diags:#?}");

    // 2. Column after CJK inline code span must stay exact 1-based Unicode scalar column.
    let line2 = "- 后续行依然检查：`中文` 构建/浏览器。";
    let expected_col = line2.chars().position(|c| c == '/').expect("slash") + 1;
    assert_eq!(
        diags[0].col, expected_col,
        "column drifted after CJK code span: {:#?}",
        diags[0]
    );
}

#[test]
fn markdown_disable_file_suppresses_entire_document_or_specific_rule() {
    let md = "\
<!-- sloplint-disable-file zh-slash -->
- 构建/浏览器 被整文件豁免，但 护栏 仍应报错。
";
    let diags = lint_text(md, FileKind::Markdown, &opts_with_sample_terms());
    assert_eq!(diags.len(), 1, "unexpected diags: {diags:#?}");
    assert_eq!(diags[0].rule, RuleId::BannedTerms);
}

#[test]
fn banned_terms_has_no_builtin_defaults_and_matches_configured_terms_with_word_boundaries() {
    let md = "\
- 在最便宜层加护栏和落点，保留 `originalMarkdown` 与 myoriginalMarkdownVar。
";

    // Default options ship with zero built-in banned terms.
    let default_diags = lint_text(md, FileKind::Markdown, &LintOptions::default());
    assert!(
        default_diags.is_empty(),
        "default options must not ban any terms implicitly: {default_diags:#?}"
    );

    let diags = lint_text(md, FileKind::Markdown, &opts_with_sample_terms());
    let snippets: Vec<&str> = diags.iter().map(|d| d.snippet.as_str()).collect();
    assert_eq!(
        snippets,
        vec!["最便宜层", "护栏", "落点", "originalMarkdown"]
    );
    assert_eq!(diags[0].message, "避免使用「最便宜层」：开销最小的层级");
    assert_eq!(diags[3].message, "避免使用「originalMarkdown」");
}

#[test]
fn banned_terms_ascii_overlap_after_rejected_boundary_still_matches() {
    let opts = LintOptions {
        banned_terms_list: vec![BannedTerm::new("a a", None::<&str>)],
        ..Default::default()
    };
    let diags = lint_text("prefix xa a a suffix", FileKind::Markdown, &opts);
    assert_eq!(diags.len(), 1, "unexpected diags: {diags:#?}");
    assert_eq!(diags[0].col, 11);
}

#[test]
fn banned_terms_allow_phrases_masks_superstrings_without_merging_adjacent_phrases() {
    let opts = LintOptions {
        banned_terms_list: vec![
            BannedTerm::new("浮卡", Some("悬浮卡片")),
            BannedTerm::new("收口", Some("统一管理")),
            BannedTerm::new("落点", Some("归属位置")),
            BannedTerm::new("foo", None::<&str>),
        ],
        banned_terms_allow_phrases: vec![
            "打开悬浮卡片".to_string(),
            "悬浮卡片".to_string(),
            "悬浮卡".to_string(),
            "验收口径".to_string(),
            "段落点击".to_string(),
            "safe foo".to_string(),
        ],
        ..Default::default()
    };

    let md = "\
点击打开悬浮卡片和悬浮卡，不要叫浮卡。
核对验收口径与段落点击，不要写收口和落点。
allow safe foo but flag xsafe foo and bare foo.
";
    let diags = lint_text(md, FileKind::Markdown, &opts);
    let hits: Vec<(usize, &str)> = diags.iter().map(|d| (d.line, d.snippet.as_str())).collect();
    assert_eq!(
        hits,
        vec![
            (1, "浮卡"),
            (2, "收口"),
            (2, "落点"),
            (3, "foo"),
            (3, "foo"),
        ],
        "unexpected diags: {diags:#?}"
    );

    // Adjacent separate allow phrases must NOT coalesce to exempt a banned term spanning them.
    let adjacent_opts = LintOptions {
        banned_terms_list: vec![BannedTerm::new("浮卡", Some("悬浮卡片"))],
        banned_terms_allow_phrases: vec!["悬浮".to_string(), "卡片".to_string()],
        ..Default::default()
    };
    let adj_diags = lint_text("悬浮卡片", FileKind::Markdown, &adjacent_opts);
    assert_eq!(
        adj_diags.len(),
        1,
        "adjacent allow phrases must not merge: {adj_diags:#?}"
    );
    assert_eq!(adj_diags[0].snippet, "浮卡");
}

#[test]
fn parse_terms_dictionary_parses_allow_phrases_and_rejects_invalid_duplicates() {
    let dict = parse_terms_dictionary(
        "#:schema ../schema/terms.schema.json\n\nallow-phrases = [\n  \"悬浮卡片\",\n  \"悬浮卡片\",\n  \"验收口径\",\n]\n\n[terms]\n\"浮卡\" = \"悬浮卡片\"\n",
    )
    .expect("valid dictionary with allow-phrases");
    assert_eq!(dict.terms, vec![BannedTerm::new("浮卡", Some("悬浮卡片"))]);
    assert_eq!(dict.allow_phrases, vec!["悬浮卡片", "验收口径"]);

    let phrases_only =
        parse_terms_dictionary("allow-phrases = [\"道路护栏\"]\n").expect("allow-phrases only");
    assert!(phrases_only.terms.is_empty());
    assert_eq!(phrases_only.allow_phrases, vec!["道路护栏"]);

    assert!(parse_terms_dictionary("allow-phrases = [\"\"]\n").is_err());
    assert!(parse_terms_dictionary("allow-phrases = [\"a\"]\nallow-phrases = [\"b\"]\n").is_err());
}

#[test]
fn parse_terms_toml_parses_words_map_unicode_escapes_and_rejects_duplicates() {
    let parsed = parse_terms_toml(
        "#:schema ../schema/terms.schema.json\n\nwords = [\n  \"纯词\",\n  \"护栏\",\n]\n\n[terms]\n\"护栏\" = \"静态检查\\u3002\"\n\"旧词\" = \"\"\n",
    )
    .expect("valid terms toml");
    assert_eq!(
        parsed,
        vec![
            BannedTerm::new("纯词", None::<&str>),
            BannedTerm::new("护栏", Some("静态检查。")),
            BannedTerm::new("旧词", None::<&str>),
        ]
    );
    let words_only = parse_terms_toml("words = [\"只写词\"]\n").expect("words-only file");
    assert_eq!(words_only, vec![BannedTerm::new("只写词", None::<&str>)]);
    assert!(parse_terms_toml("[other]\n\"a\" = \"b\"\n").is_err());
    assert!(parse_terms_toml("\"a\" = \"b\"\n").is_err());
    assert!(parse_terms_toml("[terms]\n\"a\" = \"1\"\n\"a\" = \"2\"\n").is_err());
    assert!(parse_terms_toml("[terms]\n\"a\" = \"1\"\n[terms]\n\"b\" = \"2\"\n").is_err());
    assert!(parse_terms_toml("words = [\"a\"]\nwords = [\"b\"]\n").is_err());
}

#[test]
fn skips_archived_decision_yaml_and_toml_frontmatter_only_at_top_level() {
    let yaml_archived = "\
---
status: superseded
superseded_by: 0011-new.md
---

# 旧决策

使用护栏与构建/浏览器。
";
    let toml_archived = "\
+++
status = \"rejected\"
+++

使用护栏与构建/浏览器。
";
    let nested_not_archived = "\
+++
title = \"有效决策\"
[meta]
status = \"superseded\"
+++

使用护栏。
";
    let opts = opts_with_sample_terms();
    assert!(lint_text(yaml_archived, FileKind::Markdown, &opts).is_empty());
    assert!(lint_text(toml_archived, FileKind::Markdown, &opts).is_empty());
    assert_eq!(
        lint_text(nested_not_archived, FileKind::Markdown, &opts).len(),
        1
    );

    let check_archived = LintOptions {
        skip_archived_decisions: false,
        ..opts
    };
    assert!(!lint_text(yaml_archived, FileKind::Markdown, &check_archived).is_empty());
}

#[test]
fn list_semicolons_counts_prose_and_wrapped_continuations_without_control_char_leak() {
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
    assert_eq!(diags[0].rule, RuleId::ListSemicolons);
    assert_eq!(diags[0].line, 3);
    assert!(
        !diags[0].snippet.contains('\u{001F}'),
        "snippet must not leak 0x1F sentinel: {:?}",
        diags[0].snippet
    );
    assert_eq!(diags[1].line, 4);
}

#[test]
fn hash_comments_handle_unquoted_utf8_apostrophes_escapes_and_shell_hashes() {
    let src = "\
#!/usr/bin/env bash
#:schema https://example.com/构建/浏览器.json
title: 中文标题不该触发 panic # 检查构建/浏览器
note: don't swallow comment # 命中落点
doc = \"\"\"三引号里的中文不该 panic\"\"\"
py_str = 'don\\'t break # 安全' # 真实注释：护栏
toml_str = 'C:\\dir\\' # 真实注释：收口
count=$#
len=${#items[@]}
url = https://example.com/#构建/浏览器
# sloplint-ignore-next-line
# 下一行被忽略：收口与护栏
# 同行被忽略：棘轮 sloplint-ignore[banned-terms]
";

    let diags = lint_text(
        src,
        FileKind::Comments(CommentStyle::Hash),
        &opts_with_sample_terms(),
    );
    let lines: Vec<usize> = diags.iter().map(|d| d.line).collect();
    assert_eq!(lines, vec![3, 4, 6, 7], "unexpected diags: {diags:#?}");
}

#[test]
fn rust_js_go_and_css_scanners_handle_raw_strings_regexes_nested_blocks_and_urls() {
    let rust_src = r##"
fn demo<'a>(s: &'a str) -> char {
    let bytes = br#"path\"#;
    let cstr = cr#"say " // 构建/浏览器 "#;
    let raw = r#"// 原始字符串里的护栏与构建/浏览器"#;
    let quote = '\'';
    /* 外层 /* 内层 */ 嵌套块注释里的落点 */
    /// 文档注释里的构建/浏览器
    let _ = (s, bytes, cstr, raw);
    quote
}
"##;
    let rust_diags = lint_text(
        rust_src,
        FileKind::Comments(CommentStyle::Rust),
        &opts_with_sample_terms(),
    );
    let rust_lines: Vec<usize> = rust_diags.iter().map(|d| d.line).collect();
    assert_eq!(
        rust_lines,
        vec![7, 8],
        "unexpected rust diags: {rust_diags:#?}"
    );

    let ts_src = "\
const r1 = /`/;
const r2 = /\\/\\*/;
const r3 = /https?:\\/\\//;
function f() { return /foo\\/bar/gi; }
// 正则之后的真实注释：护栏
// sloplint-ignore-next-line
/* 第一个块注释构建/浏览器 */ /* 第二个块注释落点 */
";
    let ts_diags = lint_text(
        ts_src,
        FileKind::Comments(CommentStyle::Slash),
        &opts_with_sample_terms(),
    );
    assert_eq!(ts_diags.len(), 1, "unexpected ts diags: {ts_diags:#?}");
    assert_eq!(ts_diags[0].line, 5);
    assert_eq!(ts_diags[0].snippet, "护栏");

    let go_src = "\
package main
const p = `C:\\dir\\`
// Go 原始字符串之后的注释：落点
";
    let go_diags = lint_text(
        go_src,
        FileKind::Comments(CommentStyle::Go),
        &opts_with_sample_terms(),
    );
    assert_eq!(go_diags.len(), 1, "unexpected go diags: {go_diags:#?}");
    assert_eq!(go_diags[0].line, 3);

    let css_src = "\
.hero { background: url(https://example.com/中文/图.png); }
/* 样式注释里的构建/浏览器 */
";
    let css_diags = lint_text(
        css_src,
        FileKind::Comments(CommentStyle::Css),
        &opts_with_sample_terms(),
    );
    assert_eq!(css_diags.len(), 1, "unexpected css diags: {css_diags:#?}");
    assert_eq!(css_diags[0].line, 2);
}

#[test]
fn astro_comments_handle_self_closing_custom_tags_html_comments_and_inline_col() {
    let astro = "\
---
// 前置脚本里的落点
---
<!-- <script>// 注释里的构建/浏览器</script> -->
<script src=\"/app.js\" />
<script-runner>自定义标签里的 // 构建/浏览器</script-runner>
<SCRIPT data-expr=\"a > b\">// 单行脚本里的构建/浏览器</SCRIPT>
<style>
  .a { background: url(https://example.com/中文/图.png); }
  /* 样式注释：护栏 */
</style>
";
    let diags = lint_text(
        astro,
        FileKind::Comments(CommentStyle::Astro),
        &opts_with_sample_terms(),
    );
    assert_eq!(diags.len(), 3, "unexpected astro diags: {diags:#?}");
    assert_eq!(diags[0].line, 2);
    assert_eq!(diags[1].line, 7);
    let line7 = "<SCRIPT data-expr=\"a > b\">// 单行脚本里的构建/浏览器</SCRIPT>";
    let expected_col = line7.chars().position(|c| c == '构').unwrap() + 3;
    assert_eq!(diags[1].col, expected_col);
    assert_eq!(diags[2].line, 10);
}

#[test]
fn forbid_cjk_comments_supports_inline_and_file_level_ignores() {
    let src = "\
// English comment is fine
// 中文注释会被拦截
// 允许豁免 sloplint-ignore[forbid-cjk-comments]
";
    let opts = LintOptions {
        forbid_cjk_comments: true,
        ..Default::default()
    };
    let diags = lint_text(src, FileKind::Comments(CommentStyle::Slash), &opts);
    assert_eq!(diags.len(), 1, "unexpected diags: {diags:#?}");
    assert_eq!(diags[0].rule, RuleId::ForbidCjkComments);
    assert_eq!(diags[0].line, 2);

    let file_ignored = "// sloplint-ignore-file[forbid-cjk-comments]\n// 中文注释被整文件豁免\n";
    assert!(lint_text(file_ignored, FileKind::Comments(CommentStyle::Slash), &opts).is_empty());
}

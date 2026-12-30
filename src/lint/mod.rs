//! Pure in-memory lint engine, compiled term matcher, rule registry, and diagnostics model.

mod comments;
mod markdown;
mod rules;
pub(crate) mod terms;

use std::fmt;

use aho_corasick::AhoCorasick;

pub use terms::{TermsDictionary, parse_terms_dictionary, parse_terms_toml};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BannedTerm {
    pub term: String,
    pub note: Option<String>,
}

impl BannedTerm {
    pub fn new(term: impl Into<String>, note: Option<impl Into<String>>) -> Self {
        Self {
            term: term.into(),
            note: note.map(Into::into).filter(|s| !s.is_empty()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RuleId {
    ZhSlash,
    BannedTerms,
    ListSemicolons,
    ForbidCjkComments,
}

impl RuleId {
    pub const ALL_NAMES: &'static [&'static str] = &[
        "zh-slash",
        "banned-terms",
        "list-semicolons",
        "forbid-cjk-comments",
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ZhSlash => "zh-slash",
            Self::BannedTerms => "banned-terms",
            Self::ListSemicolons => "list-semicolons",
            Self::ForbidCjkComments => "forbid-cjk-comments",
        }
    }

    pub const fn false_positive_hint(self) -> &'static str {
        match self {
            Self::ZhSlash => {
                "若「zh-slash」为误报：固定写法加入 .sloplint.toml 的 zh-slash.allow，单处豁免用 <!-- sloplint-disable-line zh-slash --> 或注释 sloplint-ignore[zh-slash]"
            }
            Self::BannedTerms => {
                "若「banned-terms」为误报：合法超串加入 .sloplint.toml 的 banned-terms.allow-phrases（或对应词库 allow-phrases），停用整词加入 allow-terms，单处豁免用 <!-- sloplint-disable-line banned-terms --> 或注释 sloplint-ignore[banned-terms]"
            }
            Self::ListSemicolons => {
                "若「list-semicolons」为误报：调整 .sloplint.toml 的 list-semicolons.max，单处豁免用 <!-- sloplint-disable-line list-semicolons -->"
            }
            Self::ForbidCjkComments => {
                "若「forbid-cjk-comments」为误报：调整 .sloplint.toml 的 forbid-cjk-comments.paths 或 [per-file-ignores]，单处豁免用注释 sloplint-ignore[forbid-cjk-comments]"
            }
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "zh-slash" => Some(Self::ZhSlash),
            "banned-terms" => Some(Self::BannedTerms),
            "list-semicolons" => Some(Self::ListSemicolons),
            "forbid-cjk-comments" => Some(Self::ForbidCjkComments),
            _ => None,
        }
    }
}

impl fmt::Display for RuleId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuleInfo {
    pub id: RuleId,
    pub default_enabled: bool,
    pub summary: &'static str,
    pub example_bad: &'static str,
    pub example_good: &'static str,
    pub ignore_hint: &'static str,
    pub config_keys: &'static [&'static str],
}

const RULES_CATALOG: &[RuleInfo] = &[
    RuleInfo {
        id: RuleId::ZhSlash,
        default_enabled: true,
        summary: "禁止在中文行文与中文注释中用「/」替代顿号、「与」或「或」",
        example_bad: "构建/浏览器隔离；隐含约束 / 不变量；Markdown/MDX/旁注",
        example_good: "构建与浏览器端隔离；隐含约束或不变量；Markdown、MDX 与旁注",
        ignore_hint: "Markdown: <!-- sloplint-disable-line zh-slash --> | 注释: sloplint-ignore[zh-slash]",
        config_keys: &[
            "rules.zh-slash",
            "rules.zh-slash-mixed",
            "zh-slash.allow",
            "zh-slash.hint",
        ],
    },
    RuleInfo {
        id: RuleId::BannedTerms,
        default_enabled: true,
        summary: "拦截仓库通过 terms-files 或内联词表配置的禁用词（工具不内置默认词表）",
        example_bad: "在 .sloplint.toml 引用词表文件或声明内联词后，命中已禁用表述",
        example_good: "按词表中的说明改写为直白表达",
        ignore_hint: "合法超串: banned-terms.allow-phrases | 停用整词: banned-terms.allow-terms | 行内: <!-- sloplint-disable-line banned-terms --> 或 sloplint-ignore[banned-terms]",
        config_keys: &[
            "rules.banned-terms",
            "banned-terms.terms-files",
            "banned-terms.words",
            "banned-terms.allow-terms",
            "banned-terms.allow-phrases",
            "banned-terms.hint",
            "banned-terms.terms",
        ],
    },
    RuleInfo {
        id: RuleId::ListSemicolons,
        default_enabled: true,
        summary: "拦截单条 Markdown 列表项堆叠过多中文分号「；」，防止把多个独立主题硬并一行",
        example_bad: "- 规则：A；B；C；D",
        example_good: "按主题拆分为多个短列表项或两层子列表",
        ignore_hint: "Markdown: <!-- sloplint-disable-line list-semicolons -->",
        config_keys: &[
            "rules.list-semicolons",
            "list-semicolons.max",
            "list-semicolons.hint",
        ],
    },
    RuleInfo {
        id: RuleId::ForbidCjkComments,
        default_enabled: false,
        summary: "按目录约束源码注释禁止包含中文字符（默认关闭，按仓配置开启）",
        example_bad: "// 在 src/ 中混入中文注释",
        example_good: "// Keep source comments in English inside configured paths",
        ignore_hint: "注释: sloplint-ignore[forbid-cjk-comments]",
        config_keys: &[
            "rules.forbid-cjk-comments",
            "forbid-cjk-comments.paths",
            "forbid-cjk-comments.hint",
        ],
    },
];

pub fn all_rules() -> &'static [RuleInfo] {
    RULES_CATALOG
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommentStyle {
    Hash,
    Slash,
    Rust,
    Go,
    Css,
    Astro,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Markdown,
    Comments(CommentStyle),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub rule: RuleId,
    /// 1-based line number.
    pub line: usize,
    /// 1-based Unicode scalar column number.
    pub col: usize,
    pub message: String,
    pub snippet: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LintOptions {
    pub zh_slash: bool,
    pub zh_slash_mixed: bool,
    pub zh_slash_allow: Vec<String>,
    pub banned_terms: bool,
    /// Active banned terms after resolving external terms-files, inline words/terms, and allow-terms.
    /// Empty by default (no built-in terms are enabled automatically).
    pub banned_terms_list: Vec<BannedTerm>,
    /// Safe superstring phrases exempted whenever they cover a banned-term match.
    pub banned_terms_allow_phrases: Vec<String>,
    pub list_semicolons: bool,
    pub list_semicolons_max: usize,
    pub forbid_cjk_comments: bool,
    pub skip_archived_decisions: bool,
}

impl Default for LintOptions {
    fn default() -> Self {
        Self {
            zh_slash: true,
            zh_slash_mixed: true,
            zh_slash_allow: Vec::new(),
            banned_terms: true,
            banned_terms_list: Vec::new(),
            banned_terms_allow_phrases: Vec::new(),
            list_semicolons: true,
            list_semicolons_max: 2,
            forbid_cjk_comments: false,
            skip_archived_decisions: true,
        }
    }
}

pub(super) struct CompiledTerm {
    pub(super) term: String,
    pub(super) note: Option<String>,
    pub(super) is_ascii: bool,
}

pub(crate) struct CompiledTerms {
    pub(super) automaton: Option<AhoCorasick>,
    /// Pattern IDs `0..entries.len()` are banned terms; IDs `entries.len()..` are allow phrases.
    pub(super) entries: Vec<CompiledTerm>,
    /// Whether each allow-phrase pattern (`pid - entries.len()`) is pure ASCII and needs word boundaries.
    pub(super) allow_is_ascii: Vec<bool>,
}

impl CompiledTerms {
    pub(crate) fn build(terms: &[BannedTerm], allow_phrases: &[String]) -> Self {
        let entries: Vec<CompiledTerm> = terms
            .iter()
            .filter(|entry| !entry.term.is_empty())
            .map(|entry| CompiledTerm {
                is_ascii: entry.term.is_ascii(),
                term: entry.term.clone(),
                note: entry.note.clone(),
            })
            .collect();
        if entries.is_empty() {
            return Self {
                automaton: None,
                entries,
                allow_is_ascii: Vec::new(),
            };
        }
        let filtered_allows: Vec<&str> = allow_phrases
            .iter()
            .map(String::as_str)
            .filter(|phrase| !phrase.is_empty())
            .collect();
        let allow_is_ascii: Vec<bool> = filtered_allows.iter().map(|p| p.is_ascii()).collect();
        let patterns = entries
            .iter()
            .map(|e| e.term.as_str())
            .chain(filtered_allows);
        let automaton = AhoCorasick::new(patterns).ok();
        Self {
            automaton,
            entries,
            allow_is_ascii,
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.automaton.is_none() || self.entries.is_empty()
    }
}

/// Pre-compiled, thread-safe (`Send + Sync`) lint configuration shared across a file batch
/// so per-file linting avoids cloning term lists or rebuilding automatons.
pub(crate) struct CompiledLintPlan<'a> {
    pub(crate) zh_slash: bool,
    pub(crate) zh_slash_mixed: bool,
    pub(crate) zh_slash_allow: &'a [String],
    pub(crate) banned_terms: bool,
    pub(crate) compiled_terms: CompiledTerms,
    pub(crate) list_semicolons: bool,
    pub(crate) list_semicolons_max: usize,
    pub(crate) skip_archived_decisions: bool,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct FileLintOverrides {
    pub(crate) forbid_cjk_comments: bool,
    pub(crate) ignored_rules: DisableFilter,
}

pub(crate) struct LintPlanSpec<'a> {
    pub(crate) zh_slash: bool,
    pub(crate) zh_slash_mixed: bool,
    pub(crate) zh_slash_allow: &'a [String],
    pub(crate) banned_terms: bool,
    pub(crate) banned_terms_list: &'a [BannedTerm],
    pub(crate) banned_terms_allow_phrases: &'a [String],
    pub(crate) list_semicolons: bool,
    pub(crate) list_semicolons_max: usize,
    pub(crate) skip_archived_decisions: bool,
}

impl<'a> CompiledLintPlan<'a> {
    pub(crate) fn compile(spec: LintPlanSpec<'a>) -> Self {
        let compiled_terms = if spec.banned_terms {
            CompiledTerms::build(spec.banned_terms_list, spec.banned_terms_allow_phrases)
        } else {
            CompiledTerms {
                automaton: None,
                entries: Vec::new(),
                allow_is_ascii: Vec::new(),
            }
        };
        Self {
            zh_slash: spec.zh_slash,
            zh_slash_mixed: spec.zh_slash_mixed,
            zh_slash_allow: spec.zh_slash_allow,
            banned_terms: spec.banned_terms,
            compiled_terms,
            list_semicolons: spec.list_semicolons,
            list_semicolons_max: spec.list_semicolons_max,
            skip_archived_decisions: spec.skip_archived_decisions,
        }
    }

    #[must_use]
    pub(crate) fn lint_text(
        &self,
        content: &str,
        kind: FileKind,
        overrides: &FileLintOverrides,
    ) -> Vec<Diagnostic> {
        let mut diagnostics = match kind {
            FileKind::Markdown => markdown::lint_markdown(content, self, overrides),
            FileKind::Comments(style) => comments::lint_comments(content, style, self, overrides),
        };
        diagnostics.sort_by_key(|d| (d.line, d.col, d.rule));
        diagnostics
    }
}

/// Pure in-memory linting entrypoint for a single file's content.
#[must_use]
pub fn lint_text(content: &str, kind: FileKind, options: &LintOptions) -> Vec<Diagnostic> {
    let plan = CompiledLintPlan::compile(LintPlanSpec {
        zh_slash: options.zh_slash,
        zh_slash_mixed: options.zh_slash_mixed,
        zh_slash_allow: &options.zh_slash_allow,
        banned_terms: options.banned_terms,
        banned_terms_list: &options.banned_terms_list,
        banned_terms_allow_phrases: &options.banned_terms_allow_phrases,
        list_semicolons: options.list_semicolons,
        list_semicolons_max: options.list_semicolons_max,
        skip_archived_decisions: options.skip_archived_decisions,
    });
    let overrides = FileLintOverrides {
        forbid_cjk_comments: options.forbid_cjk_comments,
        ignored_rules: DisableFilter::default(),
    };
    plan.lint_text(content, kind, &overrides)
}

#[derive(Debug, Clone, Default)]
pub(crate) struct DisableFilter {
    all: bool,
    rules: Vec<RuleId>,
}

impl DisableFilter {
    pub(crate) fn all() -> Self {
        Self {
            all: true,
            rules: Vec::new(),
        }
    }

    pub(crate) fn from_rules(rules: &[RuleId]) -> Self {
        Self {
            all: false,
            rules: rules.to_vec(),
        }
    }

    pub(crate) fn parse_rule_list(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Self::all();
        }
        let mut rules = Vec::new();
        for token in trimmed.split([',', ' ', '\t']) {
            if let Some(rule) = RuleId::parse(token)
                && !rules.contains(&rule)
            {
                rules.push(rule);
            }
        }
        // Unknown rule names never escalate to disabling all rules.
        Self { all: false, rules }
    }

    pub(crate) fn suppresses(&self, rule: RuleId) -> bool {
        self.all || self.rules.contains(&rule)
    }

    pub(crate) fn merge(&mut self, other: &Self) {
        if other.all {
            self.all = true;
            return;
        }
        for rule in &other.rules {
            if !self.rules.contains(rule) {
                self.rules.push(*rule);
            }
        }
    }
}

/// Returns `true` for CJK Unified Ideographs (core Chinese characters).
pub(super) fn is_han(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0x20000..=0x2A6DF
            | 0x2A700..=0x2B73F
            | 0x2B740..=0x2B81F
            | 0x2B820..=0x2CEAF
            | 0x2CEB0..=0x2EBEF
            | 0x30000..=0x3134F
    )
}

pub(super) fn contains_han(text: &str) -> bool {
    text.chars().any(is_han)
}

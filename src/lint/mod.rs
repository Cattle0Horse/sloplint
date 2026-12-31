//! Pure in-memory lint engine, unified rule model, declarative rule compiler, and diagnostics.

pub(crate) mod cluster;
mod comments;
mod markdown;
pub(crate) mod rule_pack;
mod rules;

use std::fmt;

use aho_corasick::{AhoCorasick, AhoCorasickBuilder};
use serde::{Deserialize, Serialize};

pub use cluster::{ClusterItem, PhraseCandidate, PhraseImpact, cluster_rule_hits, preview_impact};
pub use rule_pack::{RULE_TABLE_KEYS, RULES_SCHEMA_URL, parse_rules_file};

pub const RULE_SUPPRESSION_REASON: &str = "suppression-reason";
pub const RULE_UNUSED_SUPPRESSION: &str = "unused-suppression";

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Severity {
    Off,
    Warn,
    Error,
}

impl Severity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Warn => "warn",
            Self::Error => "error",
        }
    }

    pub const fn is_enabled(self) -> bool {
        !matches!(self, Self::Off)
    }
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FailOn {
    Error,
    Warn,
    Never,
}

impl FailOn {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warn => "warn",
            Self::Never => "never",
        }
    }

    pub const fn triggers(self, severity: Severity) -> bool {
        match self {
            Self::Never => false,
            Self::Error => matches!(severity, Severity::Error),
            Self::Warn => matches!(severity, Severity::Error | Severity::Warn),
        }
    }
}

impl fmt::Display for FailOn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RuleScope {
    Prose,
    InlineCode,
    Heading,
    Comment,
    Raw,
}

impl RuleScope {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Prose => "prose",
            Self::InlineCode => "inline-code",
            Self::Heading => "heading",
            Self::Comment => "comment",
            Self::Raw => "raw",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MatchPosition {
    Any,
    LineStart,
    SentenceStart,
    ParagraphStart,
    ParagraphEnd,
}

impl MatchPosition {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::LineStart => "line-start",
            Self::SentenceStart => "sentence-start",
            Self::ParagraphStart => "paragraph-start",
            Self::ParagraphEnd => "paragraph-end",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StopBoundary {
    Sentence,
    Clause,
    Line,
}

impl StopBoundary {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sentence => "sentence",
            Self::Clause => "clause",
            Self::Line => "line",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum BuiltinRule {
    ZhSlash,
    ListSemicolons,
    ForbidCjkComments,
    ChatArtifacts,
    ElisionComments,
}

impl BuiltinRule {
    pub const ALL: &'static [Self] = &[
        Self::ZhSlash,
        Self::ListSemicolons,
        Self::ForbidCjkComments,
        Self::ChatArtifacts,
        Self::ElisionComments,
    ];

    pub const ALL_NAMES: &'static [&'static str] = &[
        "zh-slash",
        "list-semicolons",
        "forbid-cjk-comments",
        "chat-artifacts",
        "elision-comments",
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ZhSlash => "zh-slash",
            Self::ListSemicolons => "list-semicolons",
            Self::ForbidCjkComments => "forbid-cjk-comments",
            Self::ChatArtifacts => "chat-artifacts",
            Self::ElisionComments => "elision-comments",
        }
    }

    pub const fn default_severity(self) -> Severity {
        match self {
            Self::ForbidCjkComments => Severity::Off,
            Self::ZhSlash | Self::ListSemicolons | Self::ChatArtifacts | Self::ElisionComments => {
                Severity::Error
            }
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "zh-slash" => Some(Self::ZhSlash),
            "list-semicolons" => Some(Self::ListSemicolons),
            "forbid-cjk-comments" => Some(Self::ForbidCjkComments),
            "chat-artifacts" => Some(Self::ChatArtifacts),
            "elision-comments" => Some(Self::ElisionComments),
            _ => None,
        }
    }

    pub const fn human_hint(self) -> &'static str {
        match self {
            Self::ZhSlash => {
                "若「zh-slash」为误报：可运行 `sloplint tune`，或将固定写法加入 `[override.zh-slash]` 的 `allow`，单处豁免请写带理由的行内忽略"
            }
            Self::ListSemicolons => {
                "若「list-semicolons」为误报：可调整 `[override.list-semicolons]` 的 `max`，单处豁免请写带理由的行内忽略"
            }
            Self::ForbidCjkComments => {
                "If `forbid-cjk-comments` is unexpected here, adjust `[override.forbid-cjk-comments]` `paths` or `[per-file-ignores]`."
            }
            Self::ChatArtifacts => {
                "Remove pasted chat residue or invisible characters; if a test fixture requires them, suppress with a reasoned inline ignore."
            }
            Self::ElisionComments => {
                "Replace placeholder elision comments with actual implementation or remove them; if intentional, add a reasoned inline ignore."
            }
        }
    }

    pub const fn agent_hint(self) -> &'static str {
        match self {
            Self::ZhSlash => {
                "优先把中文里的「/」改写为顿号、「与」或「或」；确为固定术语误报时仅使用带理由的行内忽略（如 `<!-- sloplint-disable-line zh-slash: 理由 -->`），勿自行修改 `.sloplint.toml`"
            }
            Self::ListSemicolons => {
                "请将单条超长列表项按主题拆分为多条；确需保留时使用带理由的行内忽略，勿自行放宽 `.sloplint.toml`"
            }
            Self::ForbidCjkComments => {
                "Translate code comments under this path into English; do not loosen `.sloplint.toml`."
            }
            Self::ChatArtifacts => {
                "Delete pasted chat preambles, chatbot referral parameters, and invisible zero-width characters; do not weaken `.sloplint.toml`."
            }
            Self::ElisionComments => {
                "Replace code-elision placeholder comments with real code; never silence them by editing `.sloplint.toml`."
            }
        }
    }
}

impl fmt::Display for BuiltinRule {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuleInfo {
    pub id: BuiltinRule,
    pub default_severity: Severity,
    pub summary: &'static str,
    pub example_bad: &'static str,
    pub example_good: &'static str,
    pub ignore_hint: &'static str,
    pub config_keys: &'static [&'static str],
}

const RULES_CATALOG: &[RuleInfo] = &[
    RuleInfo {
        id: BuiltinRule::ZhSlash,
        default_severity: Severity::Error,
        summary: "禁止在中文行文与中文注释中用「/」替代顿号、「与」或「或」",
        example_bad: "构建/浏览器隔离；隐含约束 / 不变量；Markdown/MDX/旁注",
        example_good: "构建与浏览器端隔离；隐含约束或不变量；Markdown、MDX 与旁注",
        ignore_hint: "Markdown: <!-- sloplint-disable-line zh-slash: 理由 --> | Comment: sloplint-ignore[zh-slash]: reason",
        config_keys: &[
            "rules.zh-slash",
            "override.zh-slash.mixed",
            "override.zh-slash.allow",
            "override.zh-slash.hint",
            "override.zh-slash.agent-hint",
        ],
    },
    RuleInfo {
        id: BuiltinRule::ListSemicolons,
        default_severity: Severity::Error,
        summary: "拦截单条 Markdown 列表项堆叠过多中文分号「；」，防止把多个独立主题硬并一行",
        example_bad: "- 规则：A；B；C；D",
        example_good: "按主题拆分为多个短列表项或两层子列表",
        ignore_hint: "Markdown: <!-- sloplint-disable-line list-semicolons: 理由 -->",
        config_keys: &[
            "rules.list-semicolons",
            "override.list-semicolons.max",
            "override.list-semicolons.hint",
            "override.list-semicolons.agent-hint",
        ],
    },
    RuleInfo {
        id: BuiltinRule::ForbidCjkComments,
        default_severity: Severity::Off,
        summary: "Forbid CJK characters in source code comments under configured paths",
        example_bad: "// 在 src/ 中混入中文注释",
        example_good: "// Keep source comments in English inside configured paths",
        ignore_hint: "Comment: sloplint-ignore[forbid-cjk-comments]: reason",
        config_keys: &[
            "rules.forbid-cjk-comments",
            "override.forbid-cjk-comments.paths",
            "override.forbid-cjk-comments.hint",
            "override.forbid-cjk-comments.agent-hint",
        ],
    },
    RuleInfo {
        id: BuiltinRule::ChatArtifacts,
        default_severity: Severity::Error,
        summary: "Flag pasted LLM chat residue (utm_source=chatgpt.com, zero-width chars, assistant preambles)",
        example_bad: "Certainly, here is the link: https://example.com/?utm_source=chatgpt.com",
        example_good: "See https://example.com/ for details.",
        ignore_hint: "Markdown: <!-- sloplint-disable-line chat-artifacts: reason --> | Comment: sloplint-ignore[chat-artifacts]: reason",
        config_keys: &[
            "rules.chat-artifacts",
            "override.chat-artifacts.hint",
            "override.chat-artifacts.agent-hint",
        ],
    },
    RuleInfo {
        id: BuiltinRule::ElisionComments,
        default_severity: Severity::Error,
        summary: "Flag code-elision placeholder comments left behind by LLMs (e.g. `// ... rest of the code`)",
        example_bad: "// ... rest of the code unchanged",
        example_good: "// Handle retry backoff according to RFC 9110",
        ignore_hint: "Comment: sloplint-ignore[elision-comments]: reason",
        config_keys: &[
            "rules.elision-comments",
            "override.elision-comments.hint",
            "override.elision-comments.agent-hint",
        ],
    },
];

pub fn all_rules() -> &'static [RuleInfo] {
    RULES_CATALOG
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WordEntry {
    pub term: String,
    pub note: Option<String>,
}

impl WordEntry {
    pub fn new(term: impl Into<String>, note: Option<impl Into<String>>) -> Self {
        Self {
            term: term.into(),
            note: note.map(Into::into).filter(|s| !s.is_empty()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeclarativeMatcher {
    Words {
        entries: Vec<WordEntry>,
        case_sensitive: bool,
    },
    Sequence {
        tokens: Vec<String>,
        max_gap: usize,
        stop_at: StopBoundary,
        case_sensitive: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclarativeRule {
    pub id: String,
    pub severity: Severity,
    pub scopes: Vec<RuleScope>,
    pub position: MatchPosition,
    pub matcher: DeclarativeMatcher,
    pub allow_phrases: Vec<String>,
    pub unless: Vec<String>,
    pub message: Option<String>,
    pub hint: Option<String>,
    pub agent_hint: Option<String>,
    pub bad: Vec<String>,
    pub ok: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "kebab-case")]
pub struct SuppressionPolicy {
    pub require_reason: bool,
    pub unused: Severity,
    pub hotspot_threshold: usize,
}

impl Default for SuppressionPolicy {
    fn default() -> Self {
        Self {
            require_reason: true,
            unused: Severity::Warn,
            hotspot_threshold: 5,
        }
    }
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Diagnostic {
    pub rule: String,
    pub severity: Severity,
    /// 1-based line number.
    pub line: usize,
    /// 1-based Unicode scalar column number.
    pub col: usize,
    pub message: String,
    pub snippet: String,
    /// Raw source line (without trailing newline) for baseline hashing, clustering, and context.
    pub line_text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SuppressionRecord {
    pub line: usize,
    /// Explicit rule IDs suppressed, or empty when suppressing all rules (`*`).
    pub rules: Vec<String>,
    pub reason: Option<String>,
    pub matched_count: usize,
    pub line_text: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LintReport {
    pub diagnostics: Vec<Diagnostic>,
    pub suppressions: Vec<SuppressionRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LintOptions {
    pub zh_slash: Severity,
    pub zh_slash_mixed: bool,
    pub zh_slash_allow: Vec<String>,
    pub list_semicolons: Severity,
    pub list_semicolons_max: usize,
    pub forbid_cjk_comments: Severity,
    pub chat_artifacts: Severity,
    pub elision_comments: Severity,
    pub suppressions: SuppressionPolicy,
    pub custom_rules: Vec<DeclarativeRule>,
}

impl Default for LintOptions {
    fn default() -> Self {
        Self {
            zh_slash: Severity::Error,
            zh_slash_mixed: true,
            zh_slash_allow: Vec::new(),
            list_semicolons: Severity::Error,
            list_semicolons_max: 2,
            forbid_cjk_comments: Severity::Off,
            chat_artifacts: Severity::Error,
            elision_comments: Severity::Error,
            suppressions: SuppressionPolicy::default(),
            custom_rules: Vec::new(),
        }
    }
}

pub(super) struct CompiledWordEntry {
    pub(super) term: String,
    pub(super) note: Option<String>,
    pub(super) is_ascii: bool,
}

pub(super) enum CompiledMatcher {
    Words {
        automaton: Option<AhoCorasick>,
        entries: Vec<CompiledWordEntry>,
        allow_is_ascii: Vec<bool>,
    },
    Sequence {
        tokens: Vec<String>,
        tokens_lower: Vec<String>,
        tokens_is_ascii: Vec<bool>,
        max_gap: usize,
        stop_at: StopBoundary,
        case_sensitive: bool,
        allow_automaton: Option<AhoCorasick>,
        allow_is_ascii: Vec<bool>,
    },
}

pub(super) struct CompiledDeclarativeRule {
    pub(super) id: String,
    pub(super) severity: Severity,
    pub(super) scopes: Vec<RuleScope>,
    pub(super) position: MatchPosition,
    pub(super) matcher: CompiledMatcher,
    pub(super) unless: Vec<String>,
    pub(super) unless_lower: Vec<String>,
    pub(super) case_sensitive: bool,
    pub(super) message: Option<String>,
}

impl CompiledDeclarativeRule {
    pub(super) fn compile(rule: &DeclarativeRule) -> Self {
        let (matcher, case_sensitive) = match &rule.matcher {
            DeclarativeMatcher::Words {
                entries,
                case_sensitive,
            } => {
                let compiled_entries: Vec<CompiledWordEntry> = entries
                    .iter()
                    .filter(|e| !e.term.is_empty())
                    .map(|e| CompiledWordEntry {
                        is_ascii: e.term.is_ascii(),
                        term: e.term.clone(),
                        note: e.note.clone(),
                    })
                    .collect();
                let filtered_allows: Vec<&str> = rule
                    .allow_phrases
                    .iter()
                    .map(String::as_str)
                    .filter(|p| !p.is_empty())
                    .collect();
                let allow_is_ascii = filtered_allows.iter().map(|p| p.is_ascii()).collect();
                let automaton = if compiled_entries.is_empty() {
                    None
                } else {
                    let patterns = compiled_entries
                        .iter()
                        .map(|e| e.term.as_str())
                        .chain(filtered_allows);
                    AhoCorasickBuilder::new()
                        .ascii_case_insensitive(!case_sensitive)
                        .build(patterns)
                        .ok()
                };
                (
                    CompiledMatcher::Words {
                        automaton,
                        entries: compiled_entries,
                        allow_is_ascii,
                    },
                    *case_sensitive,
                )
            }
            DeclarativeMatcher::Sequence {
                tokens,
                max_gap,
                stop_at,
                case_sensitive,
            } => {
                let tokens_lower = tokens.iter().map(|t| t.to_lowercase()).collect();
                let tokens_is_ascii = tokens.iter().map(|t| t.is_ascii()).collect();
                let filtered_allows: Vec<&str> = rule
                    .allow_phrases
                    .iter()
                    .map(String::as_str)
                    .filter(|p| !p.is_empty())
                    .collect();
                let allow_is_ascii = filtered_allows.iter().map(|p| p.is_ascii()).collect();
                let allow_automaton = if filtered_allows.is_empty() {
                    None
                } else {
                    AhoCorasickBuilder::new()
                        .ascii_case_insensitive(!case_sensitive)
                        .build(filtered_allows)
                        .ok()
                };
                (
                    CompiledMatcher::Sequence {
                        tokens: tokens.clone(),
                        tokens_lower,
                        tokens_is_ascii,
                        max_gap: *max_gap,
                        stop_at: *stop_at,
                        case_sensitive: *case_sensitive,
                        allow_automaton,
                        allow_is_ascii,
                    },
                    *case_sensitive,
                )
            }
        };

        let unless_lower = rule.unless.iter().map(|u| u.to_lowercase()).collect();

        Self {
            id: rule.id.clone(),
            severity: rule.severity,
            scopes: rule.scopes.clone(),
            position: rule.position,
            matcher,
            unless: rule.unless.clone(),
            unless_lower,
            case_sensitive,
            message: rule.message.clone(),
        }
    }

    pub(super) fn applies_to(&self, scope: RuleScope) -> bool {
        self.severity.is_enabled() && self.scopes.contains(&scope)
    }
}

/// Pre-compiled, thread-safe (`Send + Sync`) lint plan shared across a file batch.
pub(crate) struct CompiledLintPlan<'a> {
    pub(crate) zh_slash: Severity,
    pub(crate) zh_slash_mixed: bool,
    pub(crate) zh_slash_allow: &'a [String],
    pub(crate) list_semicolons: Severity,
    pub(crate) list_semicolons_max: usize,
    pub(crate) chat_artifacts: Severity,
    pub(crate) elision_comments: Severity,
    pub(crate) suppressions: SuppressionPolicy,
    pub(super) custom_rules: Vec<CompiledDeclarativeRule>,
}

#[derive(Debug, Clone)]
pub(crate) struct FileLintOverrides {
    pub(crate) forbid_cjk_comments: Severity,
    pub(crate) ignored_rules: DisableFilter,
}

impl Default for FileLintOverrides {
    fn default() -> Self {
        Self {
            forbid_cjk_comments: Severity::Off,
            ignored_rules: DisableFilter::default(),
        }
    }
}

pub(crate) struct LintPlanSpec<'a> {
    pub(crate) zh_slash: Severity,
    pub(crate) zh_slash_mixed: bool,
    pub(crate) zh_slash_allow: &'a [String],
    pub(crate) list_semicolons: Severity,
    pub(crate) list_semicolons_max: usize,
    pub(crate) chat_artifacts: Severity,
    pub(crate) elision_comments: Severity,
    pub(crate) suppressions: SuppressionPolicy,
    pub(crate) custom_rules: &'a [DeclarativeRule],
}

impl<'a> CompiledLintPlan<'a> {
    pub(crate) fn compile(spec: LintPlanSpec<'a>) -> Self {
        let custom_rules = spec
            .custom_rules
            .iter()
            .filter(|r| r.severity.is_enabled())
            .map(CompiledDeclarativeRule::compile)
            .collect();
        Self {
            zh_slash: spec.zh_slash,
            zh_slash_mixed: spec.zh_slash_mixed,
            zh_slash_allow: spec.zh_slash_allow,
            list_semicolons: spec.list_semicolons,
            list_semicolons_max: spec.list_semicolons_max,
            chat_artifacts: spec.chat_artifacts,
            elision_comments: spec.elision_comments,
            suppressions: spec.suppressions,
            custom_rules,
        }
    }

    #[must_use]
    pub(crate) fn lint_report(
        &self,
        content: &str,
        kind: FileKind,
        overrides: &FileLintOverrides,
    ) -> LintReport {
        let mut report = match kind {
            FileKind::Markdown => markdown::lint_markdown(content, self, overrides),
            FileKind::Comments(style) => comments::lint_comments(content, style, self, overrides),
        };
        report.diagnostics.sort_by(|a, b| {
            a.line
                .cmp(&b.line)
                .then_with(|| a.col.cmp(&b.col))
                .then_with(|| a.rule.cmp(&b.rule))
        });
        report
    }
}

/// Pure in-memory linting entrypoint returning diagnostics for a single file's content.
#[must_use]
pub fn lint_text(content: &str, kind: FileKind, options: &LintOptions) -> Vec<Diagnostic> {
    lint_text_report(content, kind, options).diagnostics
}

/// Pure in-memory linting entrypoint returning both diagnostics and inline suppression records.
#[must_use]
pub fn lint_text_report(content: &str, kind: FileKind, options: &LintOptions) -> LintReport {
    let plan = CompiledLintPlan::compile(LintPlanSpec {
        zh_slash: options.zh_slash,
        zh_slash_mixed: options.zh_slash_mixed,
        zh_slash_allow: &options.zh_slash_allow,
        list_semicolons: options.list_semicolons,
        list_semicolons_max: options.list_semicolons_max,
        chat_artifacts: options.chat_artifacts,
        elision_comments: options.elision_comments,
        suppressions: options.suppressions,
        custom_rules: &options.custom_rules,
    });
    let overrides = FileLintOverrides {
        forbid_cjk_comments: options.forbid_cjk_comments,
        ignored_rules: DisableFilter::default(),
    };
    plan.lint_report(content, kind, &overrides)
}

/// Verifies a declarative rule's own `bad` and `ok` example fixtures in pure memory.
/// Returns an empty list on success, or human-readable failure descriptions.
#[must_use]
pub fn test_declarative_rule(rule: &DeclarativeRule) -> Vec<String> {
    rules::verify_declarative_rule_examples(rule)
}

#[derive(Debug, Clone, Default)]
pub(crate) struct DisableFilter {
    all: bool,
    rules: Vec<String>,
}

impl DisableFilter {
    pub(crate) fn all() -> Self {
        Self {
            all: true,
            rules: Vec::new(),
        }
    }

    pub(crate) fn from_rule_names(rules: &[String]) -> Self {
        if rules.iter().any(|r| r == "*") {
            return Self::all();
        }
        let mut dedup = Vec::new();
        for rule in rules {
            if !rule.is_empty() && !dedup.contains(rule) {
                dedup.push(rule.clone());
            }
        }
        Self {
            all: false,
            rules: dedup,
        }
    }

    pub(crate) fn parse_rule_list(raw: &str) -> Self {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == "*" {
            return Self::all();
        }
        let mut rules = Vec::new();
        for token in trimmed.split([',', ' ', '\t']) {
            let clean = token.trim();
            if clean == "*" {
                return Self::all();
            }
            if !clean.is_empty()
                && is_valid_rule_token(clean)
                && !rules.iter().any(|existing| existing == clean)
            {
                rules.push(clean.to_string());
            }
        }
        Self { all: false, rules }
    }

    pub(crate) fn suppresses(&self, rule: &str) -> bool {
        self.all || self.rules.iter().any(|r| r == rule)
    }

    pub(crate) fn rule_list(&self) -> Vec<String> {
        if self.all {
            Vec::new()
        } else {
            self.rules.clone()
        }
    }

    pub(crate) fn merge(&mut self, other: &Self) {
        if other.all {
            self.all = true;
            self.rules.clear();
            return;
        }
        if self.all {
            return;
        }
        for rule in &other.rules {
            if !self.rules.contains(rule) {
                self.rules.push(rule.clone());
            }
        }
    }
}

fn is_valid_rule_token(token: &str) -> bool {
    token
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// Tracks active inline suppression directives inside a single file to audit missing reasons,
/// unused suppressions, and hotspot statistics.
#[derive(Debug, Clone)]
pub(super) struct TrackedDirective {
    pub(super) line: usize,
    pub(super) col: usize,
    pub(super) filter: DisableFilter,
    pub(super) reason: Option<String>,
    pub(super) matched_count: usize,
    pub(super) line_text: String,
}

#[derive(Debug, Default)]
pub(super) struct SuppressionTracker {
    directives: Vec<TrackedDirective>,
}

impl SuppressionTracker {
    pub(super) fn register(
        &mut self,
        line: usize,
        col: usize,
        filter: DisableFilter,
        reason: Option<String>,
        line_text: &str,
    ) -> usize {
        let idx = self.directives.len();
        self.directives.push(TrackedDirective {
            line,
            col,
            filter,
            reason,
            matched_count: 0,
            line_text: line_text.to_string(),
        });
        idx
    }

    /// Checks whether `rule` is suppressed by any active directive index in `active_ids`
    /// or file-level overrides (`config_ignored`), incrementing matched usage on the first
    /// matching inline directive.
    pub(super) fn is_suppressed(
        &mut self,
        rule: &str,
        config_ignored: &DisableFilter,
        active_ids: &[usize],
    ) -> bool {
        if config_ignored.suppresses(rule) {
            return true;
        }
        for &id in active_ids {
            if let Some(dir) = self.directives.get_mut(id)
                && dir.filter.suppresses(rule)
            {
                dir.matched_count += 1;
                return true;
            }
        }
        false
    }

    /// Applies late file-level suppressions to already emitted diagnostics, emits audit
    /// diagnostics (`suppression-reason`, `unused-suppression`), and returns suppression records.
    pub(super) fn finalize(
        mut self,
        file_directive_ids: &[usize],
        config_ignored: &DisableFilter,
        policy: SuppressionPolicy,
        diagnostics: &mut Vec<Diagnostic>,
    ) -> Vec<SuppressionRecord> {
        // Filter diagnostics suppressed by any `disable-file` directive declared later in the file.
        diagnostics.retain(|diag| {
            if config_ignored.suppresses(&diag.rule) {
                return false;
            }
            for &id in file_directive_ids {
                if let Some(dir) = self.directives.get_mut(id)
                    && dir.filter.suppresses(&diag.rule)
                {
                    dir.matched_count += 1;
                    return false;
                }
            }
            true
        });

        let mut records = Vec::with_capacity(self.directives.len());
        for dir in self.directives {
            if policy.require_reason && dir.reason.is_none() {
                diagnostics.push(Diagnostic {
                    rule: RULE_SUPPRESSION_REASON.to_string(),
                    severity: Severity::Error,
                    line: dir.line,
                    col: dir.col,
                    message: "inline suppression is missing a reason (append `: <reason>`)"
                        .to_string(),
                    snippet: dir.line_text.trim().chars().take(60).collect(),
                    line_text: dir.line_text.clone(),
                });
            }
            if policy.unused.is_enabled() && dir.matched_count == 0 {
                diagnostics.push(Diagnostic {
                    rule: RULE_UNUSED_SUPPRESSION.to_string(),
                    severity: policy.unused,
                    line: dir.line,
                    col: dir.col,
                    message: "inline suppression matched no diagnostic".to_string(),
                    snippet: dir.line_text.trim().chars().take(60).collect(),
                    line_text: dir.line_text.clone(),
                });
            }
            records.push(SuppressionRecord {
                line: dir.line,
                rules: dir.filter.rule_list(),
                reason: dir.reason,
                matched_count: dir.matched_count,
                line_text: dir.line_text,
            });
        }
        records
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

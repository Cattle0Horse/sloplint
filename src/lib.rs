//! Static linter for LLM expression quirks, jargon, and comment quality in docs and code.
//!
//! Architecture layers (strictly acyclic, top-down only):
//! - `cli`: process/CLI entrypoint (`clap`), subcommand routing, interactive `tune` (`toml_edit`), Antigravity Stop hook
//! - `files`: `.gitignore`-aware discovery (`ignore`), Git diff scope, `sha2` baseline, local file cache, batch I/O
//! - `config`: `.sloplint.toml` (`serde` + `toml`) configuration and rule pack loader
//! - `lint`: pure in-memory Markdown/comment scanners, declarative rule parser/engine, clustering

#[doc(hidden)]
pub mod cli;
pub mod config;
mod files;
mod lint;

pub use lint::{
    BuiltinRule, ClusterItem, CommentStyle, DeclarativeMatcher, DeclarativeRule, Diagnostic,
    FailOn, FileKind, LintOptions, LintReport, MatchPosition, PhraseCandidate, PhraseImpact,
    RULE_SUPPRESSION_REASON, RULE_TABLE_KEYS, RULE_UNUSED_SUPPRESSION, RULES_SCHEMA_URL, RuleInfo,
    RuleScope, Severity, StopBoundary, SuppressionPolicy, SuppressionRecord, WordEntry, all_rules,
    cluster_rule_hits, lint_text, lint_text_report, parse_rules_file, preview_impact,
    test_declarative_rule,
};

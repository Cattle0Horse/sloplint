//! Static linter for LLM expression quirks, jargon, and comment quality in docs and code.
//!
//! Architecture layers (strictly acyclic, top-down only):
//! - `cli`: process/CLI entrypoint, subcommand routing, diagnostics formatting, Antigravity Stop hook
//! - `files`: `.gitignore`-aware file discovery (`ignore`), Git diff scope, batch file I/O
//! - `config` + `json`: strict dependency-free TOML configuration and JSON helpers
//! - `lint`: pure in-memory Markdown/comment scanners, term dictionary parser, and rule checkers

#[doc(hidden)]
pub mod cli;
pub mod config;
mod files;
mod json;
mod lint;

pub use lint::{
    BannedTerm, CommentStyle, Diagnostic, FileKind, LintOptions, RuleId, RuleInfo, TermsDictionary,
    all_rules, lint_text, parse_terms_dictionary, parse_terms_toml,
};

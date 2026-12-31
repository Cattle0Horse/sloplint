//! Command-line argument definitions (`clap` derive) and build-time version metadata.

use std::{ffi::OsString, path::PathBuf};

use clap::{Args, Parser, Subcommand, ValueEnum, error::ErrorKind};

use crate::{files::GitScope, lint::FailOn};

pub(super) const VERSION: &str = match option_env!("SLOPLINT_VERSION") {
    Some(version) if !version.is_empty() => version,
    _ => env!("CARGO_PKG_VERSION"),
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(super) enum OutputFormat {
    Text,
    Json,
    Github,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(super) enum CliFailOn {
    Error,
    Warn,
    Never,
}

impl From<CliFailOn> for FailOn {
    fn from(value: CliFailOn) -> Self {
        match value {
            CliFailOn::Error => Self::Error,
            CliFailOn::Warn => Self::Warn,
            CliFailOn::Never => Self::Never,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(super) enum HookHost {
    Antigravity,
}

#[derive(Debug, Parser)]
#[command(
    name = "sloplint",
    version = VERSION,
    about = "Static linter for LLM expression quirks, jargon, and comment quality",
    arg_required_else_help = true
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Check docs and code comments (exit 1 when findings meet fail-on)
    Check(RawCheckArgs),
    /// Record or prune `.sloplint-baseline.json` snapshots
    Baseline(BaselineArgs),
    /// Interactively triage false positives into repo config or baseline
    Tune(TuneArgs),
    /// Run an AI agent lifecycle hook handler
    Hook(HookArgs),
    /// Create starter `.sloplint.toml` and optional agent hook configuration
    Init(InitArgs),
    /// List built-in and configured rules, or inspect details for a single rule
    Rules(RulesArgs),
    /// Validate (`check`) or inspect (`show`) effective configuration
    Config {
        #[command(subcommand)]
        action: RawConfigAction,
    },
}

#[derive(Debug, Args)]
struct RawCheckArgs {
    /// Files or directories to check (defaults to current working directory)
    #[arg(conflicts_with_all = ["changed", "staged", "base", "stdin"])]
    paths: Vec<PathBuf>,

    /// Only check Git modified/untracked files
    #[arg(long, conflicts_with_all = ["staged", "base", "stdin"])]
    changed: bool,

    /// Only check Git staged index content
    #[arg(long, conflicts_with_all = ["changed", "base", "stdin"])]
    staged: bool,

    /// Only check files changed relative to <REF> (plus untracked)
    #[arg(long, value_name = "REF", conflicts_with_all = ["changed", "staged", "stdin"])]
    base: Option<String>,

    /// Read content from stdin instead of files
    #[arg(long)]
    stdin: bool,

    /// Virtual filename for --stdin (default: stdin.md)
    #[arg(long = "stdin-filename", value_name = "PATH", requires = "stdin")]
    stdin_filename: Option<String>,

    /// Output format
    #[arg(long, value_enum, default_value_t = OutputFormat::Text)]
    format: OutputFormat,

    /// Lowest severity that exits 1 (overrides config `fail-on`)
    #[arg(long = "fail-on", value_enum)]
    fail_on: Option<CliFailOn>,

    /// Show per-rule hit summary, collocation clusters, and suppression hotspots
    #[arg(long)]
    stats: bool,

    /// Use an explicit baseline file
    #[arg(long = "baseline", value_name = "PATH", conflicts_with = "no_baseline")]
    baseline_path: Option<PathBuf>,

    /// Ignore baseline filtering for this run
    #[arg(long = "no-baseline")]
    no_baseline: bool,

    /// Skip reading and writing the local file cache
    #[arg(long = "no-cache")]
    no_cache: bool,

    /// Use an explicit config file
    #[arg(long = "config", value_name = "PATH", conflicts_with = "no_config")]
    config_path: Option<PathBuf>,

    /// Ignore project and user config files; use built-in defaults
    #[arg(long = "no-config", alias = "isolated")]
    no_config: bool,

    /// Respect `.gitignore`, `.ignore`, and git exclude files during directory walks
    #[arg(
        long = "respect-gitignore",
        value_name = "BOOL",
        num_args = 0..=1,
        default_missing_value = "true",
        require_equals = true
    )]
    respect_gitignore: Option<bool>,

    /// Disable all `exclude` patterns (while still honoring `respect-gitignore`)
    #[arg(long = "no-exclude")]
    no_exclude: bool,

    /// Ignore both `.gitignore`/`.ignore` files and `exclude` patterns
    #[arg(long = "no-ignore", conflicts_with_all = ["respect_gitignore", "no_exclude"])]
    no_ignore: bool,

    /// Include only matching relative paths (repeatable; overrides config `include`)
    #[arg(long = "include", value_name = "GLOB")]
    includes: Vec<String>,

    /// Exclude matching relative paths (repeatable)
    #[arg(long = "exclude", value_name = "GLOB")]
    excludes: Vec<String>,

    /// Run only specified rule(s) (repeatable)
    #[arg(long = "rule", value_name = "RULE_ID")]
    only_rules: Vec<String>,

    /// Disable specified rule(s) (repeatable)
    #[arg(long = "ignore-rule", value_name = "RULE_ID")]
    ignore_rules: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct CheckArgs {
    pub(super) paths: Vec<PathBuf>,
    pub(super) git_scope: Option<GitScope>,
    pub(super) stdin: bool,
    pub(super) stdin_filename: String,
    pub(super) format: OutputFormat,
    pub(super) fail_on: Option<FailOn>,
    pub(super) stats: bool,
    pub(super) baseline_path: Option<PathBuf>,
    pub(super) no_baseline: bool,
    pub(super) no_cache: bool,
    pub(super) config_path: Option<PathBuf>,
    pub(super) no_config: bool,
    pub(super) respect_gitignore: Option<bool>,
    pub(super) no_exclude: bool,
    pub(super) no_ignore: bool,
    pub(super) includes: Vec<String>,
    pub(super) excludes: Vec<String>,
    pub(super) only_rules: Vec<String>,
    pub(super) ignore_rules: Vec<String>,
}

#[derive(Debug, Args, PartialEq, Eq)]
pub(super) struct BaselineArgs {
    /// Remove resolved entries without absorbing any new issues
    #[arg(long)]
    pub(super) prune: bool,

    /// Explicit baseline output path (relative to project root)
    #[arg(long = "baseline", value_name = "PATH")]
    pub(super) baseline_path: Option<PathBuf>,

    /// Use an explicit config file
    #[arg(long = "config", value_name = "PATH", conflicts_with = "no_config")]
    pub(super) config_path: Option<PathBuf>,

    /// Ignore config files and use built-in defaults
    #[arg(long = "no-config", alias = "isolated")]
    pub(super) no_config: bool,
}

#[derive(Debug, Args, PartialEq, Eq)]
pub(super) struct TuneArgs {
    /// Use an explicit config file
    #[arg(long = "config", value_name = "PATH")]
    pub(super) config_path: Option<PathBuf>,

    /// Triage only specified rule(s) (repeatable)
    #[arg(long = "rule", value_name = "RULE_ID")]
    pub(super) only_rules: Vec<String>,

    /// Include baselined findings during triage
    #[arg(long = "no-baseline")]
    pub(super) no_baseline: bool,

    /// Skip reading the local file cache
    #[arg(long = "no-cache")]
    pub(super) no_cache: bool,
}

#[derive(Debug, Args, PartialEq, Eq)]
pub(super) struct HookArgs {
    /// Target agent host
    #[arg(value_enum)]
    pub(super) host: HookHost,

    /// Simulate a Stop event for the current directory without reading stdin
    #[arg(long = "dry-run")]
    pub(super) dry_run: bool,

    /// Read Stop event JSON from stdin (combine with --dry-run to test custom payloads)
    #[arg(long)]
    pub(super) stdin: bool,
}

#[derive(Debug, Args, PartialEq, Eq)]
pub(super) struct InitArgs {
    /// Overwrite existing `.sloplint.toml`
    #[arg(long)]
    pub(super) force: bool,

    /// Merge Stop hook entry into `.agents/hooks.json`
    #[arg(long, value_enum)]
    pub(super) hook: Option<HookHost>,
}

#[derive(Debug, Args, PartialEq, Eq)]
pub(super) struct RulesArgs {
    /// Inspect details for a single rule ID
    pub(super) rule: Option<String>,

    /// Load custom rules from an explicit config file
    #[arg(long = "config", value_name = "PATH")]
    pub(super) config_path: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
enum RawConfigAction {
    /// Validate `.sloplint.toml`, rule packs, and embedded rule examples
    Check {
        /// Optional path to config file
        #[arg(conflicts_with = "config_flag")]
        path: Option<PathBuf>,

        /// Use an explicit config file
        #[arg(long = "config", value_name = "PATH")]
        config_flag: Option<PathBuf>,

        /// Fail if top-level `#:schema` header is missing
        #[arg(long = "require-schema")]
        require_schema: bool,
    },
    /// Print effective resolved configuration
    Show {
        /// Optional path to config file
        #[arg(conflicts_with = "config_flag")]
        path: Option<PathBuf>,

        /// Use an explicit config file
        #[arg(long = "config", value_name = "PATH")]
        config_flag: Option<PathBuf>,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ConfigAction {
    Check {
        config_path: Option<PathBuf>,
        require_schema: bool,
    },
    Show {
        config_path: Option<PathBuf>,
    },
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ParsedAction {
    PrintAndExitOk(String),
    Check(CheckArgs),
    Baseline(BaselineArgs),
    Tune(TuneArgs),
    Hook(HookArgs),
    Init(InitArgs),
    Rules(RulesArgs),
    Config(ConfigAction),
}

pub(super) fn parse_args<I>(args: I) -> Result<ParsedAction, String>
where
    I: IntoIterator<Item = OsString>,
{
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(err) => match err.kind() {
            ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => {
                return Ok(ParsedAction::PrintAndExitOk(err.to_string()));
            }
            _ => return Err(err.to_string()),
        },
    };

    match cli.command {
        Command::Check(raw) => {
            let git_scope = if raw.changed {
                Some(GitScope::Changed)
            } else if raw.staged {
                Some(GitScope::Staged)
            } else {
                raw.base.map(GitScope::Base)
            };

            Ok(ParsedAction::Check(CheckArgs {
                paths: raw.paths,
                git_scope,
                stdin: raw.stdin,
                stdin_filename: raw.stdin_filename.unwrap_or_else(|| "stdin.md".to_string()),
                format: raw.format,
                fail_on: raw.fail_on.map(FailOn::from),
                stats: raw.stats,
                baseline_path: raw.baseline_path,
                no_baseline: raw.no_baseline,
                no_cache: raw.no_cache,
                config_path: raw.config_path,
                no_config: raw.no_config,
                respect_gitignore: raw.respect_gitignore,
                no_exclude: raw.no_exclude,
                no_ignore: raw.no_ignore,
                includes: raw.includes,
                excludes: raw.excludes,
                only_rules: raw.only_rules,
                ignore_rules: raw.ignore_rules,
            }))
        }
        Command::Baseline(b) => Ok(ParsedAction::Baseline(b)),
        Command::Tune(t) => Ok(ParsedAction::Tune(t)),
        Command::Hook(h) => Ok(ParsedAction::Hook(h)),
        Command::Init(i) => Ok(ParsedAction::Init(i)),
        Command::Rules(r) => Ok(ParsedAction::Rules(r)),
        Command::Config { action } => match action {
            RawConfigAction::Check {
                path,
                config_flag,
                require_schema,
            } => Ok(ParsedAction::Config(ConfigAction::Check {
                config_path: config_flag.or(path),
                require_schema,
            })),
            RawConfigAction::Show { path, config_flag } => {
                Ok(ParsedAction::Config(ConfigAction::Show {
                    config_path: config_flag.or(path),
                }))
            }
        },
    }
}

//! Command-line argument parsing, help text, and build-time version metadata.

use std::{ffi::OsString, path::PathBuf};

use lexopt::prelude::*;

use crate::{config::format_did_you_mean, files::GitScope, lint::RuleId};

pub(super) const VERSION: &str = match option_env!("SLOPLINT_VERSION") {
    Some(version) if !version.is_empty() => version,
    _ => env!("CARGO_PKG_VERSION"),
};

const COMMAND_NAMES: &[&str] = &["check", "hook", "init", "rules", "config"];

const HELP_TEXT: &str = "\
sloplint - Static linter for LLM expression quirks, jargon, and comment quality

USAGE:
    sloplint <COMMAND> [OPTIONS]

COMMANDS:
    check     Check docs and code comments (exit 1 on violations)
    hook      Run an AI agent lifecycle hook handler (e.g. `hook antigravity`)
    init      Generate starter `.sloplint.toml` and optional agent hook config
    rules     List built-in rules and defaults, or explain a single rule
    config    Validate (`check`) or inspect (`show`) effective configuration

OPTIONS:
    -h, --help       Print help
    -V, --version    Print version

EXIT CODES:
    0  Clean / succeeded
    1  Lint violations found (`check`)
    2  Invalid CLI arguments, config error, or I/O error

Run `sloplint <COMMAND> --help` for subcommand options.
";

const CHECK_HELP_TEXT: &str = "\
sloplint check - Check docs and code comments for LLM expression quirks

USAGE:
    sloplint check [OPTIONS] [PATHS...]

OPTIONS:
    --changed                   Only check Git modified/untracked files
    --staged                    Only check Git staged index content
    --base <REF>                Only check files changed relative to <REF> (plus untracked)
    --stdin                     Read content from stdin instead of files
    --stdin-filename <PATH>     Virtual filename for --stdin (default: stdin.md)
    --format <text|json|github> Output format (default: text)
    --config <PATH>             Use an explicit config file
    --no-config, --isolated     Ignore project and user config files; use built-in defaults
    --no-ignore                 Ignore `.gitignore` and config `exclude` globs
    --exclude <GLOB>            Exclude matching relative paths (repeatable)
    --rule <RULE_ID>            Run only specified rule(s) (repeatable)
    --ignore-rule <RULE_ID>     Disable specified rule(s) (repeatable)
    -h, --help                  Print help
";

const HOOK_HELP_TEXT: &str = "\
sloplint hook - Run an AI agent lifecycle hook handler

USAGE:
    sloplint hook antigravity [OPTIONS]

OPTIONS:
    --dry-run    Simulate a Stop event for the current directory without reading stdin (pretty-print JSON, trace to stderr)
    --stdin      Read Stop event JSON from stdin (default without --dry-run; combine with --dry-run to test custom payloads)
    -h, --help   Print help
";

const INIT_HELP_TEXT: &str = "\
sloplint init - Create starter `.sloplint.toml` and optional agent hook configuration

USAGE:
    sloplint init [OPTIONS]

OPTIONS:
    --force                  Overwrite existing `.sloplint.toml`
    --hook <antigravity>     Merge Stop hook entry into `.agents/hooks.json`
    -h, --help               Print help
";

const RULES_HELP_TEXT: &str = "\
sloplint rules - List built-in rules or inspect details for a single rule

USAGE:
    sloplint rules [RULE_ID]
";

const CONFIG_HELP_TEXT: &str = "\
sloplint config - Validate or inspect effective configuration

USAGE:
    sloplint config <check|show> [OPTIONS] [PATH]

OPTIONS:
    --config <PATH>      Use an explicit config file
    --require-schema     Fail `config check` if top-level `#:schema` header is missing
    -h, --help           Print help
";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OutputFormat {
    Text,
    Json,
    Github,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct CheckArgs {
    pub(super) paths: Vec<PathBuf>,
    pub(super) git_scope: Option<GitScope>,
    pub(super) stdin: bool,
    pub(super) stdin_filename: String,
    pub(super) format: OutputFormat,
    pub(super) config_path: Option<PathBuf>,
    pub(super) no_config: bool,
    pub(super) no_ignore: bool,
    pub(super) excludes: Vec<String>,
    pub(super) only_rules: Vec<RuleId>,
    pub(super) ignore_rules: Vec<RuleId>,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum HookHost {
    Antigravity,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct HookArgs {
    pub(super) host: HookHost,
    pub(super) dry_run: bool,
    pub(super) stdin: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct InitArgs {
    pub(super) force: bool,
    pub(super) hook: Option<HookHost>,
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
    Help(&'static str),
    Version,
    Check(CheckArgs),
    Hook(HookArgs),
    Init(InitArgs),
    Rules(Option<RuleId>),
    Config(ConfigAction),
}

pub(super) fn parse_args<I>(args: I) -> Result<ParsedAction, String>
where
    I: IntoIterator<Item = OsString>,
{
    let mut parser = lexopt::Parser::from_iter(args);
    let Some(first) = parser.next().map_err(|err| err.to_string())? else {
        return Ok(ParsedAction::Help(HELP_TEXT));
    };

    match first {
        Short('h') | Long("help") => Ok(ParsedAction::Help(HELP_TEXT)),
        Short('V') | Long("version") => Ok(ParsedAction::Version),
        Value(val) => match val.to_str() {
            Some("check") => parse_check_args(&mut parser),
            Some("hook") => parse_hook_args(&mut parser),
            Some("init") => parse_init_args(&mut parser),
            Some("rules") => parse_rules_args(&mut parser),
            Some("config") => parse_config_args(&mut parser),
            _ => {
                let raw = val.to_string_lossy();
                let hint = format_did_you_mean(&raw, COMMAND_NAMES);
                Err(format!(
                    "unknown command `{raw}`{hint} (expected `check`, `hook`, `init`, `rules`, or `config`)"
                ))
            }
        },
        _ => Err(first.unexpected().to_string()),
    }
}

fn parse_check_args(parser: &mut lexopt::Parser) -> Result<ParsedAction, String> {
    let mut paths = Vec::new();
    let mut git_scope: Option<GitScope> = None;
    let mut stdin = false;
    let mut stdin_filename = "stdin.md".to_string();
    let mut stdin_filename_set = false;
    let mut format = OutputFormat::Text;
    let mut config_path = None;
    let mut no_config = false;
    let mut no_ignore = false;
    let mut excludes = Vec::new();
    let mut only_rules = Vec::new();
    let mut ignore_rules = Vec::new();

    while let Some(arg) = parser.next().map_err(|err| err.to_string())? {
        match arg {
            Short('h') | Long("help") => return Ok(ParsedAction::Help(CHECK_HELP_TEXT)),
            Long("changed") => set_git_scope(&mut git_scope, GitScope::Changed)?,
            Long("staged") => set_git_scope(&mut git_scope, GitScope::Staged)?,
            Long("base") => {
                let value = next_string_value(parser, "--base")?;
                if value.is_empty() || value.starts_with('-') {
                    return Err(format!(
                        "invalid --base ref `{value}`: cannot be empty or start with `-`"
                    ));
                }
                set_git_scope(&mut git_scope, GitScope::Base(value))?;
            }
            Long("stdin") => stdin = true,
            Long("stdin-filename") => {
                stdin_filename = next_string_value(parser, "--stdin-filename")?;
                stdin_filename_set = true;
            }
            Long("format") => {
                let raw = next_string_value(parser, "--format")?;
                format = match raw.as_str() {
                    "text" => OutputFormat::Text,
                    "json" => OutputFormat::Json,
                    "github" => OutputFormat::Github,
                    _ => {
                        return Err(format!(
                            "invalid --format `{raw}` (expected text, json, or github)"
                        ));
                    }
                };
            }
            Long("config") => {
                config_path = Some(PathBuf::from(next_string_value(parser, "--config")?))
            }
            Long("no-config") | Long("isolated") => no_config = true,
            Long("no-ignore") => no_ignore = true,
            Long("exclude") => excludes.push(next_string_value(parser, "--exclude")?),
            Long("rule") => only_rules.push(parse_rule_flag(parser, "--rule")?),
            Long("ignore-rule") => ignore_rules.push(parse_rule_flag(parser, "--ignore-rule")?),
            Value(val) => paths.push(PathBuf::from(val)),
            _ => return Err(arg.unexpected().to_string()),
        }
    }

    if stdin_filename_set && !stdin {
        return Err("--stdin-filename requires --stdin".to_string());
    }
    if stdin && (!paths.is_empty() || git_scope.is_some()) {
        return Err(
            "--stdin cannot be combined with paths or --changed/--staged/--base".to_string(),
        );
    }
    if git_scope.is_some() && !paths.is_empty() {
        return Err("--changed/--staged/--base cannot be combined with explicit paths".to_string());
    }
    if no_config && config_path.is_some() {
        return Err("--no-config cannot be combined with --config".to_string());
    }

    Ok(ParsedAction::Check(CheckArgs {
        paths,
        git_scope,
        stdin,
        stdin_filename,
        format,
        config_path,
        no_config,
        no_ignore,
        excludes,
        only_rules,
        ignore_rules,
    }))
}

fn parse_hook_args(parser: &mut lexopt::Parser) -> Result<ParsedAction, String> {
    let mut host = None;
    let mut dry_run = false;
    let mut stdin = false;

    while let Some(arg) = parser.next().map_err(|err| err.to_string())? {
        match arg {
            Short('h') | Long("help") => return Ok(ParsedAction::Help(HOOK_HELP_TEXT)),
            Long("dry-run") => dry_run = true,
            Long("stdin") => stdin = true,
            Value(val) if host.is_none() => {
                host = Some(parse_hook_host(&val.to_string_lossy())?);
            }
            _ => return Err(arg.unexpected().to_string()),
        }
    }

    let Some(host) = host else {
        return Err("missing hook host (expected `antigravity`)".to_string());
    };
    Ok(ParsedAction::Hook(HookArgs {
        host,
        dry_run,
        stdin,
    }))
}

fn parse_init_args(parser: &mut lexopt::Parser) -> Result<ParsedAction, String> {
    let mut force = false;
    let mut hook = None;

    while let Some(arg) = parser.next().map_err(|err| err.to_string())? {
        match arg {
            Short('h') | Long("help") => return Ok(ParsedAction::Help(INIT_HELP_TEXT)),
            Long("force") => force = true,
            Long("hook") => {
                let raw = next_string_value(parser, "--hook")?;
                hook = Some(parse_hook_host(&raw)?);
            }
            _ => return Err(arg.unexpected().to_string()),
        }
    }

    Ok(ParsedAction::Init(InitArgs { force, hook }))
}

fn parse_rules_args(parser: &mut lexopt::Parser) -> Result<ParsedAction, String> {
    let mut rule = None;

    while let Some(arg) = parser.next().map_err(|err| err.to_string())? {
        match arg {
            Short('h') | Long("help") => return Ok(ParsedAction::Help(RULES_HELP_TEXT)),
            Value(val) if rule.is_none() => {
                let raw = val.to_string_lossy();
                rule = Some(RuleId::parse(&raw).ok_or_else(|| {
                    let hint = format_did_you_mean(&raw, RuleId::ALL_NAMES);
                    format!("unknown rule `{raw}`{hint} (run `sloplint rules` to list all rules)")
                })?);
            }
            _ => return Err(arg.unexpected().to_string()),
        }
    }

    Ok(ParsedAction::Rules(rule))
}

fn parse_config_args(parser: &mut lexopt::Parser) -> Result<ParsedAction, String> {
    let Some(first) = parser.next().map_err(|err| err.to_string())? else {
        return Ok(ParsedAction::Help(CONFIG_HELP_TEXT));
    };

    let sub = match first {
        Short('h') | Long("help") => return Ok(ParsedAction::Help(CONFIG_HELP_TEXT)),
        Value(val) => val.to_string_lossy().into_owned(),
        _ => return Err(first.unexpected().to_string()),
    };

    let mut config_path = None;
    let mut require_schema = false;

    while let Some(arg) = parser.next().map_err(|err| err.to_string())? {
        match arg {
            Short('h') | Long("help") => return Ok(ParsedAction::Help(CONFIG_HELP_TEXT)),
            Long("config") => {
                config_path = Some(PathBuf::from(next_string_value(parser, "--config")?))
            }
            Long("require-schema") => require_schema = true,
            Value(val) if config_path.is_none() => config_path = Some(PathBuf::from(val)),
            _ => return Err(arg.unexpected().to_string()),
        }
    }

    match sub.as_str() {
        "check" => Ok(ParsedAction::Config(ConfigAction::Check {
            config_path,
            require_schema,
        })),
        "show" => {
            if require_schema {
                return Err("--require-schema is only supported by `config check`".to_string());
            }
            Ok(ParsedAction::Config(ConfigAction::Show { config_path }))
        }
        _ => {
            let hint = format_did_you_mean(&sub, &["check", "show"]);
            Err(format!(
                "unknown config action `{sub}`{hint} (expected `check` or `show`)"
            ))
        }
    }
}

fn parse_hook_host(raw: &str) -> Result<HookHost, String> {
    match raw {
        "antigravity" => Ok(HookHost::Antigravity),
        _ => {
            let hint = format_did_you_mean(raw, &["antigravity"]);
            Err(format!(
                "unsupported hook host `{raw}`{hint} (expected `antigravity`)"
            ))
        }
    }
}

fn set_git_scope(slot: &mut Option<GitScope>, next: GitScope) -> Result<(), String> {
    if slot.is_some() {
        return Err(
            "cannot combine multiple Git scope flags (--changed, --staged, --base)".to_string(),
        );
    }
    *slot = Some(next);
    Ok(())
}

fn next_string_value(parser: &mut lexopt::Parser, flag: &str) -> Result<String, String> {
    parser
        .value()
        .map_err(|err| format!("missing value for {flag}: {err}"))?
        .string()
        .map_err(|err| format!("invalid UTF-8 value for {flag}: {err}"))
}

fn parse_rule_flag(parser: &mut lexopt::Parser, flag: &str) -> Result<RuleId, String> {
    let raw = next_string_value(parser, flag)?;
    RuleId::parse(&raw).ok_or_else(|| {
        let hint = format_did_you_mean(&raw, RuleId::ALL_NAMES);
        format!("unknown rule `{raw}` in {flag}{hint} (run `sloplint rules` to list valid IDs)")
    })
}

//! Subcommand execution and output formatting (`text`, `json`, `github`).

use std::{
    collections::BTreeSet,
    ffi::OsString,
    io::{Read, Write},
    path::Path,
};

use crate::{
    config::{DEFAULT_CONFIG_FILE, find_project_config_upward, load_config},
    files::{
        BatchOutcome, FileDiagnostic, MAX_FILE_BYTES, PerFileRuleMatchers, canonicalize_dir,
        canonicalize_parent, classify_path, clean_lexical_path, collect_git_files, collect_targets,
        compile_plan, filter_git_paths, lint_file_batch, normalize_display_path,
    },
    json::JsonValue,
    lint::{FileKind, RuleId, all_rules},
};

use super::{
    args::{CheckArgs, ConfigAction, OutputFormat, ParsedAction, VERSION, parse_args},
    hook::run_hook,
    init::run_init,
};

pub const EXIT_OK: u8 = 0;
pub const EXIT_VIOLATIONS: u8 = 1;
pub const EXIT_ERROR: u8 = 2;

pub fn run<I, R, W, E>(args: I, cwd: &Path, stdin: R, mut stdout: W, mut stderr: E) -> u8
where
    I: IntoIterator<Item = OsString>,
    R: Read,
    W: Write,
    E: Write,
{
    let action = match parse_args(args) {
        Ok(action) => action,
        Err(err) => {
            let _ = writeln!(stderr, "error: {err}");
            let _ = writeln!(stderr, "Run `sloplint --help` for usage.");
            return EXIT_ERROR;
        }
    };

    match action {
        ParsedAction::Help(text) => {
            let _ = write!(stdout, "{text}");
            EXIT_OK
        }
        ParsedAction::Version => {
            let _ = writeln!(stdout, "sloplint {VERSION}");
            EXIT_OK
        }
        ParsedAction::Check(check_args) => run_check(&check_args, cwd, stdin, stdout, stderr),
        ParsedAction::Hook(hook_args) => run_hook(&hook_args, cwd, stdin, stdout, stderr),
        ParsedAction::Init(init_args) => match run_init(&init_args, cwd, stdout, stderr) {
            Ok(()) => EXIT_OK,
            Err(code) => code,
        },
        ParsedAction::Rules(rule_opt) => {
            run_rules(rule_opt, stdout);
            EXIT_OK
        }
        ParsedAction::Config(config_action) => run_config(&config_action, cwd, stdout, stderr),
    }
}

fn run_check<R: Read, W: Write, E: Write>(
    args: &CheckArgs,
    cwd: &Path,
    stdin: R,
    mut stdout: W,
    mut stderr: E,
) -> u8 {
    let mut loaded = match load_config(cwd, args.config_path.as_deref(), args.no_config) {
        Ok(loaded) => loaded,
        Err(err) => {
            let _ = writeln!(stderr, "error: {err}");
            return EXIT_ERROR;
        }
    };

    loaded
        .config
        .apply_rule_filters(&args.only_rules, &args.ignore_rules);

    let mut excludes = loaded.config.exclude.clone();
    excludes.extend(args.excludes.iter().cloned());

    let (outcome, skipped_by_filters) = if args.stdin {
        let mut raw_bytes = Vec::new();
        if let Err(err) = stdin.take(MAX_FILE_BYTES + 1).read_to_end(&mut raw_bytes) {
            let _ = writeln!(stderr, "error: failed to read stdin: {err}");
            return EXIT_ERROR;
        }
        if raw_bytes.len() as u64 > MAX_FILE_BYTES {
            let _ = writeln!(
                stderr,
                "error: stdin exceeds maximum supported size ({} MiB)",
                MAX_FILE_BYTES / (1024 * 1024)
            );
            return EXIT_ERROR;
        }
        let buf = match String::from_utf8(raw_bytes) {
            Ok(text) => text,
            Err(err) => {
                let _ = writeln!(stderr, "error: stdin is not valid UTF-8: {err}");
                return EXIT_ERROR;
            }
        };

        let virtual_path = Path::new(&args.stdin_filename);
        let virtual_full = if virtual_path.is_absolute() {
            canonicalize_parent(virtual_path)
        } else {
            clean_lexical_path(canonicalize_dir(cwd).join(virtual_path))
        };
        let kind = classify_path(&virtual_full).unwrap_or(FileKind::Markdown);
        let matchers = match PerFileRuleMatchers::compile(&loaded.project_root, &loaded.config) {
            Ok(m) => m,
            Err(err) => {
                let _ = writeln!(stderr, "error: {err}");
                return EXIT_ERROR;
            }
        };
        let overrides = matchers.overrides_for(&virtual_full, &loaded.config);
        let plan = compile_plan(&loaded.config);
        let findings = plan.lint_text(&buf, kind, &overrides);
        (
            BatchOutcome {
                checked_files: 1,
                diagnostics: findings
                    .into_iter()
                    .map(|diagnostic| FileDiagnostic {
                        path: args.stdin_filename.clone(),
                        diagnostic,
                    })
                    .collect(),
            },
            0,
        )
    } else if let Some(ref scope) = args.git_scope {
        let git_files = match collect_git_files(cwd, scope) {
            Ok(files) => files,
            Err(err) => {
                let _ = writeln!(stderr, "error: {err}");
                return EXIT_ERROR;
            }
        };
        let discovery = match filter_git_paths(
            cwd,
            &loaded.project_root,
            &git_files,
            &loaded.config.include,
            &excludes,
            args.no_ignore,
        ) {
            Ok(d) => d,
            Err(err) => {
                let _ = writeln!(stderr, "error: {err}");
                return EXIT_ERROR;
            }
        };
        match lint_file_batch(
            cwd,
            &loaded.project_root,
            &discovery.targets,
            &loaded.config,
        ) {
            Ok(outcome) => (outcome, discovery.skipped_by_filters),
            Err(err) => {
                let _ = writeln!(stderr, "error: {err}");
                return EXIT_ERROR;
            }
        }
    } else {
        let discovery = match collect_targets(
            cwd,
            &loaded.project_root,
            &args.paths,
            &loaded.config.include,
            &excludes,
            args.no_ignore,
        ) {
            Ok(d) => d,
            Err(err) => {
                let _ = writeln!(stderr, "error: {err}");
                return EXIT_ERROR;
            }
        };
        match lint_file_batch(
            cwd,
            &loaded.project_root,
            &discovery.targets,
            &loaded.config,
        ) {
            Ok(outcome) => (outcome, discovery.skipped_by_filters),
            Err(err) => {
                let _ = writeln!(stderr, "error: {err}");
                return EXIT_ERROR;
            }
        }
    };

    emit_diagnostics(&outcome, skipped_by_filters, args.format, &mut stdout);
    if outcome.diagnostics.is_empty() {
        EXIT_OK
    } else {
        EXIT_VIOLATIONS
    }
}

fn emit_diagnostics<W: Write>(
    outcome: &BatchOutcome,
    skipped_by_filters: usize,
    format: OutputFormat,
    stdout: &mut W,
) {
    match format {
        OutputFormat::Text => {
            for item in &outcome.diagnostics {
                let _ = writeln!(
                    stdout,
                    "{}:{}:{} [{}] {}",
                    item.path,
                    item.diagnostic.line,
                    item.diagnostic.col,
                    item.diagnostic.rule,
                    item.diagnostic.message
                );
            }
            if outcome.diagnostics.is_empty() {
                if outcome.checked_files == 0 && skipped_by_filters > 0 {
                    let _ = writeln!(
                        stdout,
                        "sloplint: 0 file(s) checked ({skipped_by_filters} file(s) skipped by include/exclude filters)"
                    );
                } else {
                    let _ = writeln!(
                        stdout,
                        "sloplint: {} file(s) checked, 0 issues",
                        outcome.checked_files
                    );
                }
            } else {
                let _ = writeln!(
                    stdout,
                    "\nsloplint: found {} issue(s) across {} checked file(s)",
                    outcome.diagnostics.len(),
                    outcome.checked_files
                );
                let triggered_rules: BTreeSet<RuleId> = outcome
                    .diagnostics
                    .iter()
                    .map(|d| d.diagnostic.rule)
                    .collect();
                for rule in triggered_rules {
                    let _ = writeln!(stdout, "hint: {}", rule.false_positive_hint());
                }
            }
        }
        OutputFormat::Json => {
            let diagnostics_json: Vec<JsonValue> = outcome
                .diagnostics
                .iter()
                .map(|item| {
                    JsonValue::Object(vec![
                        ("path".to_string(), JsonValue::String(item.path.clone())),
                        (
                            "line".to_string(),
                            JsonValue::Number(item.diagnostic.line.to_string()),
                        ),
                        (
                            "col".to_string(),
                            JsonValue::Number(item.diagnostic.col.to_string()),
                        ),
                        (
                            "rule".to_string(),
                            JsonValue::String(item.diagnostic.rule.as_str().to_string()),
                        ),
                        (
                            "message".to_string(),
                            JsonValue::String(item.diagnostic.message.clone()),
                        ),
                        (
                            "snippet".to_string(),
                            JsonValue::String(item.diagnostic.snippet.clone()),
                        ),
                    ])
                })
                .collect();
            let root = JsonValue::Object(vec![
                (
                    "checkedFiles".to_string(),
                    JsonValue::Number(outcome.checked_files.to_string()),
                ),
                (
                    "issueCount".to_string(),
                    JsonValue::Number(outcome.diagnostics.len().to_string()),
                ),
                ("issues".to_string(), JsonValue::Array(diagnostics_json)),
            ]);
            let _ = write!(stdout, "{}", root.to_pretty_string());
        }
        OutputFormat::Github => {
            for item in &outcome.diagnostics {
                let file = escape_github_property(&item.path);
                let msg = escape_github_data(&item.diagnostic.message);
                let _ = writeln!(
                    stdout,
                    "::error file={},line={},col={},title=sloplint({})::{}",
                    file, item.diagnostic.line, item.diagnostic.col, item.diagnostic.rule, msg
                );
            }
        }
    }
}

fn escape_github_property(raw: &str) -> String {
    raw.replace('%', "%25")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
        .replace(':', "%3A")
        .replace(',', "%2C")
}

fn escape_github_data(raw: &str) -> String {
    raw.replace('%', "%25")
        .replace('\r', "%0D")
        .replace('\n', "%0A")
}

fn run_rules<W: Write>(rule_opt: Option<RuleId>, mut stdout: W) {
    if let Some(target_id) = rule_opt {
        if let Some(info) = all_rules().iter().find(|r| r.id == target_id) {
            let _ = writeln!(stdout, "Rule:    {}", info.id);
            let _ = writeln!(
                stdout,
                "Default: {}",
                if info.default_enabled {
                    "enabled"
                } else {
                    "disabled"
                }
            );
            let _ = writeln!(stdout, "Summary: {}", info.summary);
            let _ = writeln!(stdout, "Avoid:   {}", info.example_bad);
            let _ = writeln!(stdout, "Prefer:  {}", info.example_good);
            let _ = writeln!(stdout, "Ignore:  {}", info.ignore_hint);
            let _ = writeln!(stdout, "Config:  {}", info.config_keys.join(", "));
        }
        return;
    }

    let _ = writeln!(stdout, "Built-in rules:");
    for info in all_rules() {
        let status = if info.default_enabled { "on " } else { "off" };
        let _ = writeln!(
            stdout,
            "  [{status}] {:<20} {}",
            info.id.as_str(),
            info.summary
        );
    }
    let _ = writeln!(
        stdout,
        "\nNote: `banned-terms` ships with no default terms; configure `banned-terms.terms-files` (schema/terms.schema.json), `banned-terms.words`, or `[banned-terms.terms]`."
    );
    let _ = writeln!(
        stdout,
        "\nRun `sloplint rules <RULE_ID>` for examples and config keys."
    );
}

fn run_config<W: Write, E: Write>(
    action: &ConfigAction,
    cwd: &Path,
    mut stdout: W,
    mut stderr: E,
) -> u8 {
    match action {
        ConfigAction::Check {
            config_path,
            require_schema,
        } => {
            let target = config_path
                .clone()
                .or_else(|| find_project_config_upward(cwd))
                .unwrap_or_else(|| cwd.join(DEFAULT_CONFIG_FILE));
            let loaded = match load_config(cwd, Some(&target), false) {
                Ok(loaded) => loaded,
                Err(err) => {
                    let _ = writeln!(stderr, "error: {err}");
                    return EXIT_ERROR;
                }
            };
            if *require_schema && !loaded.has_schema_header {
                let _ = writeln!(
                    stderr,
                    "error: `{}` is missing top-level `#:schema` declaration",
                    target.display()
                );
                return EXIT_ERROR;
            }
            let display = normalize_display_path(cwd, loaded.path.as_deref().unwrap_or(&target));
            let _ = writeln!(stdout, "sloplint config: `{display}` verified");
            EXIT_OK
        }
        ConfigAction::Show { config_path } => {
            let loaded = match load_config(cwd, config_path.as_deref(), false) {
                Ok(loaded) => loaded,
                Err(err) => {
                    let _ = writeln!(stderr, "error: {err}");
                    return EXIT_ERROR;
                }
            };
            let source = match loaded.path.as_deref() {
                Some(path) if loaded.is_user_fallback => {
                    format!("{} (user fallback)", path.display())
                }
                Some(path) => normalize_display_path(cwd, path),
                None => "(built-in defaults)".to_string(),
            };
            let targets = collect_targets(
                cwd,
                &loaded.project_root,
                &[],
                &loaded.config.include,
                &loaded.config.exclude,
                false,
            )
            .map(|d| d.targets.len())
            .unwrap_or(0);
            let cfg = &loaded.config;
            let _ = writeln!(stdout, "config source:           {source}");
            let _ = writeln!(stdout, "matched workspace files: {targets}");
            let _ = writeln!(stdout, "include:                 {:?}", cfg.include);
            let _ = writeln!(stdout, "exclude:                 {:?}", cfg.exclude);
            let _ = writeln!(
                stdout,
                "skip-archived-decisions: {}",
                cfg.skip_archived_decisions
            );
            let _ = writeln!(
                stdout,
                "rules:                   zh-slash={}, zh-slash-mixed={}, banned-terms={}, list-semicolons={} (max={}), forbid-cjk-comments={}",
                cfg.rules.zh_slash,
                cfg.rules.zh_slash_mixed,
                cfg.rules.banned_terms,
                cfg.rules.list_semicolons,
                cfg.list_semicolons.max,
                cfg.rules.forbid_cjk_comments
            );
            let _ = writeln!(stdout, "zh-slash.allow:          {:?}", cfg.zh_slash.allow);
            let _ = writeln!(
                stdout,
                "banned-terms:            terms-files={:?}, words={}, mapped={}, allow-terms={:?}, allow-phrases={}, active={}",
                cfg.banned_terms.terms_files,
                cfg.banned_terms.words.len(),
                cfg.banned_terms.terms.len(),
                cfg.banned_terms.allow_terms,
                cfg.resolved_allow_phrases.len(),
                cfg.resolved_banned_terms.len()
            );
            let _ = writeln!(
                stdout,
                "forbid-cjk-comments:     paths={:?}",
                cfg.forbid_cjk_comments.paths
            );
            let _ = writeln!(
                stdout,
                "per-file-ignores:        {} pattern(s)",
                cfg.per_file_ignores.len()
            );
            EXIT_OK
        }
    }
}

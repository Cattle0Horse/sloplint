//! Subcommand execution (`check`, `baseline`, `tune`, `hook`, `init`, `rules`, `config`)
//! and output formatting (`text`, `json`, `github`).

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    io::{Read, Write},
    path::Path,
};

use serde::Serialize;

use crate::{
    config::{
        Config, DEFAULT_BASELINE_FILE, DEFAULT_CONFIG_FILE, find_project_config_upward, load_config,
    },
    files::{
        BatchOutcome, CacheRunConfig, FileDiagnostic, FileSuppression, IgnorePolicy,
        MAX_FILE_BYTES, PerFileRuleMatchers,
        baseline::{
            BaselineSummary, apply_configured_baseline, build_baseline, load_baseline,
            prune_baseline, resolve_baseline_path, write_baseline_atomic,
        },
        canonicalize_dir, canonicalize_parent, classify_path, clean_lexical_path,
        collect_git_files, collect_targets, compile_plan, filter_git_paths, lint_targets_cached,
        normalize_display_path,
    },
    lint::{BuiltinRule, Diagnostic, FileKind, Severity, all_rules, cluster::cluster_rule_hits},
};

use super::{
    args::{
        BaselineArgs, CheckArgs, ConfigAction, OutputFormat, ParsedAction, RulesArgs, VERSION,
        parse_args,
    },
    hook::run_hook,
    init::run_init,
    tune::run_tune,
};

pub const EXIT_OK: u8 = 0;
pub const EXIT_VIOLATIONS: u8 = 1;
pub const EXIT_ERROR: u8 = 2;

pub fn run<I, R, W, E>(
    args: I,
    cwd: &Path,
    stdin: R,
    stdin_is_terminal: bool,
    mut stdout: W,
    mut stderr: E,
) -> u8
where
    I: IntoIterator<Item = OsString>,
    R: Read,
    W: Write,
    E: Write,
{
    let action = match parse_args(args) {
        Ok(action) => action,
        Err(err) => {
            let _ = write!(stderr, "{err}");
            if !err.ends_with('\n') {
                let _ = writeln!(stderr);
            }
            return EXIT_ERROR;
        }
    };

    match action {
        ParsedAction::PrintAndExitOk(text) => {
            let _ = write!(stdout, "{text}");
            EXIT_OK
        }
        ParsedAction::Check(check_args) => run_check(&check_args, cwd, stdin, stdout, stderr),
        ParsedAction::Baseline(base_args) => run_baseline(&base_args, cwd, stdout, stderr),
        ParsedAction::Tune(tune_args) => {
            run_tune(&tune_args, cwd, stdin, stdin_is_terminal, stdout, stderr)
        }
        ParsedAction::Hook(hook_args) => {
            run_hook(&hook_args, cwd, stdin, stdin_is_terminal, stdout, stderr)
        }
        ParsedAction::Init(init_args) => run_init(&init_args, cwd, stdout, stderr),
        ParsedAction::Rules(rules_args) => run_rules(&rules_args, cwd, stdout, stderr),
        ParsedAction::Config(config_action) => run_config(&config_action, cwd, stdout, stderr),
    }
}

struct SuppressionHotspot {
    rule: String,
    count: usize,
    samples: Vec<(String, usize, Option<String>)>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct JsonIssue<'a> {
    path: &'a str,
    line: usize,
    col: usize,
    severity: Severity,
    rule: &'a str,
    message: &'a str,
    snippet: &'a str,
}

#[derive(Serialize)]
struct JsonHotspot<'a> {
    rule: &'a str,
    count: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct JsonReport<'a> {
    checked_files: usize,
    cached_files: usize,
    issue_count: usize,
    error_count: usize,
    warn_count: usize,
    suppressed_by_baseline: usize,
    stale_baseline: usize,
    issues: Vec<JsonIssue<'a>>,
    suppression_hotspots: Vec<JsonHotspot<'a>>,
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

    if let Err(err) = loaded
        .config
        .apply_rule_filters(&args.only_rules, &args.ignore_rules)
    {
        let _ = writeln!(stderr, "error: {err}");
        return EXIT_ERROR;
    }

    let includes = if args.includes.is_empty() {
        &loaded.config.include
    } else {
        &args.includes
    };
    let mut excludes = loaded.config.exclude.clone();
    excludes.extend(args.excludes.iter().cloned());
    let ignore_policy = IgnorePolicy {
        respect_gitignore: if args.no_ignore {
            false
        } else {
            args.respect_gitignore
                .unwrap_or(loaded.config.respect_gitignore)
        },
        use_excludes: !args.no_ignore && !args.no_exclude,
    };

    let cache_cfg = CacheRunConfig {
        enabled: !args.no_cache,
        binary_version: VERSION,
        only_rules: &args.only_rules,
        ignore_rules: &args.ignore_rules,
    };

    let is_partial_scope = args.stdin || args.git_scope.is_some() || !args.paths.is_empty();

    let (mut outcome, skipped_by_filters) = if args.stdin {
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
        let report = plan.lint_report(&buf, kind, &overrides);
        let repo_rel = normalize_display_path(&loaded.project_root, &virtual_full);
        (
            BatchOutcome {
                checked_files: 1,
                cached_files: 0,
                checked_repo_paths: [repo_rel.clone()].into_iter().collect(),
                diagnostics: report
                    .diagnostics
                    .into_iter()
                    .map(|diagnostic| FileDiagnostic {
                        path: args.stdin_filename.clone(),
                        repo_rel: repo_rel.clone(),
                        diagnostic,
                    })
                    .collect(),
                suppressions: report
                    .suppressions
                    .into_iter()
                    .map(|record| FileSuppression {
                        path: args.stdin_filename.clone(),
                        record,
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
            includes,
            &excludes,
            ignore_policy,
        ) {
            Ok(d) => d,
            Err(err) => {
                let _ = writeln!(stderr, "error: {err}");
                return EXIT_ERROR;
            }
        };
        match lint_targets_cached(cwd, &loaded, &discovery.targets, &cache_cfg) {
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
            includes,
            &excludes,
            ignore_policy,
        ) {
            Ok(d) => d,
            Err(err) => {
                let _ = writeln!(stderr, "error: {err}");
                return EXIT_ERROR;
            }
        };
        match lint_targets_cached(cwd, &loaded, &discovery.targets, &cache_cfg) {
            Ok(outcome) => (outcome, discovery.skipped_by_filters),
            Err(err) => {
                let _ = writeln!(stderr, "error: {err}");
                return EXIT_ERROR;
            }
        }
    };

    let baseline_summary = if !args.no_baseline && !args.stdin {
        let scope_filter = is_partial_scope.then_some(&outcome.checked_repo_paths);
        match apply_configured_baseline(
            &loaded.project_root,
            args.baseline_path.as_deref(),
            loaded.config.baseline.as_deref(),
            outcome.diagnostics,
            scope_filter,
        ) {
            Ok(filtered) => {
                outcome.diagnostics = filtered.active;
                filtered.summary
            }
            Err(err) => {
                let _ = writeln!(stderr, "error: {err}");
                return EXIT_ERROR;
            }
        }
    } else {
        None
    };

    let hotspots = compute_hotspots(
        &outcome.suppressions,
        loaded.config.suppressions.hotspot_threshold,
    );
    let effective_fail_on = args.fail_on.unwrap_or(loaded.config.fail_on);

    emit_diagnostics(
        &CheckReportView {
            outcome: &outcome,
            skipped_by_filters,
            baseline_summary: baseline_summary.as_ref(),
            hotspots: &hotspots,
            format: args.format,
            show_stats: args.stats,
            config: &loaded.config,
        },
        &mut stdout,
    );

    let failed = outcome
        .diagnostics
        .iter()
        .any(|item| effective_fail_on.triggers(item.diagnostic.severity));
    if failed { EXIT_VIOLATIONS } else { EXIT_OK }
}

fn run_baseline<W: Write, E: Write>(
    args: &BaselineArgs,
    cwd: &Path,
    mut stdout: W,
    mut stderr: E,
) -> u8 {
    let loaded = match load_config(cwd, args.config_path.as_deref(), args.no_config) {
        Ok(loaded) => loaded,
        Err(err) => {
            let _ = writeln!(stderr, "error: {err}");
            return EXIT_ERROR;
        }
    };

    let raw_baseline = args
        .baseline_path
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned())
        .or_else(|| loaded.config.baseline.clone())
        .unwrap_or_else(|| DEFAULT_BASELINE_FILE.to_string());

    let baseline_path = match resolve_baseline_path(&loaded.project_root, &raw_baseline) {
        Ok(p) => p,
        Err(err) => {
            let _ = writeln!(stderr, "error: {err}");
            return EXIT_ERROR;
        }
    };

    let discovery = match collect_targets(
        &loaded.project_root,
        &loaded.project_root,
        &[],
        &loaded.config.include,
        &loaded.config.exclude,
        IgnorePolicy {
            respect_gitignore: loaded.config.respect_gitignore,
            use_excludes: true,
        },
    ) {
        Ok(d) => d,
        Err(err) => {
            let _ = writeln!(stderr, "error: {err}");
            return EXIT_ERROR;
        }
    };

    let outcome = match lint_targets_cached(
        cwd,
        &loaded,
        &discovery.targets,
        &CacheRunConfig {
            enabled: true,
            binary_version: VERSION,
            only_rules: &[],
            ignore_rules: &[],
        },
    ) {
        Ok(out) => out,
        Err(err) => {
            let _ = writeln!(stderr, "error: {err}");
            return EXIT_ERROR;
        }
    };

    let display = normalize_display_path(cwd, &baseline_path);

    if args.prune {
        if !baseline_path.exists() {
            let _ = writeln!(
                stderr,
                "error: cannot prune missing baseline `{display}` (run `sloplint baseline` first)"
            );
            return EXIT_ERROR;
        }
        let existing = match load_baseline(&baseline_path) {
            Ok(b) => b,
            Err(err) => {
                let _ = writeln!(stderr, "error: {err}");
                return EXIT_ERROR;
            }
        };
        let before_total: usize = existing.entries.iter().map(|e| e.count).sum();
        let pruned = prune_baseline(&outcome.diagnostics, &existing);
        let after_total: usize = pruned.entries.iter().map(|e| e.count).sum();
        if let Err(err) = write_baseline_atomic(&baseline_path, &pruned) {
            let _ = writeln!(stderr, "error: {err}");
            return EXIT_ERROR;
        }
        let removed = before_total.saturating_sub(after_total);
        let _ = writeln!(
            stdout,
            "sloplint baseline: pruned {removed} resolved issue(s) from `{display}` ({after_total} remaining)"
        );
        return EXIT_OK;
    }

    let baseline = build_baseline(&outcome.diagnostics);
    let total_recorded: usize = baseline.entries.iter().map(|e| e.count).sum();
    if let Err(err) = write_baseline_atomic(&baseline_path, &baseline) {
        let _ = writeln!(stderr, "error: {err}");
        return EXIT_ERROR;
    }
    let _ = writeln!(
        stdout,
        "sloplint baseline: wrote `{display}` ({total_recorded} issue(s) across {} unique entry/entries, {} checked file(s))",
        baseline.entries.len(),
        outcome.checked_files
    );
    if loaded.config.baseline.is_none() {
        let _ = writeln!(
            stdout,
            "hint: set `baseline = \"{raw_baseline}\"` in `.sloplint.toml` to enable automatic baseline filtering"
        );
    }
    EXIT_OK
}

fn compute_hotspots(suppressions: &[FileSuppression], threshold: usize) -> Vec<SuppressionHotspot> {
    if threshold == 0 {
        return Vec::new();
    }
    let mut by_rule: BTreeMap<String, Vec<(String, usize, Option<String>)>> = BTreeMap::new();
    for sup in suppressions {
        if sup.record.matched_count == 0 {
            continue;
        }
        if sup.record.rules.is_empty() {
            by_rule.entry("*".to_string()).or_default().push((
                sup.path.clone(),
                sup.record.line,
                sup.record.reason.clone(),
            ));
        } else {
            for rule in &sup.record.rules {
                by_rule.entry(rule.clone()).or_default().push((
                    sup.path.clone(),
                    sup.record.line,
                    sup.record.reason.clone(),
                ));
            }
        }
    }

    let mut hotspots: Vec<SuppressionHotspot> = by_rule
        .into_iter()
        .filter(|(_, items)| items.len() >= threshold)
        .map(|(rule, samples)| SuppressionHotspot {
            count: samples.len(),
            rule,
            samples,
        })
        .collect();
    hotspots.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.rule.cmp(&b.rule)));
    hotspots
}

struct CheckReportView<'a> {
    outcome: &'a BatchOutcome,
    skipped_by_filters: usize,
    baseline_summary: Option<&'a BaselineSummary>,
    hotspots: &'a [SuppressionHotspot],
    format: OutputFormat,
    show_stats: bool,
    config: &'a Config,
}

fn emit_diagnostics<W: Write>(view: &CheckReportView<'_>, stdout: &mut W) {
    let outcome = view.outcome;
    let skipped_by_filters = view.skipped_by_filters;
    let baseline_summary = view.baseline_summary;
    let hotspots = view.hotspots;
    let format = view.format;
    let show_stats = view.show_stats;
    let config = view.config;
    let error_count = outcome
        .diagnostics
        .iter()
        .filter(|d| d.diagnostic.severity == Severity::Error)
        .count();
    let warn_count = outcome
        .diagnostics
        .iter()
        .filter(|d| d.diagnostic.severity == Severity::Warn)
        .count();

    match format {
        OutputFormat::Text => {
            if !show_stats {
                for item in &outcome.diagnostics {
                    let _ = writeln!(
                        stdout,
                        "{}:{}:{} [{}] [{}] {}",
                        item.path,
                        item.diagnostic.line,
                        item.diagnostic.col,
                        item.diagnostic.severity,
                        item.diagnostic.rule,
                        item.diagnostic.message
                    );
                }
            } else {
                emit_stats_report(&outcome.diagnostics, stdout);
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
                    "\nsloplint: found {} issue(s) ({error_count} error(s), {warn_count} warning(s)) across {} checked file(s)",
                    outcome.diagnostics.len(),
                    outcome.checked_files
                );
                let triggered_rules: BTreeSet<&str> = outcome
                    .diagnostics
                    .iter()
                    .map(|d| d.diagnostic.rule.as_str())
                    .collect();
                for rule_id in triggered_rules {
                    if let Some(hint) = config.effective_human_hint(rule_id) {
                        let _ = writeln!(stdout, "hint: {hint}");
                    }
                }
            }

            if let Some(bs) = baseline_summary
                && (bs.suppressed > 0 || bs.stale > 0)
            {
                let stale_note = if bs.stale > 0 {
                    format!(
                        ", {} stale (run `sloplint baseline --prune` to clean)",
                        bs.stale
                    )
                } else {
                    String::new()
                };
                let _ = writeln!(stdout, "baseline: {} suppressed{stale_note}", bs.suppressed);
            }

            if !hotspots.is_empty() {
                let _ = writeln!(
                    stdout,
                    "\nsuppression hotspots (rules frequently ignored inline):"
                );
                for hs in hotspots {
                    let _ = writeln!(
                        stdout,
                        "  [{}] suppressed inline {} time(s) — consider tightening rule or adding `[override.{}]`",
                        hs.rule, hs.count, hs.rule
                    );
                    for (path, line, reason) in hs.samples.iter().take(3) {
                        let reason_str = reason.as_deref().unwrap_or("(no reason)");
                        let _ = writeln!(stdout, "    {path}:{line}  reason: {reason_str}");
                    }
                }
            }
        }
        OutputFormat::Json => {
            let report = JsonReport {
                checked_files: outcome.checked_files,
                cached_files: outcome.cached_files,
                issue_count: outcome.diagnostics.len(),
                error_count,
                warn_count,
                suppressed_by_baseline: baseline_summary.map_or(0, |b| b.suppressed),
                stale_baseline: baseline_summary.map_or(0, |b| b.stale),
                issues: outcome
                    .diagnostics
                    .iter()
                    .map(|item| JsonIssue {
                        path: &item.path,
                        line: item.diagnostic.line,
                        col: item.diagnostic.col,
                        severity: item.diagnostic.severity,
                        rule: &item.diagnostic.rule,
                        message: &item.diagnostic.message,
                        snippet: &item.diagnostic.snippet,
                    })
                    .collect(),
                suppression_hotspots: hotspots
                    .iter()
                    .map(|hs| JsonHotspot {
                        rule: &hs.rule,
                        count: hs.count,
                    })
                    .collect(),
            };
            if let Ok(pretty) = serde_json::to_string_pretty(&report) {
                let _ = writeln!(stdout, "{pretty}");
            }
        }
        OutputFormat::Github => {
            for item in &outcome.diagnostics {
                let level = match item.diagnostic.severity {
                    Severity::Error => "error",
                    Severity::Warn => "warning",
                    Severity::Off => continue,
                };
                let file = escape_github_property(&item.path);
                let msg = escape_github_data(&item.diagnostic.message);
                let _ = writeln!(
                    stdout,
                    "::{level} file={},line={},col={},title=sloplint({})::{}",
                    file, item.diagnostic.line, item.diagnostic.col, item.diagnostic.rule, msg
                );
            }
        }
    }
}

fn emit_stats_report<W: Write>(diagnostics: &[FileDiagnostic], stdout: &mut W) {
    if diagnostics.is_empty() {
        return;
    }
    let mut by_rule: BTreeMap<&str, Vec<&FileDiagnostic>> = BTreeMap::new();
    for item in diagnostics {
        by_rule
            .entry(item.diagnostic.rule.as_str())
            .or_default()
            .push(item);
    }
    let mut groups: Vec<(&str, Vec<&FileDiagnostic>)> = by_rule.into_iter().collect();
    groups.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(b.0)));

    let _ = writeln!(stdout, "Rule hit summary and collocation clusters:");
    for (rule_id, hits) in groups {
        let files: BTreeSet<&str> = hits.iter().map(|h| h.path.as_str()).collect();
        let sev = hits[0].diagnostic.severity;
        let _ = writeln!(
            stdout,
            "\n[{sev}] {rule_id}: {} hit(s) across {} file(s)",
            hits.len(),
            files.len()
        );
        let diag_refs: Vec<&Diagnostic> = hits.iter().map(|h| &h.diagnostic).collect();
        for cluster in cluster_rule_hits(&diag_refs).into_iter().take(5) {
            let sample = hits[cluster.sample_indices[0]];
            let _ = writeln!(
                stdout,
                "  {:>3}x  {}   ({}:{})",
                cluster.count, cluster.phrase, sample.path, sample.diagnostic.line
            );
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

fn run_rules<W: Write, E: Write>(args: &RulesArgs, cwd: &Path, mut stdout: W, mut stderr: E) -> u8 {
    let loaded = load_config(cwd, args.config_path.as_deref(), false).ok();

    if let Some(ref target_id) = args.rule {
        if let Some(builtin) = BuiltinRule::parse(target_id)
            && let Some(info) = all_rules().iter().find(|r| r.id == builtin)
        {
            let _ = writeln!(stdout, "Rule:    {}", info.id);
            let _ = writeln!(stdout, "Default: {}", info.default_severity);
            let _ = writeln!(stdout, "Summary: {}", info.summary);
            let _ = writeln!(stdout, "Avoid:   {}", info.example_bad);
            let _ = writeln!(stdout, "Prefer:  {}", info.example_good);
            let _ = writeln!(stdout, "Ignore:  {}", info.ignore_hint);
            let _ = writeln!(stdout, "Config:  {}", info.config_keys.join(", "));
            return EXIT_OK;
        }
        if let Some(ref l) = loaded
            && let Some(custom) = l.config.resolved_rules.iter().find(|r| &r.id == target_id)
        {
            let scopes: Vec<&str> = custom.scopes.iter().map(|s| s.as_str()).collect();
            let _ = writeln!(stdout, "Rule:     {} (custom)", custom.id);
            let _ = writeln!(stdout, "Severity: {}", custom.severity);
            let _ = writeln!(stdout, "Scope:    {}", scopes.join(", "));
            let _ = writeln!(stdout, "Position: {}", custom.position.as_str());
            if let Some(ref msg) = custom.message {
                let _ = writeln!(stdout, "Message:  {msg}");
            }
            return EXIT_OK;
        }
        let _ = writeln!(
            stderr,
            "error: unknown rule `{target_id}` (run `sloplint rules` to list available rules)"
        );
        return EXIT_ERROR;
    }

    let _ = writeln!(stdout, "Built-in rules:");
    for info in all_rules() {
        let _ = writeln!(
            stdout,
            "  [{:<5}] {:<20} {}",
            info.default_severity.as_str(),
            info.id.as_str(),
            info.summary
        );
    }

    if let Some(ref l) = loaded
        && !l.config.resolved_rules.is_empty()
    {
        let _ = writeln!(stdout, "\nConfigured custom rules:");
        for rule in &l.config.resolved_rules {
            let scopes: Vec<&str> = rule.scopes.iter().map(|s| s.as_str()).collect();
            let _ = writeln!(
                stdout,
                "  [{:<5}] {:<20} scope=[{}] at={}",
                rule.severity.as_str(),
                rule.id,
                scopes.join(","),
                rule.position.as_str()
            );
        }
    }

    let _ = writeln!(
        stdout,
        "\nNote: declare external rule packs via `rule-files` (schema/rules.schema.json) or inline `[[rule]]` in `.sloplint.toml`."
    );
    EXIT_OK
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
            if let Some(ref raw_baseline) = loaded.config.baseline {
                match resolve_baseline_path(&loaded.project_root, raw_baseline) {
                    Ok(p) if p.exists() => {
                        if let Err(err) = load_baseline(&p) {
                            let _ = writeln!(stderr, "error: {err}");
                            return EXIT_ERROR;
                        }
                    }
                    Ok(_) => {}
                    Err(err) => {
                        let _ = writeln!(stderr, "error: {err}");
                        return EXIT_ERROR;
                    }
                }
            }
            let examples_count = match loaded.config.validate_rule_examples() {
                Ok(n) => n,
                Err(failures) => {
                    for f in failures {
                        let _ = writeln!(stderr, "error: {f}");
                    }
                    return EXIT_ERROR;
                }
            };
            let display = normalize_display_path(cwd, loaded.path.as_deref().unwrap_or(&target));
            if examples_count > 0 {
                let _ = writeln!(
                    stdout,
                    "sloplint config: `{display}` verified ({examples_count} rule example(s) passed)"
                );
            } else {
                let _ = writeln!(stdout, "sloplint config: `{display}` verified");
            }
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
            let cfg = &loaded.config;
            let _ = writeln!(stdout, "config source:    {source}");
            let _ = writeln!(stdout, "include:          {:?}", cfg.include);
            let _ = writeln!(stdout, "exclude:          {:?}", cfg.exclude);
            let _ = writeln!(stdout, "respect-gitignore: {}", cfg.respect_gitignore);
            let _ = writeln!(
                stdout,
                "baseline:         {}",
                cfg.baseline.as_deref().unwrap_or("(disabled)")
            );
            let _ = writeln!(stdout, "cache:            {}", cfg.cache);
            let _ = writeln!(stdout, "fail-on:          {}", cfg.fail_on);
            let _ = writeln!(
                stdout,
                "suppressions:     require-reason={}, unused={}, hotspot-threshold={}",
                cfg.suppressions.require_reason,
                cfg.suppressions.unused,
                cfg.suppressions.hotspot_threshold
            );
            let _ = writeln!(
                stdout,
                "built-in rules:   zh-slash={} (mixed={}), list-semicolons={} (max={}), forbid-cjk-comments={}, chat-artifacts={}, elision-comments={}",
                cfg.builtins.zh_slash,
                cfg.zh_slash.mixed,
                cfg.builtins.list_semicolons,
                cfg.list_semicolons.max,
                cfg.builtins.forbid_cjk_comments,
                cfg.builtins.chat_artifacts,
                cfg.builtins.elision_comments
            );
            let _ = writeln!(stdout, "rule-files:       {:?}", cfg.rule_files);
            let _ = writeln!(
                stdout,
                "custom rules:     {} active/configured",
                cfg.resolved_rules.len()
            );
            let _ = writeln!(
                stdout,
                "per-file-ignores: {} pattern(s)",
                cfg.per_file_ignores.len()
            );
            EXIT_OK
        }
    }
}

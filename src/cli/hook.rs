//! Antigravity `Stop` lifecycle hook protocol handler with loop guard, baseline & cache support,
//! and agent-safe guidance (never suggesting interactive commands or weakening `.sloplint.toml`).

use std::{
    collections::BTreeSet,
    io::{Read, Write},
    path::{Path, PathBuf},
};

use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    config::load_config,
    files::{
        CacheRunConfig, GitScope, IgnorePolicy, baseline::apply_configured_baseline,
        clean_lexical_path, collect_git_files, filter_git_paths, lint_targets_cached,
    },
};

use super::{
    args::{HookArgs, HookHost, VERSION},
    runner::{EXIT_ERROR, EXIT_OK},
};

const MAX_REPORTED_DIAGNOSTICS: usize = 20;
const MAX_HOOK_STDIN_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StopEventPayload {
    cwd: Option<String>,
    #[serde(default)]
    continuation_active: bool,
    termination_reason: Option<String>,
}

pub(super) fn run_hook<R: Read, W: Write, E: Write>(
    args: &HookArgs,
    default_cwd: &Path,
    stdin: R,
    stdin_is_terminal: bool,
    mut stdout: W,
    mut stderr: E,
) -> u8 {
    match args.host {
        HookHost::Antigravity => {
            let response = if args.dry_run && !args.stdin {
                evaluate_antigravity_stop(default_cwd, true, &mut stderr)
            } else if !args.stdin && stdin_is_terminal {
                let _ = writeln!(
                    stderr,
                    "error: `sloplint hook antigravity` expects Stop event JSON on stdin; pipe JSON via stdin, or run `sloplint hook antigravity --dry-run` to test locally"
                );
                return EXIT_ERROR;
            } else {
                let mut raw_bytes = Vec::new();
                if let Err(err) = stdin
                    .take(MAX_HOOK_STDIN_BYTES + 1)
                    .read_to_end(&mut raw_bytes)
                {
                    let _ = writeln!(stderr, "sloplint hook: failed to read stdin: {err}");
                    return emit_empty(&mut stdout);
                }
                if raw_bytes.len() as u64 > MAX_HOOK_STDIN_BYTES {
                    let _ = writeln!(stderr, "sloplint hook: stdin payload exceeds 4 MiB limit");
                    return emit_empty(&mut stdout);
                }
                let Ok(raw) = String::from_utf8(raw_bytes) else {
                    let _ = writeln!(stderr, "sloplint hook: stdin payload is not valid UTF-8");
                    return emit_empty(&mut stdout);
                };

                handle_antigravity_stop(&raw, default_cwd, args.dry_run, &mut stderr)
            };

            if args.dry_run {
                if let Ok(pretty) = serde_json::to_string_pretty(&response) {
                    let _ = writeln!(stdout, "{pretty}");
                }
            } else if let Ok(compact) = serde_json::to_string(&response) {
                let _ = writeln!(stdout, "{compact}");
            }
            EXIT_OK
        }
    }
}

fn handle_antigravity_stop<E: Write>(
    stdin_json: &str,
    default_cwd: &Path,
    dry_run: bool,
    stderr: &mut E,
) -> Value {
    let trimmed = stdin_json
        .strip_prefix('\u{FEFF}')
        .unwrap_or(stdin_json)
        .trim();
    if trimmed.is_empty() {
        if dry_run {
            let _ = writeln!(stderr, "sloplint hook dry-run: empty stdin, allowing stop");
        }
        return json!({});
    }
    let payload: StopEventPayload = match serde_json::from_str(trimmed) {
        Ok(val) => val,
        Err(err) => {
            let _ = writeln!(stderr, "sloplint hook: invalid JSON payload: {err}");
            return json!({});
        }
    };

    if payload.continuation_active {
        if dry_run {
            let _ = writeln!(
                stderr,
                "sloplint hook dry-run: continuationActive=true, allowing stop"
            );
        }
        return json!({});
    }

    if let Some(reason) = payload.termination_reason.as_deref()
        && reason != "NO_TOOL_CALL"
    {
        if dry_run {
            let _ = writeln!(
                stderr,
                "sloplint hook dry-run: terminationReason={reason}, allowing stop"
            );
        }
        return json!({});
    }

    let cwd = payload
        .cwd
        .as_deref()
        .filter(|s| !s.is_empty())
        .map(|raw| {
            let p = PathBuf::from(raw);
            clean_lexical_path(if p.is_absolute() {
                p
            } else {
                default_cwd.join(p)
            })
        })
        .unwrap_or_else(|| default_cwd.to_path_buf());

    evaluate_antigravity_stop(&cwd, dry_run, stderr)
}

fn evaluate_antigravity_stop<E: Write>(cwd: &Path, dry_run: bool, stderr: &mut E) -> Value {
    let loaded = match load_config(cwd, None, false) {
        Ok(cfg) => cfg,
        Err(err) => {
            let _ = writeln!(stderr, "sloplint hook: failed to load config: {err}");
            return json!({});
        }
    };

    let git_files = match collect_git_files(cwd, &GitScope::Changed) {
        Ok(files) => files,
        Err(err) => {
            if dry_run {
                let _ = writeln!(
                    stderr,
                    "sloplint hook dry-run: git collection failed: {err}"
                );
            }
            return json!({});
        }
    };
    if git_files.rel_paths.is_empty() {
        if dry_run {
            let _ = writeln!(
                stderr,
                "sloplint hook dry-run: cwd={}, 0 changed files",
                cwd.display()
            );
        }
        return json!({});
    }

    let discovery = match filter_git_paths(
        cwd,
        &loaded.project_root,
        &git_files,
        &loaded.config.include,
        &loaded.config.exclude,
        IgnorePolicy {
            respect_gitignore: loaded.config.respect_gitignore,
            use_excludes: true,
        },
    ) {
        Ok(d) => d,
        Err(err) => {
            let _ = writeln!(stderr, "sloplint hook: failed to filter git paths: {err}");
            return json!({});
        }
    };
    if discovery.targets.is_empty() {
        if dry_run {
            let _ = writeln!(
                stderr,
                "sloplint hook dry-run: cwd={}, {} changed file(s), 0 matched targets",
                cwd.display(),
                git_files.rel_paths.len()
            );
        }
        return json!({});
    }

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
            let _ = writeln!(stderr, "sloplint hook: lint batch failed: {err}");
            return json!({});
        }
    };

    let active = match apply_configured_baseline(
        &loaded.project_root,
        None,
        loaded.config.baseline.as_deref(),
        outcome.diagnostics,
        Some(&outcome.checked_repo_paths),
    ) {
        Ok(filtered) => filtered.active,
        Err(err) => {
            let _ = writeln!(stderr, "sloplint hook: failed to load baseline: {err}");
            return json!({});
        }
    };

    let blocking: Vec<_> = active
        .into_iter()
        .filter(|item| loaded.config.fail_on.triggers(item.diagnostic.severity))
        .collect();

    if dry_run {
        let _ = writeln!(
            stderr,
            "sloplint hook dry-run: cwd={}, checked {} file(s), found {} blocking issue(s)",
            cwd.display(),
            outcome.checked_files,
            blocking.len()
        );
    }

    if blocking.is_empty() {
        return json!({});
    }

    let mut lines = Vec::new();
    lines.push(format!(
        "sloplint found {} blocking issue(s) in changed files; please fix before finishing:",
        blocking.len()
    ));
    for item in blocking.iter().take(MAX_REPORTED_DIAGNOSTICS) {
        lines.push(format!(
            "- {}:{}:{} [{}] [{}] {}",
            item.path,
            item.diagnostic.line,
            item.diagnostic.col,
            item.diagnostic.severity,
            item.diagnostic.rule,
            item.diagnostic.message
        ));
    }
    if blocking.len() > MAX_REPORTED_DIAGNOSTICS {
        lines.push(format!(
            "- {} more issue(s); run `sloplint check --changed` to view all",
            blocking.len() - MAX_REPORTED_DIAGNOSTICS
        ));
    }

    let triggered_rules: BTreeSet<&str> = blocking
        .iter()
        .map(|d| d.diagnostic.rule.as_str())
        .collect();
    for rule_id in triggered_rules {
        if let Some(hint) = loaded.config.effective_agent_hint(rule_id) {
            lines.push(format!("guidance({rule_id}): {hint}"));
        }
    }

    json!({
        "decision": "continue",
        "reason": lines.join("\n"),
    })
}

fn emit_empty<W: Write>(stdout: &mut W) -> u8 {
    let _ = writeln!(stdout, "{{}}");
    EXIT_OK
}

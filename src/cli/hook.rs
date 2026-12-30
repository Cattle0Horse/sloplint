//! Antigravity `Stop` lifecycle hook protocol handler.

use std::{
    collections::BTreeSet,
    io::{Read, Write},
    path::{Path, PathBuf},
};

use crate::{
    config::load_config,
    files::{GitScope, clean_lexical_path, collect_git_files, filter_git_paths, lint_file_batch},
    json::{self, JsonValue},
    lint::RuleId,
};

use super::{
    args::{HookArgs, HookHost},
    runner::{EXIT_ERROR, EXIT_OK},
};

const MAX_REPORTED_DIAGNOSTICS: usize = 20;
const MAX_HOOK_STDIN_BYTES: u64 = 4 * 1024 * 1024;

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
                // Dry-run defaults to a synthetic local Stop event without reading stdin so
                // neither interactive terminals nor non-interactive shells with an open stdin
                // pipe hang waiting for EOF; pass `--stdin` to dry-run a custom payload.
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
                let _ = write!(stdout, "{}", response.to_pretty_string());
            } else {
                let _ = writeln!(stdout, "{}", response.to_compact_string());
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
) -> JsonValue {
    let trimmed = stdin_json.trim();
    if trimmed.is_empty() {
        if dry_run {
            let _ = writeln!(stderr, "sloplint hook dry-run: empty stdin, allowing stop");
        }
        return empty_object();
    }
    let payload = match json::parse(trimmed) {
        Ok(val) => val,
        Err(err) => {
            let _ = writeln!(stderr, "sloplint hook: invalid JSON payload: {err}");
            return empty_object();
        }
    };

    // Guard against continuation loops: only ask the agent to fix once per user turn.
    if payload
        .get("continuationActive")
        .and_then(JsonValue::as_bool)
        .unwrap_or(false)
    {
        if dry_run {
            let _ = writeln!(
                stderr,
                "sloplint hook dry-run: continuationActive=true, allowing stop"
            );
        }
        return empty_object();
    }

    // Only intercept clean turn completion (`NO_TOOL_CALL`), never errors or cancellations.
    if let Some(reason) = payload.get("terminationReason").and_then(JsonValue::as_str)
        && reason != "NO_TOOL_CALL"
    {
        if dry_run {
            let _ = writeln!(
                stderr,
                "sloplint hook dry-run: terminationReason={reason}, allowing stop"
            );
        }
        return empty_object();
    }

    let cwd = payload
        .get("cwd")
        .and_then(JsonValue::as_str)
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

fn evaluate_antigravity_stop<E: Write>(cwd: &Path, dry_run: bool, stderr: &mut E) -> JsonValue {
    let loaded = match load_config(cwd, None, false) {
        Ok(cfg) => cfg,
        Err(err) => {
            let _ = writeln!(stderr, "sloplint hook: failed to load config: {err}");
            return empty_object();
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
            return empty_object();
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
        return empty_object();
    }

    let discovery = match filter_git_paths(
        cwd,
        &loaded.project_root,
        &git_files,
        &loaded.config.include,
        &loaded.config.exclude,
        false,
    ) {
        Ok(d) => d,
        Err(err) => {
            let _ = writeln!(stderr, "sloplint hook: failed to filter git paths: {err}");
            return empty_object();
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
        return empty_object();
    }

    let outcome = match lint_file_batch(
        cwd,
        &loaded.project_root,
        &discovery.targets,
        &loaded.config,
    ) {
        Ok(out) => out,
        Err(err) => {
            let _ = writeln!(stderr, "sloplint hook: lint batch failed: {err}");
            return empty_object();
        }
    };

    if dry_run {
        let _ = writeln!(
            stderr,
            "sloplint hook dry-run: cwd={}, checked {} file(s), found {} issue(s)",
            cwd.display(),
            outcome.checked_files,
            outcome.diagnostics.len()
        );
    }

    if outcome.diagnostics.is_empty() {
        return empty_object();
    }

    let mut lines = Vec::new();
    lines.push(format!(
        "sloplint 在本次变更中发现 {} 处表达或注释问题，请先修复后再回复：",
        outcome.diagnostics.len()
    ));
    for item in outcome.diagnostics.iter().take(MAX_REPORTED_DIAGNOSTICS) {
        lines.push(format!(
            "- {}:{}:{} [{}] {}",
            item.path,
            item.diagnostic.line,
            item.diagnostic.col,
            item.diagnostic.rule,
            item.diagnostic.message
        ));
    }
    if outcome.diagnostics.len() > MAX_REPORTED_DIAGNOSTICS {
        lines.push(format!(
            "- 其余 {} 处可运行 `sloplint check --changed` 查看",
            outcome.diagnostics.len() - MAX_REPORTED_DIAGNOSTICS
        ));
    }

    let triggered_rules: BTreeSet<RuleId> = outcome
        .diagnostics
        .iter()
        .map(|d| d.diagnostic.rule)
        .collect();
    for rule in triggered_rules {
        if let Some(hint) = loaded.config.effective_hint(rule) {
            lines.push(hint.to_string());
        }
    }

    JsonValue::Object(vec![
        (
            "decision".to_string(),
            JsonValue::String("continue".to_string()),
        ),
        ("reason".to_string(), JsonValue::String(lines.join("\n"))),
    ])
}

fn empty_object() -> JsonValue {
    JsonValue::Object(Vec::new())
}

fn emit_empty<W: Write>(stdout: &mut W) -> u8 {
    let _ = writeln!(stdout, "{{}}");
    0
}

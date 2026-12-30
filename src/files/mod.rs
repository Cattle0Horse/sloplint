//! Batch linting I/O boundary, staged Git object reads, and parallel file processing.

mod discovery;

use std::{
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
    process::Command,
    thread,
};

use ignore::overrides::Override;

use crate::{
    config::Config,
    lint::{CompiledLintPlan, Diagnostic, DisableFilter, FileLintOverrides, LintPlanSpec, RuleId},
};

pub(crate) use discovery::{
    LintTarget, TargetSource, build_positive_overrides, canonicalize_dir, canonicalize_parent,
    classify_path, clean_lexical_path, collect_targets, filter_git_paths, normalize_display_path,
    strip_prefix_aware,
};

/// Upper bound for a single file or stdin payload (16 MiB) to guard against generated blobs.
pub(crate) const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;

const BINARY_SNIFF_BYTES: usize = 8192;
const PARALLEL_THRESHOLD: usize = 16;
const MAX_WORKERS: usize = 4;

#[derive(Debug, Clone)]
pub(crate) struct FileDiagnostic {
    pub(crate) path: String,
    pub(crate) diagnostic: Diagnostic,
}

#[derive(Debug, Default)]
pub(crate) struct BatchOutcome {
    pub(crate) checked_files: usize,
    pub(crate) diagnostics: Vec<FileDiagnostic>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum GitScope {
    Changed,
    Staged,
    Base(String),
}

#[derive(Debug)]
pub(crate) struct GitFiles {
    pub(crate) repo_root: PathBuf,
    pub(crate) rel_paths: Vec<String>,
    pub(crate) read_from_index: bool,
}

pub(crate) fn collect_git_files(cwd: &Path, scope: &GitScope) -> Result<GitFiles, String> {
    let top_raw = run_git(cwd, &["rev-parse", "--show-toplevel"])?;
    let top_str = String::from_utf8_lossy(&top_raw).trim().to_string();
    if top_str.is_empty() {
        return Err("failed to determine Git repository root".to_string());
    }
    let repo_root = clean_lexical_path(PathBuf::from(top_str));

    match scope {
        GitScope::Changed => {
            let output = run_git(cwd, &["status", "--porcelain=v1", "-z", "-uall"])?;
            Ok(GitFiles {
                repo_root,
                rel_paths: parse_porcelain_z(&output),
                read_from_index: false,
            })
        }
        GitScope::Staged => {
            let output = run_git(
                cwd,
                &[
                    "diff",
                    "--cached",
                    "--name-only",
                    "--diff-filter=ACMR",
                    "-z",
                ],
            )?;
            Ok(GitFiles {
                repo_root,
                rel_paths: split_nul(&output),
                read_from_index: true,
            })
        }
        GitScope::Base(base_ref) => {
            if base_ref.is_empty() || base_ref.starts_with('-') {
                return Err(format!(
                    "invalid --base ref `{base_ref}`: cannot be empty or start with `-`"
                ));
            }
            let diff_out = run_git(
                cwd,
                &[
                    "diff",
                    "--name-only",
                    "--diff-filter=ACMR",
                    "-z",
                    base_ref,
                    "--",
                ],
            )?;
            let untracked_out = run_git(
                cwd,
                &[
                    "ls-files",
                    "--others",
                    "--exclude-standard",
                    "--full-name",
                    "-z",
                ],
            )?;
            let mut combined = split_nul(&diff_out);
            combined.extend(split_nul(&untracked_out));
            Ok(GitFiles {
                repo_root,
                rel_paths: combined,
                read_from_index: false,
            })
        }
    }
}

pub(crate) struct PerFileRuleMatchers {
    glob_root: PathBuf,
    cjk_paths: Option<Override>,
    per_file_ignores: Vec<(Override, Vec<RuleId>)>,
}

impl PerFileRuleMatchers {
    pub(crate) fn compile(glob_root: &Path, config: &Config) -> io::Result<Self> {
        let clean_root = canonicalize_dir(glob_root);
        let cjk_paths =
            if config.rules.forbid_cjk_comments && !config.forbid_cjk_comments.paths.is_empty() {
                Some(build_positive_overrides(
                    &clean_root,
                    &config.forbid_cjk_comments.paths,
                )?)
            } else {
                None
            };

        let mut per_file_ignores = Vec::with_capacity(config.per_file_ignores.len());
        for (glob, rules) in &config.per_file_ignores {
            let matcher = build_positive_overrides(&clean_root, std::slice::from_ref(glob))?;
            per_file_ignores.push((matcher, rules.clone()));
        }

        Ok(Self {
            glob_root: clean_root,
            cjk_paths,
            per_file_ignores,
        })
    }

    pub(crate) fn overrides_for(&self, path: &Path, config: &Config) -> FileLintOverrides {
        let owned = strip_prefix_aware(&self.glob_root, path);
        let rel = owned.as_deref().unwrap_or(path);

        let forbid_cjk_comments = if !config.rules.forbid_cjk_comments {
            false
        } else if let Some(ref matcher) = self.cjk_paths {
            matcher.matched(rel, false).is_whitelist()
        } else {
            true
        };

        let mut ignored_rules = DisableFilter::default();
        for (matcher, rules) in &self.per_file_ignores {
            if matcher.matched(rel, false).is_whitelist() {
                ignored_rules.merge(&DisableFilter::from_rules(rules));
            }
        }

        FileLintOverrides {
            forbid_cjk_comments,
            ignored_rules,
        }
    }
}

pub(crate) fn compile_plan(config: &Config) -> CompiledLintPlan<'_> {
    CompiledLintPlan::compile(LintPlanSpec {
        zh_slash: config.rules.zh_slash,
        zh_slash_mixed: config.rules.zh_slash_mixed,
        zh_slash_allow: &config.zh_slash.allow,
        banned_terms: config.rules.banned_terms,
        banned_terms_list: &config.resolved_banned_terms,
        banned_terms_allow_phrases: &config.resolved_allow_phrases,
        list_semicolons: config.rules.list_semicolons,
        list_semicolons_max: config.list_semicolons.max,
        skip_archived_decisions: config.skip_archived_decisions,
    })
}

/// Checks a batch of resolved files against `config`, compiling the term automaton once
/// and parallelizing across up to 4 threads for larger batches while keeping output deterministic.
pub(crate) fn lint_file_batch(
    cwd: &Path,
    glob_root: &Path,
    targets: &[LintTarget],
    config: &Config,
) -> io::Result<BatchOutcome> {
    let canon_cwd = canonicalize_dir(cwd);
    let matchers = PerFileRuleMatchers::compile(glob_root, config)?;
    let plan = compile_plan(config);

    let workers = if targets.len() >= PARALLEL_THRESHOLD {
        thread::available_parallelism()
            .map_or(1, |n| n.get())
            .clamp(1, MAX_WORKERS)
    } else {
        1
    };

    let mut outcome = if workers <= 1 {
        lint_chunk(&canon_cwd, targets, config, &matchers, &plan)?
    } else {
        let chunk_size = targets.len().div_ceil(workers);
        let results: Vec<io::Result<BatchOutcome>> = thread::scope(|scope| {
            let handles: Vec<_> = targets
                .chunks(chunk_size)
                .map(|chunk| {
                    scope.spawn(|| lint_chunk(&canon_cwd, chunk, config, &matchers, &plan))
                })
                .collect();
            handles
                .into_iter()
                .map(|h| {
                    h.join()
                        .unwrap_or_else(|_| Err(io::Error::other("lint worker thread panicked")))
                })
                .collect()
        });
        let mut combined = BatchOutcome::default();
        for res in results {
            let part = res?;
            combined.checked_files += part.checked_files;
            combined.diagnostics.extend(part.diagnostics);
        }
        combined
    };

    outcome.diagnostics.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then_with(|| a.diagnostic.line.cmp(&b.diagnostic.line))
            .then_with(|| a.diagnostic.col.cmp(&b.diagnostic.col))
            .then_with(|| a.diagnostic.rule.cmp(&b.diagnostic.rule))
    });
    Ok(outcome)
}

fn lint_chunk(
    cwd: &Path,
    targets: &[LintTarget],
    config: &Config,
    matchers: &PerFileRuleMatchers,
    plan: &CompiledLintPlan<'_>,
) -> io::Result<BatchOutcome> {
    let mut outcome = BatchOutcome::default();

    for target in targets {
        let Some(content) = read_target_text(target)? else {
            continue;
        };

        let overrides = matchers.overrides_for(&target.path, config);
        let findings = plan.lint_text(&content, target.kind, &overrides);
        outcome.checked_files += 1;
        if !findings.is_empty() {
            let display = normalize_display_path(cwd, &target.path);
            for diagnostic in findings {
                outcome.diagnostics.push(FileDiagnostic {
                    path: display.clone(),
                    diagnostic,
                });
            }
        }
    }

    Ok(outcome)
}

fn read_target_text(target: &LintTarget) -> io::Result<Option<String>> {
    match &target.source {
        TargetSource::File => read_file_text(&target.path, target.is_explicit_file),
        TargetSource::GitIndex {
            repo_root,
            repo_rel,
        } => read_git_index_text(repo_root, repo_rel),
    }
}

/// Sniffs up to 8 KiB for NUL bytes before reading the rest of the file into memory,
/// enforcing `MAX_FILE_BYTES` so large generated blobs never OOM the linter.
fn read_file_text(path: &Path, is_explicit_file: bool) -> io::Result<Option<String>> {
    let mut file = File::open(path)?;
    let file_len = file.metadata()?.len();
    if file_len > MAX_FILE_BYTES {
        if is_explicit_file {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "`{}` exceeds maximum supported size ({} MiB)",
                    path.display(),
                    MAX_FILE_BYTES / (1024 * 1024)
                ),
            ));
        }
        return Ok(None);
    }

    let mut head = [0u8; BINARY_SNIFF_BYTES];
    let mut head_len = 0;
    while head_len < head.len() {
        let n = file.read(&mut head[head_len..])?;
        if n == 0 {
            break;
        }
        head_len += n;
    }

    if head[..head_len].contains(&0) {
        return Ok(None);
    }

    let mut bytes = Vec::with_capacity(file_len.min(MAX_FILE_BYTES) as usize);
    bytes.extend_from_slice(&head[..head_len]);
    if head_len == head.len() {
        let limit = MAX_FILE_BYTES.saturating_sub(head_len as u64);
        let mut rest = file.take(limit + 1);
        rest.read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            if is_explicit_file {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!(
                        "`{}` exceeds maximum supported size ({} MiB)",
                        path.display(),
                        MAX_FILE_BYTES / (1024 * 1024)
                    ),
                ));
            }
            return Ok(None);
        }
    }

    match String::from_utf8(bytes) {
        Ok(text) => Ok(Some(text)),
        Err(err) => {
            if is_explicit_file {
                Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("`{}` is not valid UTF-8: {err}", path.display()),
                ))
            } else {
                Ok(None)
            }
        }
    }
}

fn read_git_index_text(repo_root: &Path, repo_rel: &str) -> io::Result<Option<String>> {
    let spec = format!(":{repo_rel}");
    let bytes = run_git(repo_root, &["show", &spec]).map_err(io::Error::other)?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Ok(None);
    }
    if bytes.iter().take(BINARY_SNIFF_BYTES).any(|&b| b == 0) {
        return Ok(None);
    }
    Ok(String::from_utf8(bytes).ok())
}

fn run_git(cwd: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .map_err(|err| format!("failed to execute git: {err}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        return Err(format!("git {} failed: {stderr}", args.join(" ")));
    }
    Ok(output.stdout)
}

fn split_nul(raw: &[u8]) -> Vec<String> {
    raw.split(|&b| b == 0)
        .filter(|slice| !slice.is_empty())
        .map(|slice| String::from_utf8_lossy(slice).into_owned())
        .collect()
}

pub(crate) fn parse_porcelain_z(raw: &[u8]) -> Vec<String> {
    let tokens: Vec<&[u8]> = raw.split(|&b| b == 0).collect();
    let mut files = Vec::new();
    let mut i = 0;
    while i < tokens.len() {
        let entry = tokens[i];
        i += 1;
        if entry.len() < 4 {
            continue;
        }
        let status = &entry[..2];
        let path_bytes = &entry[3..];
        let is_deleted = status[0] == b'D' || status[1] == b'D';
        if !is_deleted && !path_bytes.is_empty() {
            files.push(String::from_utf8_lossy(path_bytes).into_owned());
        }
        // Renames/copies emit an extra NUL-terminated original path right after the new path.
        if status.contains(&b'R') || status.contains(&b'C') {
            i += 1;
        }
    }
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_porcelain_z_skipping_deleted_and_old_rename_paths() {
        let raw = b" M AGENTS.md\0R  new.md\0old.md\0 D removed.md\0?? added.rs\0";
        assert_eq!(
            parse_porcelain_z(raw),
            vec!["AGENTS.md", "new.md", "added.rs"]
        );
    }
}

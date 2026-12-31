//! `.gitignore`-aware target discovery, file classification, and glob include/exclude overrides.

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Component, Path, PathBuf},
};

use ignore::{
    WalkBuilder,
    overrides::{Override, OverrideBuilder},
};

use crate::lint::{CommentStyle, FileKind};

use super::GitFiles;

const DEFAULT_IGNORED_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    ".worktree",
    ".astro",
    ".astro-cache",
    ".cache",
    ".rumdl_cache",
    ".venv",
    "__pycache__",
    "build",
    "coverage",
    "dist",
    "node_modules",
    "target",
    "temp",
    "tmp",
];

const IGNORED_LOCKFILES: &[&str] = &[
    "Cargo.lock",
    "pnpm-lock.yaml",
    "package-lock.json",
    "yarn.lock",
    "bun.lock",
    "bun.lockb",
    "uv.lock",
    "poetry.lock",
    "mise.lock",
    "flake.lock",
    "Gemfile.lock",
    "composer.lock",
    "go.sum",
];

#[derive(Debug, Clone)]
pub(crate) enum TargetSource {
    File,
    GitIndex {
        repo_root: PathBuf,
        repo_rel: String,
    },
}

#[derive(Debug, Clone)]
pub(crate) struct LintTarget {
    pub(crate) path: PathBuf,
    pub(crate) kind: FileKind,
    pub(crate) is_explicit_file: bool,
    pub(crate) source: TargetSource,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct IgnorePolicy {
    /// Respect `.gitignore`, `.ignore`, global gitignore, and `.git/info/exclude` during directory walks.
    pub(crate) respect_gitignore: bool,
    /// Apply configured and CLI `exclude` patterns (both directory walks and explicit file paths).
    pub(crate) use_excludes: bool,
}

#[derive(Debug, Default)]
pub(crate) struct DiscoveryResult {
    pub(crate) targets: Vec<LintTarget>,
    pub(crate) skipped_by_filters: usize,
}

/// Classifies a file into Markdown prose or a supported comment-scanned language.
pub(crate) fn classify_path(path: &Path) -> Option<FileKind> {
    let file_name = path.file_name()?.to_str()?;
    if IGNORED_LOCKFILES
        .iter()
        .any(|lock| lock.eq_ignore_ascii_case(file_name))
    {
        return None;
    }

    if file_name.eq_ignore_ascii_case("justfile") || file_name.eq_ignore_ascii_case(".justfile") {
        return Some(FileKind::Comments(CommentStyle::Hash));
    }

    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "md" | "mdx" => Some(FileKind::Markdown),
        "just" | "toml" | "yml" | "yaml" | "py" | "sh" | "bash" | "zsh" => {
            Some(FileKind::Comments(CommentStyle::Hash))
        }
        "rs" => Some(FileKind::Comments(CommentStyle::Rust)),
        "go" => Some(FileKind::Comments(CommentStyle::Go)),
        "css" => Some(FileKind::Comments(CommentStyle::Css)),
        "astro" => Some(FileKind::Comments(CommentStyle::Astro)),
        "ts" | "tsx" | "mts" | "cts" | "js" | "jsx" | "mjs" | "cjs" | "scss" | "java" | "c"
        | "cc" | "cpp" | "h" | "hpp" => Some(FileKind::Comments(CommentStyle::Slash)),
        _ => None,
    }
}

/// Canonicalizes an existing directory path and strips Windows `\\?\` verbatim prefixes
/// so 8.3 short names (`RUNNER~1` vs `runneradmin`) and macOS `/var` -> `/private/var`
/// symlinks compare identically against `git rev-parse --show-toplevel`.
pub(crate) fn canonicalize_dir(path: &Path) -> PathBuf {
    match fs::canonicalize(path) {
        Ok(canon) => clean_lexical_path(strip_windows_verbatim_prefix(canon)),
        Err(_) => clean_lexical_path(path.to_path_buf()),
    }
}

/// Canonicalizes the parent directory of an arbitrary path while keeping the leaf filename
/// intact so file symlinks are never dereferenced.
pub(crate) fn canonicalize_parent(path: &Path) -> PathBuf {
    let cleaned = clean_lexical_path(path.to_path_buf());
    if let (Some(parent), Some(name)) = (cleaned.parent(), cleaned.file_name())
        && !parent.as_os_str().is_empty()
    {
        return canonicalize_dir(parent).join(name);
    }
    cleaned
}

fn strip_windows_verbatim_prefix(path: PathBuf) -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(s) = path.to_str() {
            if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
                return PathBuf::from(format!(r"\\{rest}"));
            }
            if let Some(rest) = s.strip_prefix(r"\\?\") {
                return PathBuf::from(rest);
            }
        }
    }
    path
}

/// Strips `base` from `path`, falling back to case-insensitive Windows drive/prefix matching
/// so `C:\repo` and `c:/repo` normalize consistently.
pub(crate) fn strip_prefix_aware(base: &Path, path: &Path) -> Option<PathBuf> {
    if let Ok(rel) = path.strip_prefix(base) {
        return Some(rel.to_path_buf());
    }
    if cfg!(windows) {
        let base_comps: Vec<Component<'_>> = base.components().collect();
        let path_comps: Vec<Component<'_>> = path.components().collect();
        if path_comps.len() < base_comps.len() {
            return None;
        }
        for (bc, pc) in base_comps.iter().zip(path_comps.iter()) {
            let matched = match (bc, pc) {
                (Component::Prefix(bp), Component::Prefix(pp)) => bp
                    .as_os_str()
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&pp.as_os_str().to_string_lossy()),
                (Component::Normal(bn), Component::Normal(pn)) => bn
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&pn.to_string_lossy()),
                _ => bc == pc,
            };
            if !matched {
                return None;
            }
        }
        let mut rel = PathBuf::new();
        for comp in &path_comps[base_comps.len()..] {
            rel.push(comp.as_os_str());
        }
        return Some(rel);
    }
    None
}

/// Normalizes a path into slash-separated relative form for diagnostics and glob matching.
pub(crate) fn normalize_display_path(base: &Path, path: &Path) -> String {
    let owned = strip_prefix_aware(base, path);
    let rel = owned.as_deref().unwrap_or(path);
    let mut parts = Vec::new();
    let mut has_prefix = false;
    for comp in rel.components() {
        match comp {
            Component::CurDir => {}
            Component::Normal(seg) => parts.push(seg.to_string_lossy().into_owned()),
            Component::ParentDir => parts.push("..".to_string()),
            Component::RootDir => {
                if !has_prefix {
                    parts.push(String::new());
                }
            }
            Component::Prefix(prefix) => {
                has_prefix = true;
                parts.push(prefix.as_os_str().to_string_lossy().into_owned());
            }
        }
    }
    parts.join("/")
}

pub(crate) struct PathMatcher {
    glob_root: PathBuf,
    includes: Option<Override>,
    excludes: Override,
}

impl PathMatcher {
    pub(crate) fn new(
        glob_root: &Path,
        include_globs: &[String],
        exclude_globs: &[String],
    ) -> io::Result<Self> {
        let canon_root = canonicalize_dir(glob_root);
        let includes = if include_globs.is_empty() {
            None
        } else {
            Some(build_positive_overrides(&canon_root, include_globs)?)
        };
        let excludes = build_exclude_overrides(&canon_root, exclude_globs)?;
        Ok(Self {
            glob_root: canon_root,
            includes,
            excludes,
        })
    }

    pub(crate) fn is_excluded(&self, path: &Path, is_dir: bool) -> bool {
        let owned = strip_prefix_aware(&self.glob_root, path);
        let rel = owned.as_deref().unwrap_or(path);
        self.excludes.matched(rel, is_dir).is_ignore()
    }

    pub(crate) fn is_included(&self, path: &Path) -> bool {
        let Some(ref inc) = self.includes else {
            return true;
        };
        let owned = strip_prefix_aware(&self.glob_root, path);
        let rel = owned.as_deref().unwrap_or(path);
        inc.matched(rel, false).is_whitelist()
    }
}

pub(crate) fn build_positive_overrides(
    glob_root: &Path,
    patterns: &[String],
) -> io::Result<Override> {
    let mut builder = OverrideBuilder::new(glob_root);
    for pattern in patterns {
        let normalized = pattern.replace('\\', "/");
        let trimmed = normalized.trim_start_matches("./").trim_end_matches('/');
        if trimmed.is_empty() {
            continue;
        }
        let anchored = trimmed.trim_start_matches('/');
        builder.add(&format!("/{anchored}")).map_err(|err| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid glob pattern `{pattern}`: {err}"),
            )
        })?;
        if !anchored.contains(['*', '?', '[', '{']) {
            builder.add(&format!("/{anchored}/**")).map_err(|err| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid glob pattern `{pattern}`: {err}"),
                )
            })?;
        }
    }
    builder.build().map_err(|err| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid include globs: {err}"),
        )
    })
}

fn build_exclude_overrides(glob_root: &Path, excludes: &[String]) -> io::Result<Override> {
    let mut builder = OverrideBuilder::new(glob_root);
    for pattern in excludes {
        let normalized = pattern.replace('\\', "/");
        let trimmed = normalized.trim_start_matches("./").trim_end_matches('/');
        if trimmed.is_empty() {
            continue;
        }
        let anchored = trimmed.trim_start_matches('/');
        builder.add(&format!("!/{anchored}")).map_err(|err| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid exclude pattern `{pattern}`: {err}"),
            )
        })?;
        // Prune whole subtrees for `dir/**` during directory traversal instead of
        // descending into excluded directories only to reject every leaf file.
        if let Some(dir_prefix) = anchored.strip_suffix("/**")
            && !dir_prefix.is_empty()
        {
            builder.add(&format!("!/{dir_prefix}")).map_err(|err| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid exclude pattern `{pattern}`: {err}"),
                )
            })?;
        } else if !anchored.contains(['*', '?', '[', '{']) {
            builder.add(&format!("!/{anchored}/**")).map_err(|err| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid exclude pattern `{pattern}`: {err}"),
                )
            })?;
        }
    }
    builder.build().map_err(|err| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid exclude patterns: {err}"),
        )
    })
}

/// Collects target files according to explicit paths (or full repo walk), ignore files,
/// and include/exclude globs anchored at `glob_root`.
pub(crate) fn collect_targets(
    cwd: &Path,
    glob_root: &Path,
    raw_paths: &[PathBuf],
    includes: &[String],
    excludes: &[String],
    policy: IgnorePolicy,
) -> io::Result<DiscoveryResult> {
    let clean_cwd = canonicalize_dir(cwd);
    let active_excludes: &[String] = if policy.use_excludes { excludes } else { &[] };
    let matcher = PathMatcher::new(glob_root, includes, active_excludes)?;
    let mut collected: BTreeMap<PathBuf, LintTarget> = BTreeMap::new();
    let mut skipped_by_filters = 0usize;

    if raw_paths.is_empty() {
        collect_directory(
            &clean_cwd,
            &matcher,
            policy,
            &mut collected,
            &mut skipped_by_filters,
        )?;
        return Ok(DiscoveryResult {
            targets: collected.into_values().collect(),
            skipped_by_filters,
        });
    }

    for raw in raw_paths {
        let joined = if raw.is_absolute() {
            raw.clone()
        } else {
            clean_cwd.join(raw)
        };
        let meta = fs::metadata(&joined).map_err(|err| {
            io::Error::new(
                err.kind(),
                format!("failed to read path `{}`: {err}", raw.display()),
            )
        })?;
        if meta.is_dir() {
            let full = canonicalize_dir(&joined);
            collect_directory(
                &full,
                &matcher,
                policy,
                &mut collected,
                &mut skipped_by_filters,
            )?;
        } else if meta.is_file() {
            let full = canonicalize_parent(&joined);
            if let Some(kind) = classify_path(&full) {
                // Explicit file paths bypass `.gitignore`/`.ignore`, while still honoring
                // `exclude` patterns unless `--no-exclude` / `--no-ignore` is set (matches rumdl).
                if !matcher.is_excluded(&full, false) {
                    collected
                        .entry(full.clone())
                        .and_modify(|existing| existing.is_explicit_file = true)
                        .or_insert(LintTarget {
                            path: full,
                            kind,
                            is_explicit_file: true,
                            source: TargetSource::File,
                        });
                } else {
                    skipped_by_filters += 1;
                }
            }
        }
    }

    Ok(DiscoveryResult {
        targets: collected.into_values().collect(),
        skipped_by_filters,
    })
}

/// Filters Git repo-root-relative paths against `cwd`, include/exclude rules anchored at
/// `glob_root`, and supported file types.
pub(crate) fn filter_git_paths(
    cwd: &Path,
    glob_root: &Path,
    git_files: &GitFiles,
    includes: &[String],
    excludes: &[String],
    policy: IgnorePolicy,
) -> io::Result<DiscoveryResult> {
    let clean_cwd = canonicalize_dir(cwd);
    let clean_repo = canonicalize_dir(&git_files.repo_root);
    let active_excludes: &[String] = if policy.use_excludes { excludes } else { &[] };
    let matcher = PathMatcher::new(glob_root, includes, active_excludes)?;
    let mut collected: BTreeMap<PathBuf, LintTarget> = BTreeMap::new();
    let mut skipped_by_filters = 0usize;

    for rel in &git_files.rel_paths {
        let full = clean_lexical_path(clean_repo.join(rel));
        // When invoked inside a subdirectory of the repository, scope Git diff results to `cwd`.
        if strip_prefix_aware(&clean_cwd, &full).is_none() {
            continue;
        }
        if !git_files.read_from_index && !full.is_file() {
            continue;
        }
        let Some(kind) = classify_path(&full) else {
            continue;
        };
        if matcher.is_excluded(&full, false) || !matcher.is_included(&full) {
            skipped_by_filters += 1;
            continue;
        }
        let source = if git_files.read_from_index {
            TargetSource::GitIndex {
                repo_root: clean_repo.clone(),
                repo_rel: rel.clone(),
            }
        } else {
            TargetSource::File
        };
        collected.entry(full.clone()).or_insert(LintTarget {
            path: full,
            kind,
            is_explicit_file: false,
            source,
        });
    }

    Ok(DiscoveryResult {
        targets: collected.into_values().collect(),
        skipped_by_filters,
    })
}

fn is_in_git_repo(dir: &Path) -> bool {
    dir.ancestors()
        .any(|ancestor| ancestor.join(".git").exists())
}

fn collect_directory(
    dir: &Path,
    matcher: &PathMatcher,
    policy: IgnorePolicy,
    out: &mut BTreeMap<PathBuf, LintTarget>,
    skipped_by_filters: &mut usize,
) -> io::Result<()> {
    let in_git = is_in_git_repo(dir);
    let filter_root = matcher.glob_root.clone();
    let filter_excludes = matcher.excludes.clone();
    let mut builder = WalkBuilder::new(dir);
    builder
        .hidden(false)
        .ignore(policy.respect_gitignore)
        .git_ignore(policy.respect_gitignore)
        .git_global(policy.respect_gitignore)
        .git_exclude(policy.respect_gitignore)
        .require_git(true)
        .follow_links(false)
        .filter_entry(move |entry| {
            if entry.depth() == 0 {
                return true;
            }
            let Some(ft) = entry.file_type() else {
                return true;
            };
            if ft.is_dir() {
                let name = entry.file_name().to_string_lossy();
                if name == ".git" {
                    return false;
                }
                if !in_git
                    && policy.respect_gitignore
                    && DEFAULT_IGNORED_DIRS.contains(&name.as_ref())
                {
                    return false;
                }
                if policy.use_excludes {
                    let clean_entry = clean_lexical_path(entry.path().to_path_buf());
                    let owned = strip_prefix_aware(&filter_root, &clean_entry);
                    let rel = owned.as_deref().unwrap_or(&clean_entry);
                    if filter_excludes.matched(rel, true).is_ignore() {
                        return false;
                    }
                }
            }
            true
        });

    for entry in builder.build() {
        let entry = entry.map_err(|err| {
            io::Error::other(format!("failed to walk `{}`: {err}", dir.display()))
        })?;
        if entry.file_type().is_some_and(|ft| ft.is_file()) {
            let full = clean_lexical_path(entry.into_path());
            let Some(kind) = classify_path(&full) else {
                continue;
            };
            if !matcher.is_excluded(&full, false) && matcher.is_included(&full) {
                out.entry(full.clone()).or_insert(LintTarget {
                    path: full,
                    kind,
                    is_explicit_file: false,
                    source: TargetSource::File,
                });
            } else {
                *skipped_by_filters += 1;
            }
        }
    }

    Ok(())
}

/// Normalizes `.` and folds lexical `..` segments without touching the filesystem.
pub(crate) fn clean_lexical_path(path: PathBuf) -> PathBuf {
    let mut stack: Vec<Component<'_>> = Vec::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => match stack.last() {
                Some(Component::Normal(_)) => {
                    stack.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {
                    // Never pop above root/prefix.
                }
                None | Some(Component::ParentDir) => {
                    stack.push(Component::ParentDir);
                }
                Some(Component::CurDir) => {}
            },
            other => stack.push(other),
        }
    }
    if stack.is_empty() {
        return PathBuf::from(".");
    }
    let mut cleaned = PathBuf::new();
    for comp in stack {
        cleaned.push(comp.as_os_str());
    }
    cleaned
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn strips_windows_verbatim_drive_and_unc_prefixes() {
        assert_eq!(
            strip_windows_verbatim_prefix(PathBuf::from(r"\\?\C:\Users\runneradmin\Temp")),
            PathBuf::from(r"C:\Users\runneradmin\Temp")
        );
        assert_eq!(
            strip_windows_verbatim_prefix(PathBuf::from(r"\\?\UNC\server\share\repo")),
            PathBuf::from(r"\\server\share\repo")
        );
    }
}

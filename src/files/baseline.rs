//! Content-fingerprinted `.sloplint-baseline.json` snapshots for legacy debt ratcheting.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::{
    FileDiagnostic,
    discovery::{canonicalize_dir, clean_lexical_path, strip_prefix_aware},
    hash::sha256_prefix16,
};

pub(crate) const BASELINE_VERSION: usize = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BaselineEntry {
    pub(crate) path: String,
    pub(crate) rule: String,
    pub(crate) fingerprint: String,
    pub(crate) count: usize,
    pub(crate) preview: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BaselineFile {
    pub(crate) version: usize,
    pub(crate) entries: Vec<BaselineEntry>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct BaselineSummary {
    pub(crate) suppressed: usize,
    pub(crate) stale: usize,
}

#[derive(Debug)]
pub(crate) struct BaselineFilterResult {
    pub(crate) active: Vec<FileDiagnostic>,
    pub(crate) summary: Option<BaselineSummary>,
}

#[derive(Debug)]
pub(crate) struct BaselineApplyOutcome {
    pub(crate) active: Vec<FileDiagnostic>,
    pub(crate) suppressed_count: usize,
    pub(crate) stale_count: usize,
}

/// Computes a stable content fingerprint for one diagnostic (`sha256(norm_line + "\0" + snippet)`).
pub(crate) fn compute_fingerprint(line_text: &str, snippet: &str) -> String {
    let norm = line_text.trim();
    let mut payload = Vec::with_capacity(norm.len() + 1 + snippet.len());
    payload.extend_from_slice(norm.as_bytes());
    payload.push(0);
    payload.extend_from_slice(snippet.as_bytes());
    format!("sha256:{}", sha256_prefix16(&payload))
}

/// Resolves a baseline path relative to `project_root` and rejects paths escaping outside it.
pub(crate) fn resolve_baseline_path(project_root: &Path, raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("baseline path cannot be empty".to_string());
    }
    let clean_root = canonicalize_dir(project_root);
    let candidate = Path::new(trimmed);
    let joined = if candidate.is_absolute() {
        clean_lexical_path(candidate.to_path_buf())
    } else {
        clean_lexical_path(clean_root.join(candidate))
    };
    if strip_prefix_aware(&clean_root, &joined).is_none() {
        return Err(format!(
            "baseline path `{raw}` resolves outside project root `{}`",
            clean_root.display()
        ));
    }
    Ok(joined)
}

/// Loads and strictly validates a `.sloplint-baseline.json` file.
pub(crate) fn load_baseline(path: &Path) -> Result<BaselineFile, String> {
    let raw = fs::read_to_string(path)
        .map_err(|err| format!("failed to read baseline `{}`: {err}", path.display()))?;
    parse_baseline_str(&raw).map_err(|err| format!("{}: {err}", path.display()))
}

pub(crate) fn parse_baseline_str(raw: &str) -> Result<BaselineFile, String> {
    let body = raw.strip_prefix('\u{FEFF}').unwrap_or(raw);
    let parsed: BaselineFile =
        serde_json::from_str(body).map_err(|err| format!("invalid baseline JSON: {err}"))?;
    if parsed.version != BASELINE_VERSION {
        return Err(format!(
            "unsupported baseline version `{}` (expected `{BASELINE_VERSION}`)",
            parsed.version
        ));
    }
    for (idx, entry) in parsed.entries.iter().enumerate() {
        if entry.path.is_empty() || entry.rule.is_empty() || entry.fingerprint.is_empty() {
            return Err(format!(
                "baseline entry #{idx} has empty path, rule, or fingerprint"
            ));
        }
        if entry.count == 0 {
            return Err(format!("baseline entry #{idx} must have positive `count`"));
        }
    }
    Ok(parsed)
}

/// Builds a deterministically sorted baseline snapshot from a batch of diagnostics.
pub(crate) fn build_baseline(diagnostics: &[FileDiagnostic]) -> BaselineFile {
    let mut map: BTreeMap<(String, String, String), (usize, String)> = BTreeMap::new();
    for item in diagnostics {
        insert_diagnostic(&mut map, item);
    }
    baseline_from_map(map)
}

fn insert_diagnostic(
    map: &mut BTreeMap<(String, String, String), (usize, String)>,
    item: &FileDiagnostic,
) {
    let fp = compute_fingerprint(&item.diagnostic.line_text, &item.diagnostic.snippet);
    let key = (item.repo_rel.clone(), item.diagnostic.rule.clone(), fp);
    let preview: String = item.diagnostic.snippet.chars().take(60).collect();
    map.entry(key)
        .and_modify(|(count, _)| *count += 1)
        .or_insert((1, preview));
}

fn baseline_from_map(map: BTreeMap<(String, String, String), (usize, String)>) -> BaselineFile {
    let entries = map
        .into_iter()
        .map(
            |((path, rule, fingerprint), (count, preview))| BaselineEntry {
                path,
                rule,
                fingerprint,
                count,
                preview,
            },
        )
        .collect();
    BaselineFile {
        version: BASELINE_VERSION,
        entries,
    }
}

/// Shrink-only baseline prune: keeps only entries still observed in `diagnostics`,
/// capped at their previously recorded counts so new issues are never absorbed.
pub(crate) fn prune_baseline(
    diagnostics: &[FileDiagnostic],
    existing: &BaselineFile,
) -> BaselineFile {
    let mut observed: HashMap<(String, String, String), usize> = HashMap::new();
    for item in diagnostics {
        let fp = compute_fingerprint(&item.diagnostic.line_text, &item.diagnostic.snippet);
        *observed
            .entry((item.repo_rel.clone(), item.diagnostic.rule.clone(), fp))
            .or_insert(0) += 1;
    }

    let mut entries = Vec::new();
    for entry in &existing.entries {
        let key = (
            entry.path.clone(),
            entry.rule.clone(),
            entry.fingerprint.clone(),
        );
        if let Some(&live_count) = observed.get(&key) {
            let kept = entry.count.min(live_count);
            if kept > 0 {
                entries.push(BaselineEntry {
                    path: entry.path.clone(),
                    rule: entry.rule.clone(),
                    fingerprint: entry.fingerprint.clone(),
                    count: kept,
                    preview: entry.preview.clone(),
                });
            }
        }
    }

    entries.sort_by(|a, b| {
        a.path
            .cmp(&b.path)
            .then_with(|| a.rule.cmp(&b.rule))
            .then_with(|| a.fingerprint.cmp(&b.fingerprint))
    });

    BaselineFile {
        version: BASELINE_VERSION,
        entries,
    }
}

/// Filters `diagnostics` against `baseline` using multiset `(path, rule, fingerprint)` deduction.
pub(crate) fn apply_baseline(
    diagnostics: Vec<FileDiagnostic>,
    baseline: &BaselineFile,
    scoped_repo_paths: Option<&HashSet<String>>,
) -> BaselineApplyOutcome {
    let mut remaining: HashMap<(String, String, String), usize> = HashMap::new();
    for entry in &baseline.entries {
        if let Some(scope) = scoped_repo_paths
            && !scope.contains(&entry.path)
        {
            continue;
        }
        *remaining
            .entry((
                entry.path.clone(),
                entry.rule.clone(),
                entry.fingerprint.clone(),
            ))
            .or_insert(0) += entry.count;
    }

    let mut active = Vec::new();
    let mut suppressed_count = 0usize;

    for item in diagnostics {
        let fp = compute_fingerprint(&item.diagnostic.line_text, &item.diagnostic.snippet);
        let key = (item.repo_rel.clone(), item.diagnostic.rule.clone(), fp);
        if let Some(rem) = remaining.get_mut(&key)
            && *rem > 0
        {
            *rem -= 1;
            suppressed_count += 1;
            continue;
        }
        active.push(item);
    }

    let stale_count = remaining.values().sum();
    BaselineApplyOutcome {
        active,
        suppressed_count,
        stale_count,
    }
}

/// Resolves, loads, and applies an explicit or configured baseline file.
///
/// Missing explicit `--baseline` files return an error; missing config-declared baseline files
/// return `Ok((diagnostics, None))` so a project can opt into `baseline` before its first snapshot.
pub(crate) fn apply_configured_baseline(
    project_root: &Path,
    explicit_path: Option<&Path>,
    configured_path: Option<&str>,
    diagnostics: Vec<FileDiagnostic>,
    scoped_repo_paths: Option<&HashSet<String>>,
) -> Result<BaselineFilterResult, String> {
    let explicit_str = explicit_path.map(|p| p.to_string_lossy().into_owned());
    let Some(raw) = explicit_str.as_deref().or(configured_path) else {
        return Ok(BaselineFilterResult {
            active: diagnostics,
            summary: None,
        });
    };

    let resolved = resolve_baseline_path(project_root, raw)?;
    if !resolved.exists() {
        if explicit_path.is_some() {
            return Err(format!("baseline file not found: `{}`", resolved.display()));
        }
        return Ok(BaselineFilterResult {
            active: diagnostics,
            summary: None,
        });
    }

    let baseline = load_baseline(&resolved)?;
    let applied = apply_baseline(diagnostics, &baseline, scoped_repo_paths);
    Ok(BaselineFilterResult {
        active: applied.active,
        summary: Some(BaselineSummary {
            suppressed: applied.suppressed_count,
            stale: applied.stale_count,
        }),
    })
}

/// Appends specific findings into an existing (or new) baseline file atomically.
pub(crate) fn append_to_baseline(path: &Path, items: &[&FileDiagnostic]) -> Result<usize, String> {
    let mut map: BTreeMap<(String, String, String), (usize, String)> = BTreeMap::new();
    if path.exists() {
        let existing = load_baseline(path)?;
        for e in existing.entries {
            map.entry((e.path, e.rule, e.fingerprint))
                .and_modify(|(count, _)| *count += e.count)
                .or_insert((e.count, e.preview));
        }
    }
    for item in items {
        insert_diagnostic(&mut map, item);
    }
    let file = baseline_from_map(map);
    write_baseline_atomic(path, &file)?;
    Ok(items.len())
}

/// Atomically writes `baseline` to `path`, verifying that any existing file at `path`
/// already conforms to the baseline schema before overwriting.
pub(crate) fn write_baseline_atomic(path: &Path, baseline: &BaselineFile) -> Result<(), String> {
    if path.exists() {
        load_baseline(path).map_err(|err| {
            format!(
                "refusing to overwrite `{}` because it is not a valid sloplint baseline ({err})",
                path.display()
            )
        })?;
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|err| {
            format!(
                "failed to create parent directory `{}`: {err}",
                parent.display()
            )
        })?;
    }

    let mut serialized = serde_json::to_string_pretty(baseline)
        .map_err(|err| format!("failed to serialize baseline: {err}"))?;
    serialized.push('\n');

    let tmp_name = format!(
        ".{}.tmp.{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("sloplint-baseline"),
        std::process::id()
    );
    let tmp_path = path.with_file_name(tmp_name);
    fs::write(&tmp_path, serialized).map_err(|err| {
        format!(
            "failed to write temp baseline `{}`: {err}",
            tmp_path.display()
        )
    })?;
    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!(
            "failed to replace baseline `{}`: {err}",
            path.display()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lint::{Diagnostic, Severity};

    #[test]
    fn resolve_baseline_path_rejects_escape_outside_project_root() {
        let root = std::env::temp_dir().join(format!("sloplint-base-root-{}", std::process::id()));
        fs::create_dir_all(&root).expect("create root");
        let err = resolve_baseline_path(&root, "../escaped.json").expect_err("must reject escape");
        assert!(err.contains("outside project root"), "{err}");
        let ok = resolve_baseline_path(&root, "nested/.sloplint-baseline.json")
            .expect("nested path inside root is allowed");
        assert!(ok.ends_with(".sloplint-baseline.json"));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn append_to_baseline_sums_duplicate_existing_entries_without_dropping_counts() {
        let dir = std::env::temp_dir().join(format!("sloplint-base-sum-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create dir");
        let path = dir.join(".sloplint-baseline.json");

        let fp = compute_fingerprint("构建/浏览器", "构建/浏览器");
        let initial = BaselineFile {
            version: BASELINE_VERSION,
            entries: vec![
                BaselineEntry {
                    path: "a.md".to_string(),
                    rule: "zh-slash".to_string(),
                    fingerprint: fp.clone(),
                    count: 2,
                    preview: "构建/浏览器".to_string(),
                },
                BaselineEntry {
                    path: "a.md".to_string(),
                    rule: "zh-slash".to_string(),
                    fingerprint: fp.clone(),
                    count: 1,
                    preview: "构建/浏览器".to_string(),
                },
            ],
        };
        write_baseline_atomic(&path, &initial).expect("write initial");

        let extra = FileDiagnostic {
            path: "a.md".to_string(),
            repo_rel: "a.md".to_string(),
            diagnostic: Diagnostic {
                rule: "zh-slash".to_string(),
                severity: Severity::Error,
                line: 10,
                col: 1,
                message: "m".to_string(),
                snippet: "构建/浏览器".to_string(),
                line_text: "构建/浏览器".to_string(),
            },
        };
        append_to_baseline(&path, &[&extra]).expect("append");
        let merged = load_baseline(&path).expect("reload");
        assert_eq!(merged.entries.len(), 1);
        assert_eq!(merged.entries[0].count, 4);
        assert_eq!(merged.entries[0].fingerprint, fp);

        let _ = fs::remove_dir_all(&dir);
    }
}

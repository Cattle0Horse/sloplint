//! Interactive false-positive triage (`sloplint tune`) with collocation clustering,
//! live blast-radius preview, and lossless `toml_edit` `.sloplint.toml` updates.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{BufRead, BufReader, Read, Write},
    path::Path,
};

use toml_edit::{Array, DocumentMut, Item, Table, value};

use crate::{
    config::{DEFAULT_BASELINE_FILE, DEFAULT_CONFIG_FILE, load_config},
    files::{
        CacheRunConfig, FileDiagnostic, IgnorePolicy,
        baseline::{append_to_baseline, apply_configured_baseline, resolve_baseline_path},
        collect_targets, lint_targets_cached,
    },
    lint::{
        BuiltinRule, DeclarativeMatcher, Diagnostic,
        cluster::{cluster_rule_hits, preview_impact, rank_allow_phrase_candidates},
    },
};

use super::{
    args::{TuneArgs, VERSION},
    init::STARTER_CONFIG,
    runner::{EXIT_ERROR, EXIT_OK},
};

pub(super) fn run_tune<R: Read, W: Write, E: Write>(
    args: &TuneArgs,
    cwd: &Path,
    stdin: R,
    stdin_is_terminal: bool,
    mut stdout: W,
    mut stderr: E,
) -> u8 {
    if !stdin_is_terminal {
        let _ = writeln!(
            stderr,
            "error: `sloplint tune` requires an interactive terminal (for non-interactive runs, use `sloplint check --stats` and edit `.sloplint.toml` directly)"
        );
        return EXIT_ERROR;
    }

    let mut loaded = match load_config(cwd, args.config_path.as_deref(), false) {
        Ok(loaded) => loaded,
        Err(err) => {
            let _ = writeln!(stderr, "error: {err}");
            return EXIT_ERROR;
        }
    };

    if let Err(err) = loaded.config.apply_rule_filters(&args.only_rules, &[]) {
        let _ = writeln!(stderr, "error: {err}");
        return EXIT_ERROR;
    }

    let target_config_path = if let Some(ref p) = loaded.path
        && !loaded.is_user_fallback
    {
        p.clone()
    } else {
        loaded.project_root.join(DEFAULT_CONFIG_FILE)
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
            enabled: !args.no_cache,
            binary_version: VERSION,
            only_rules: &args.only_rules,
            ignore_rules: &[],
        },
    ) {
        Ok(out) => out,
        Err(err) => {
            let _ = writeln!(stderr, "error: {err}");
            return EXIT_ERROR;
        }
    };

    let diagnostics = if !args.no_baseline {
        match apply_configured_baseline(
            &loaded.project_root,
            None,
            loaded.config.baseline.as_deref(),
            outcome.diagnostics,
            None,
        ) {
            Ok(filtered) => filtered.active,
            Err(err) => {
                let _ = writeln!(stderr, "error: {err}");
                return EXIT_ERROR;
            }
        }
    } else {
        outcome.diagnostics
    };

    if diagnostics.is_empty() {
        let _ = writeln!(
            stdout,
            "sloplint tune: 0 active findings across {} file(s); nothing to triage.",
            outcome.checked_files
        );
        return EXIT_OK;
    }

    let mut grouped: BTreeMap<String, Vec<&FileDiagnostic>> = BTreeMap::new();
    for item in &diagnostics {
        grouped
            .entry(item.diagnostic.rule.clone())
            .or_default()
            .push(item);
    }
    let mut rule_groups: Vec<(String, Vec<&FileDiagnostic>)> = grouped.into_iter().collect();
    rule_groups.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));

    let mut reader = BufReader::new(stdin);
    let mut changes_made = 0usize;

    for (rule_id, hits) in rule_groups {
        let diag_refs: Vec<&Diagnostic> = hits.iter().map(|h| &h.diagnostic).collect();
        let file_set: BTreeSet<&str> = hits.iter().map(|h| h.repo_rel.as_str()).collect();
        let clusters = cluster_rule_hits(&diag_refs);
        let candidates = rank_allow_phrase_candidates(&diag_refs, 5);

        let is_zh_slash = rule_id == BuiltinRule::ZhSlash.as_str();
        let custom_rule = loaded
            .config
            .resolved_rules
            .iter()
            .find(|r| r.id == rule_id);
        let supports_phrases = is_zh_slash || custom_rule.is_some();
        let supports_allow_words =
            custom_rule.is_some_and(|r| matches!(r.matcher, DeclarativeMatcher::Words { .. }));
        let case_sensitive = custom_rule.is_none_or(|r| match &r.matcher {
            DeclarativeMatcher::Words { case_sensitive, .. }
            | DeclarativeMatcher::Sequence { case_sensitive, .. } => *case_sensitive,
        });

        let common_dir = find_common_subdir(&file_set);

        let _ = writeln!(
            stdout,
            "\n=== Rule `{rule_id}` ({} hit(s) across {} file(s)) ===",
            hits.len(),
            file_set.len()
        );
        for cluster in clusters.iter().take(6) {
            let sample = &hits[cluster.sample_indices[0]];
            let _ = writeln!(
                stdout,
                "  {:>3}x  {}   ({}:{})",
                cluster.count, cluster.phrase, sample.path, sample.diagnostic.line
            );
        }

        if supports_phrases && !candidates.is_empty() {
            let _ = writeln!(stdout, "\nCandidate phrases to allow:");
            for (idx, cand) in candidates.iter().enumerate() {
                let _ = writeln!(
                    stdout,
                    "  [{}] \"{}\"  (covers {} hit(s))",
                    idx + 1,
                    cand.phrase,
                    cand.count
                );
            }
        }
        if let Some(ref dir_glob) = common_dir {
            let _ = writeln!(
                stdout,
                "  Note: all hits are inside `{dir_glob}` (press `f` to add to `[per-file-ignores]`)"
            );
        }

        let triage_ctx = TriageRuleCtx {
            rule_id: &rule_id,
            is_zh_slash,
            case_sensitive,
            hits: &hits,
            diag_refs: &diag_refs,
            target_config_path: &target_config_path,
        };

        loop {
            let mut prompt = String::from("Action: ");
            if supports_phrases {
                if !candidates.is_empty() {
                    prompt.push_str(&format!("[1-{}] preview phrase, ", candidates.len()));
                }
                prompt.push_str("[e] custom phrase, ");
            }
            if supports_allow_words {
                prompt.push_str("[a] allow word, ");
            }
            if common_dir.is_some() {
                prompt.push_str("[f] ignore dir, ");
            }
            prompt.push_str(
                "[b] baseline hits, [w] set warn, [d] disable rule, [s] skip, [q] quit > ",
            );
            let _ = write!(stdout, "{prompt}");
            let _ = stdout.flush();

            let Some(choice) = read_line_trimmed(&mut reader) else {
                break;
            };
            match choice.as_str() {
                "s" | "" => break,
                "q" => {
                    let _ = writeln!(
                        stdout,
                        "sloplint tune: stopped ({changes_made} change(s) saved)."
                    );
                    return EXIT_OK;
                }
                "w" => {
                    if let Err(err) = ensure_config_exists(&target_config_path).and_then(|()| {
                        upsert_toml_string(&target_config_path, &["rules"], &rule_id, "warn")
                    }) {
                        let _ = writeln!(stderr, "error: {err}");
                        return EXIT_ERROR;
                    }
                    let _ = writeln!(stdout, "  saved: [rules] {rule_id} = \"warn\"");
                    changes_made += 1;
                    break;
                }
                "d" => {
                    if let Err(err) = ensure_config_exists(&target_config_path).and_then(|()| {
                        upsert_toml_string(&target_config_path, &["rules"], &rule_id, "off")
                    }) {
                        let _ = writeln!(stderr, "error: {err}");
                        return EXIT_ERROR;
                    }
                    let _ = writeln!(stdout, "  saved: [rules] {rule_id} = \"off\"");
                    changes_made += 1;
                    break;
                }
                "f" if common_dir.is_some() => {
                    let dir_glob = common_dir.as_deref().unwrap();
                    if let Err(err) = ensure_config_exists(&target_config_path).and_then(|()| {
                        append_toml_string_array(
                            &target_config_path,
                            &["per-file-ignores"],
                            dir_glob,
                            &rule_id,
                        )
                    }) {
                        let _ = writeln!(stderr, "error: {err}");
                        return EXIT_ERROR;
                    }
                    let _ = writeln!(
                        stdout,
                        "  saved: [per-file-ignores] \"{dir_glob}\" += \"{rule_id}\""
                    );
                    changes_made += 1;
                    break;
                }
                "b" => {
                    let raw_rel = loaded
                        .config
                        .baseline
                        .as_deref()
                        .unwrap_or(DEFAULT_BASELINE_FILE);
                    let bpath = match resolve_baseline_path(&loaded.project_root, raw_rel) {
                        Ok(p) => p,
                        Err(err) => {
                            let _ = writeln!(stderr, "error: {err}");
                            return EXIT_ERROR;
                        }
                    };
                    if let Err(err) = append_to_baseline(&bpath, &hits) {
                        let _ = writeln!(stderr, "error: {err}");
                        return EXIT_ERROR;
                    }
                    if loaded.config.baseline.is_none()
                        && let Err(err) = ensure_config_exists(&target_config_path).and_then(|()| {
                            upsert_toml_string(&target_config_path, &[], "baseline", raw_rel)
                        })
                    {
                        let _ = writeln!(stderr, "error: {err}");
                        return EXIT_ERROR;
                    }
                    let _ = writeln!(
                        stdout,
                        "  saved: recorded {} hit(s) into `{raw_rel}`",
                        hits.len()
                    );
                    changes_made += 1;
                    break;
                }
                "a" if supports_allow_words => {
                    let _ = write!(stdout, "Word to remove from `{rule_id}` in this repo: ");
                    let _ = stdout.flush();
                    let Some(word) = read_line_trimmed(&mut reader) else {
                        break;
                    };
                    if word.is_empty() {
                        continue;
                    }
                    if let Err(err) = ensure_config_exists(&target_config_path).and_then(|()| {
                        append_toml_string_array(
                            &target_config_path,
                            &["override", &rule_id],
                            "allow-words",
                            &word,
                        )
                    }) {
                        let _ = writeln!(stderr, "error: {err}");
                        return EXIT_ERROR;
                    }
                    let _ = writeln!(
                        stdout,
                        "  saved: [override.{rule_id}] allow-words += \"{word}\""
                    );
                    changes_made += 1;
                    break;
                }
                "e" if supports_phrases => {
                    let _ = write!(stdout, "Custom phrase to allow: ");
                    let _ = stdout.flush();
                    let Some(phrase) = read_line_trimmed(&mut reader) else {
                        break;
                    };
                    if phrase.is_empty() {
                        continue;
                    }
                    if confirm_and_save_phrase(
                        &phrase,
                        &triage_ctx,
                        &mut reader,
                        &mut stdout,
                        &mut stderr,
                    ) {
                        changes_made += 1;
                        break;
                    }
                }
                other => {
                    if supports_phrases
                        && let Ok(num) = other.parse::<usize>()
                        && num >= 1
                        && num <= candidates.len()
                    {
                        let phrase = candidates[num - 1].phrase.clone();
                        if confirm_and_save_phrase(
                            &phrase,
                            &triage_ctx,
                            &mut reader,
                            &mut stdout,
                            &mut stderr,
                        ) {
                            changes_made += 1;
                            break;
                        }
                    } else {
                        let _ = writeln!(stdout, "  unrecognized choice `{other}`");
                    }
                }
            }
        }
    }

    let _ = writeln!(
        stdout,
        "\nsloplint tune: finished ({changes_made} change(s) saved)."
    );
    EXIT_OK
}

struct TriageRuleCtx<'a> {
    rule_id: &'a str,
    is_zh_slash: bool,
    case_sensitive: bool,
    hits: &'a [&'a FileDiagnostic],
    diag_refs: &'a [&'a Diagnostic],
    target_config_path: &'a Path,
}

fn confirm_and_save_phrase<R: BufRead, W: Write, E: Write>(
    phrase: &str,
    ctx: &TriageRuleCtx<'_>,
    reader: &mut R,
    stdout: &mut W,
    stderr: &mut E,
) -> bool {
    let impact = preview_impact(ctx.diag_refs, phrase, ctx.case_sensitive);
    let _ = writeln!(
        stdout,
        "\nPreview for allowing \"{phrase}\": suppresses {} / {} hit(s), keeps {} hit(s).",
        impact.suppressed_indices.len(),
        ctx.hits.len(),
        impact.remaining_indices.len()
    );
    if !impact.suppressed_indices.is_empty() {
        let _ = writeln!(stdout, "  Will suppress (sample):");
        for &idx in impact.suppressed_indices.iter().take(3) {
            let item = ctx.hits[idx];
            let _ = writeln!(
                stdout,
                "    {}:{}  {}",
                item.path,
                item.diagnostic.line,
                item.diagnostic.line_text.trim()
            );
        }
    }
    if !impact.remaining_indices.is_empty() {
        let _ = writeln!(stdout, "  Will still flag (sample):");
        for &idx in impact.remaining_indices.iter().take(3) {
            let item = ctx.hits[idx];
            let _ = writeln!(
                stdout,
                "    {}:{}  {}",
                item.path,
                item.diagnostic.line,
                item.diagnostic.line_text.trim()
            );
        }
    }

    let _ = write!(stdout, "Write to .sloplint.toml? [y/N] > ");
    let _ = stdout.flush();
    let Some(ans) = read_line_trimmed(reader) else {
        return false;
    };
    if !matches!(ans.to_ascii_lowercase().as_str(), "y" | "yes") {
        return false;
    }

    let key = if ctx.is_zh_slash {
        "allow"
    } else {
        "allow-phrases"
    };
    if let Err(err) = ensure_config_exists(ctx.target_config_path).and_then(|()| {
        append_toml_string_array(
            ctx.target_config_path,
            &["override", ctx.rule_id],
            key,
            phrase,
        )
    }) {
        let _ = writeln!(stderr, "error: {err}");
        return false;
    }
    let _ = writeln!(
        stdout,
        "  saved: [override.{}] {key} += \"{phrase}\"",
        ctx.rule_id
    );
    true
}

fn read_line_trimmed<R: BufRead>(reader: &mut R) -> Option<String> {
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) | Err(_) => None,
        Ok(_) => Some(line.trim().to_string()),
    }
}

fn find_common_subdir(files: &BTreeSet<&str>) -> Option<String> {
    let mut first_dir: Option<&str> = None;
    for path in files {
        let dir = path.rsplit_once('/').map(|(d, _)| d)?;
        if dir.is_empty() {
            return None;
        }
        match first_dir {
            None => first_dir = Some(dir),
            Some(prev) if prev == dir => {}
            Some(_) => return None,
        }
    }
    first_dir.map(|d| format!("{d}/**"))
}

fn ensure_config_exists(path: &Path) -> Result<(), String> {
    if !path.exists() {
        fs::write(path, STARTER_CONFIG)
            .map_err(|err| format!("failed to create `{}`: {err}", path.display()))?;
    }
    Ok(())
}

/// Lossless `toml_edit` string scalar upsert preserving existing comments and layout.
fn upsert_toml_string(
    path: &Path,
    table_path: &[&str],
    key: &str,
    val: &str,
) -> Result<(), String> {
    let content = fs::read_to_string(path)
        .map_err(|err| format!("failed to read `{}`: {err}", path.display()))?;
    let mut doc = content
        .parse::<DocumentMut>()
        .map_err(|err| format!("failed to parse `{}` for editing: {err}", path.display()))?;

    let table = ensure_table_path(doc.as_table_mut(), table_path)?;
    table[key] = value(val);

    fs::write(path, doc.to_string())
        .map_err(|err| format!("failed to write `{}`: {err}", path.display()))
}

/// Lossless `toml_edit` string-array append preserving existing comments and layout.
fn append_toml_string_array(
    path: &Path,
    table_path: &[&str],
    key: &str,
    item: &str,
) -> Result<(), String> {
    let content = fs::read_to_string(path)
        .map_err(|err| format!("failed to read `{}`: {err}", path.display()))?;
    let mut doc = content
        .parse::<DocumentMut>()
        .map_err(|err| format!("failed to parse `{}` for editing: {err}", path.display()))?;

    let table = ensure_table_path(doc.as_table_mut(), table_path)?;
    if let Some(existing) = table.get_mut(key) {
        if let Some(arr) = existing.as_array_mut() {
            if !arr.iter().any(|v| v.as_str() == Some(item)) {
                arr.push(item);
            }
        } else {
            return Err(format!(
                "existing key `{key}` in `.sloplint.toml` is not an array"
            ));
        }
    } else {
        let mut arr = Array::new();
        arr.push(item);
        table[key] = value(arr);
    }

    fs::write(path, doc.to_string())
        .map_err(|err| format!("failed to write `{}`: {err}", path.display()))
}

fn ensure_table_path<'a>(
    mut current: &'a mut Table,
    table_path: &[&str],
) -> Result<&'a mut Table, String> {
    for (idx, &seg) in table_path.iter().enumerate() {
        let is_intermediate = idx + 1 < table_path.len();
        if !current.contains_key(seg) {
            let mut tbl = Table::new();
            tbl.set_implicit(is_intermediate);
            current[seg] = Item::Table(tbl);
        }
        current = current[seg]
            .as_table_mut()
            .ok_or_else(|| format!("expected TOML table `{seg}`"))?;
    }
    Ok(current)
}

//! Strict dependency-free `.sloplint.toml` configuration parser, validator, and term resolver.

use std::{
    collections::{HashMap, HashSet},
    env, fs,
    path::{Path, PathBuf},
};

use ignore::overrides::OverrideBuilder;

use crate::lint::{
    BannedTerm, LintOptions, RuleId, parse_terms_dictionary,
    terms::{
        array_is_closed, parse_string_array, parse_term_assignment, parse_toml_key,
        parse_toml_string, strip_toml_comment,
    },
};

pub const DEFAULT_CONFIG_FILE: &str = ".sloplint.toml";
pub const SCHEMA_URL: &str =
    "https://raw.githubusercontent.com/Cattle0Horse/sloplint/main/schema/sloplint.schema.json";

/// Canonical top-level keys accepted in `.sloplint.toml` (locked in sync with JSON Schema).
#[doc(hidden)]
pub const SCHEMA_TOP_KEYS: &[&str] = &["include", "exclude", "skip-archived-decisions"];

/// Canonical top-level table sections accepted in `.sloplint.toml` (locked in sync with JSON Schema).
#[doc(hidden)]
pub const SCHEMA_TOP_TABLES: &[&str] = &[
    "rules",
    "zh-slash",
    "banned-terms",
    "list-semicolons",
    "forbid-cjk-comments",
    "per-file-ignores",
];

/// Canonical section headers (including nested tables) accepted in `.sloplint.toml`.
#[doc(hidden)]
pub const SCHEMA_ALL_TABLES: &[&str] = &[
    "rules",
    "zh-slash",
    "banned-terms",
    "banned-terms.terms",
    "list-semicolons",
    "forbid-cjk-comments",
    "per-file-ignores",
];

/// Canonical fixed keys inside each non-map table section (locked in sync with JSON Schema).
#[doc(hidden)]
pub const SCHEMA_SECTION_KEYS: &[(&str, &[&str])] = &[
    (
        "rules",
        &[
            "zh-slash",
            "zh-slash-mixed",
            "banned-terms",
            "list-semicolons",
            "forbid-cjk-comments",
        ],
    ),
    ("zh-slash", &["allow", "hint"]),
    (
        "banned-terms",
        &[
            "terms-files",
            "words",
            "allow-terms",
            "allow-phrases",
            "hint",
            "terms",
        ],
    ),
    ("list-semicolons", &["max", "hint"]),
    ("forbid-cjk-comments", &["paths", "hint"]),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub skip_archived_decisions: bool,
    pub rules: RulesConfig,
    pub zh_slash: ZhSlashConfig,
    pub banned_terms: BannedTermsConfig,
    pub list_semicolons: ListSemicolonsConfig,
    pub forbid_cjk_comments: ForbidCjkCommentsConfig,
    /// Per-file rule suppressions: `(relative_glob, ignored_rules)`.
    pub per_file_ignores: Vec<(String, Vec<RuleId>)>,
    /// Merged banned terms resolved from `terms-files`, `words`, inline `terms`, minus `allow-terms`.
    pub resolved_banned_terms: Vec<BannedTerm>,
    /// Merged superstring allow-phrases resolved from `terms-files` and `banned-terms.allow-phrases`.
    pub resolved_allow_phrases: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RulesConfig {
    pub zh_slash: bool,
    pub zh_slash_mixed: bool,
    pub banned_terms: bool,
    pub list_semicolons: bool,
    pub forbid_cjk_comments: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ZhSlashConfig {
    pub allow: Vec<String>,
    pub hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BannedTermsConfig {
    pub terms_files: Vec<String>,
    pub words: Vec<String>,
    pub allow_terms: Vec<String>,
    pub allow_phrases: Vec<String>,
    pub hint: Option<String>,
    pub terms: Vec<BannedTerm>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListSemicolonsConfig {
    pub max: usize,
    pub hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ForbidCjkCommentsConfig {
    pub paths: Vec<String>,
    pub hint: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            include: Vec::new(),
            exclude: Vec::new(),
            skip_archived_decisions: true,
            rules: RulesConfig {
                zh_slash: true,
                zh_slash_mixed: true,
                banned_terms: true,
                list_semicolons: true,
                forbid_cjk_comments: false,
            },
            zh_slash: ZhSlashConfig::default(),
            banned_terms: BannedTermsConfig::default(),
            list_semicolons: ListSemicolonsConfig { max: 2, hint: None },
            forbid_cjk_comments: ForbidCjkCommentsConfig::default(),
            per_file_ignores: Vec::new(),
            resolved_banned_terms: Vec::new(),
            resolved_allow_phrases: Vec::new(),
        }
    }
}

impl Config {
    pub fn to_lint_options(&self, forbid_cjk_for_file: bool) -> LintOptions {
        LintOptions {
            zh_slash: self.rules.zh_slash,
            zh_slash_mixed: self.rules.zh_slash_mixed,
            zh_slash_allow: self.zh_slash.allow.clone(),
            banned_terms: self.rules.banned_terms,
            banned_terms_list: self.resolved_banned_terms.clone(),
            banned_terms_allow_phrases: self.resolved_allow_phrases.clone(),
            list_semicolons: self.rules.list_semicolons,
            list_semicolons_max: self.list_semicolons.max,
            forbid_cjk_comments: forbid_cjk_for_file,
            skip_archived_decisions: self.skip_archived_decisions,
        }
    }

    /// Returns the effective false-positive hint for `rule`:
    /// custom non-empty override when configured, `None` when explicitly set to `""`,
    /// or the built-in default hint when omitted.
    #[must_use]
    pub fn effective_hint(&self, rule: RuleId) -> Option<&str> {
        let configured = match rule {
            RuleId::ZhSlash => self.zh_slash.hint.as_deref(),
            RuleId::BannedTerms => self.banned_terms.hint.as_deref(),
            RuleId::ListSemicolons => self.list_semicolons.hint.as_deref(),
            RuleId::ForbidCjkComments => self.forbid_cjk_comments.hint.as_deref(),
        };
        match configured {
            Some(raw) if raw.trim().is_empty() => None,
            Some(custom) => Some(custom),
            None => Some(rule.false_positive_hint()),
        }
    }

    pub fn apply_rule_filters(&mut self, only: &[RuleId], ignored: &[RuleId]) {
        if !only.is_empty() {
            self.rules.zh_slash = only.contains(&RuleId::ZhSlash);
            self.rules.banned_terms = only.contains(&RuleId::BannedTerms);
            self.rules.list_semicolons = only.contains(&RuleId::ListSemicolons);
            self.rules.forbid_cjk_comments = only.contains(&RuleId::ForbidCjkComments);
        }
        for rule in ignored {
            match rule {
                RuleId::ZhSlash => self.rules.zh_slash = false,
                RuleId::BannedTerms => self.rules.banned_terms = false,
                RuleId::ListSemicolons => self.rules.list_semicolons = false,
                RuleId::ForbidCjkComments => self.rules.forbid_cjk_comments = false,
            }
        }
    }

    /// Resolves `terms-files` (resolved relative to `base_dir`, following symlinks),
    /// `words`, inline `terms`, and `allow-phrases` while applying `allow-terms` exemptions
    /// in linear time. Later entries override earlier notes.
    pub fn resolve_banned_terms(&mut self, base_dir: &Path) -> Result<(), String> {
        let mut merged: Vec<BannedTerm> = Vec::new();
        let mut index_by_term: HashMap<String, usize> = HashMap::new();
        let mut merged_phrases: Vec<String> = Vec::new();
        let mut seen_phrases: HashSet<String> = HashSet::new();

        for raw_path in &self.banned_terms.terms_files {
            let trimmed = raw_path.trim();
            if trimmed.is_empty() {
                return Err("banned-terms.terms-files cannot contain empty paths".to_string());
            }
            let file_path = Path::new(trimmed);
            let full_path = if file_path.is_absolute() {
                file_path.to_path_buf()
            } else {
                base_dir.join(file_path)
            };
            let raw = fs::read_to_string(&full_path).map_err(|err| {
                format!("failed to read banned-terms.terms-files entry `{raw_path}`: {err}")
            })?;
            let dict = parse_terms_dictionary(&raw)
                .map_err(|err| format!("invalid terms file `{raw_path}`: {err}"))?;
            for entry in dict.terms {
                upsert_term(&mut merged, &mut index_by_term, entry, true);
            }
            for phrase in dict.allow_phrases {
                if seen_phrases.insert(phrase.clone()) {
                    merged_phrases.push(phrase);
                }
            }
        }

        for word in &self.banned_terms.words {
            upsert_term(
                &mut merged,
                &mut index_by_term,
                BannedTerm {
                    term: word.clone(),
                    note: None,
                },
                false,
            );
        }

        for entry in &self.banned_terms.terms {
            upsert_term(&mut merged, &mut index_by_term, entry.clone(), true);
        }

        for phrase in &self.banned_terms.allow_phrases {
            if seen_phrases.insert(phrase.clone()) {
                merged_phrases.push(phrase.clone());
            }
        }

        if !self.banned_terms.allow_terms.is_empty() {
            let allowed: HashSet<&str> = self
                .banned_terms
                .allow_terms
                .iter()
                .map(String::as_str)
                .collect();
            merged.retain(|entry| !allowed.contains(entry.term.as_str()));
        }

        self.resolved_banned_terms = merged;
        self.resolved_allow_phrases = merged_phrases;
        Ok(())
    }
}

fn upsert_term(
    merged: &mut Vec<BannedTerm>,
    index_by_term: &mut HashMap<String, usize>,
    entry: BannedTerm,
    overwrite_note: bool,
) {
    if let Some(&pos) = index_by_term.get(&entry.term) {
        if overwrite_note {
            merged[pos].note = entry.note;
        }
    } else {
        let pos = merged.len();
        index_by_term.insert(entry.term.clone(), pos);
        merged.push(entry);
    }
}

#[derive(Debug, Clone)]
pub struct LoadedConfig {
    pub path: Option<PathBuf>,
    /// Root directory against which relative config globs (`include`, `exclude`,
    /// `forbid-cjk-comments.paths`, `per-file-ignores`) are evaluated.
    pub project_root: PathBuf,
    pub is_user_fallback: bool,
    pub has_schema_header: bool,
    pub config: Config,
}

/// Discovers `.sloplint.toml` by walking upward from `cwd` (stopping after the `.git`
/// repo root and before `$HOME`), falling back to user-level config only when no
/// project config exists (project config completely shadows user config, never merges).
pub fn load_config(
    cwd: &Path,
    explicit_path: Option<&Path>,
    no_config: bool,
) -> Result<LoadedConfig, String> {
    if no_config {
        return Ok(LoadedConfig {
            path: None,
            project_root: cwd.to_path_buf(),
            is_user_fallback: false,
            has_schema_header: false,
            config: Config::default(),
        });
    }

    let (path, project_root, is_user_fallback) = match explicit_path {
        Some(p) => {
            let resolved = if p.is_absolute() {
                p.to_path_buf()
            } else {
                cwd.join(p)
            };
            if !resolved.is_file() {
                return Err(format!("config file not found: `{}`", resolved.display()));
            }
            let parent = resolved
                .parent()
                .filter(|d| !d.as_os_str().is_empty())
                .unwrap_or(cwd);
            let root = if is_ancestor_path(parent, cwd) {
                parent.to_path_buf()
            } else {
                cwd.to_path_buf()
            };
            (resolved, root, false)
        }
        None => {
            if let Some(project_path) = find_project_config_upward(cwd) {
                let root = project_path
                    .parent()
                    .filter(|d| !d.as_os_str().is_empty())
                    .unwrap_or(cwd)
                    .to_path_buf();
                (project_path, root, false)
            } else if let Some(user_path) = find_user_fallback_config() {
                (user_path, cwd.to_path_buf(), true)
            } else {
                return Ok(LoadedConfig {
                    path: None,
                    project_root: cwd.to_path_buf(),
                    is_user_fallback: false,
                    has_schema_header: false,
                    config: Config::default(),
                });
            }
        }
    };

    let content = fs::read_to_string(&path)
        .map_err(|err| format!("failed to read `{}`: {err}", path.display()))?;
    let has_schema_header = content
        .lines()
        .take(5)
        .any(|line| line.trim_start().starts_with("#:schema "));
    let mut config =
        parse_config_str(&content).map_err(|err| format!("{}: {err}", path.display()))?;
    validate_config_globs(&project_root, &config)
        .map_err(|err| format!("{}: {err}", path.display()))?;

    let base_dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(cwd);
    config
        .resolve_banned_terms(base_dir)
        .map_err(|err| format!("{}: {err}", path.display()))?;

    Ok(LoadedConfig {
        path: Some(path),
        project_root,
        is_user_fallback,
        has_schema_header,
        config,
    })
}

/// Walks upward from `start` looking for `.sloplint.toml`.
/// Stops AFTER checking the directory containing `.git` (closed boundary) and
/// BEFORE checking `$HOME` / `%USERPROFILE%` (open boundary, so `~/.sloplint.toml`
/// always acts as user fallback rather than project config).
pub(crate) fn find_project_config_upward(start: &Path) -> Option<PathBuf> {
    let home = env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(PathBuf::from);

    let mut current = Some(start);
    while let Some(dir) = current {
        if let Some(ref home_dir) = home
            && paths_equal_aware(dir, home_dir)
        {
            break;
        }

        let candidate = dir.join(DEFAULT_CONFIG_FILE);
        if candidate.is_file() {
            return Some(candidate);
        }

        if dir.join(".git").exists() {
            break;
        }

        current = dir.parent();
    }
    None
}

fn find_user_fallback_config() -> Option<PathBuf> {
    if let Some(explicit) = env::var_os("SLOPLINT_USER_CONFIG")
        && !explicit.is_empty()
    {
        let p = PathBuf::from(explicit);
        return p.is_file().then_some(p);
    }

    let mut candidates = Vec::new();
    if let Some(xdg) = env::var_os("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        candidates.push(PathBuf::from(xdg).join("sloplint").join("sloplint.toml"));
    }

    if let Some(home) = env::var_os("HOME").or_else(|| env::var_os("USERPROFILE"))
        && !home.is_empty()
    {
        let home_dir = PathBuf::from(home);
        candidates.push(
            home_dir
                .join(".config")
                .join("sloplint")
                .join("sloplint.toml"),
        );
        if let Some(appdata) = env::var_os("APPDATA")
            && !appdata.is_empty()
        {
            candidates.push(
                PathBuf::from(appdata)
                    .join("sloplint")
                    .join("sloplint.toml"),
            );
        }
        candidates.push(home_dir.join(DEFAULT_CONFIG_FILE));
    }

    candidates.into_iter().find(|path| path.is_file())
}

fn paths_equal_aware(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    if let (Ok(ca), Ok(cb)) = (fs::canonicalize(a), fs::canonicalize(b))
        && ca == cb
    {
        return true;
    }
    if cfg!(windows) {
        a.to_string_lossy()
            .replace('\\', "/")
            .trim_end_matches('/')
            .eq_ignore_ascii_case(b.to_string_lossy().replace('\\', "/").trim_end_matches('/'))
    } else {
        false
    }
}

fn is_ancestor_path(ancestor: &Path, child: &Path) -> bool {
    if child.starts_with(ancestor) {
        return true;
    }
    if let (Ok(ca), Ok(cc)) = (fs::canonicalize(ancestor), fs::canonicalize(child))
        && cc.starts_with(&ca)
    {
        return true;
    }
    if cfg!(windows) {
        let a = ancestor
            .to_string_lossy()
            .replace('\\', "/")
            .to_ascii_lowercase();
        let a = a.trim_end_matches('/');
        let c = child
            .to_string_lossy()
            .replace('\\', "/")
            .to_ascii_lowercase();
        let c = c.trim_end_matches('/');
        c == a || c.starts_with(&format!("{a}/"))
    } else {
        false
    }
}

pub fn validate_config_globs(cwd: &Path, config: &Config) -> Result<(), String> {
    for (field, list) in [
        ("include", &config.include),
        ("exclude", &config.exclude),
        (
            "forbid-cjk-comments.paths",
            &config.forbid_cjk_comments.paths,
        ),
    ] {
        validate_glob_slice(cwd, field, list)?;
    }

    let pfi_patterns: Vec<String> = config
        .per_file_ignores
        .iter()
        .map(|(pat, _)| pat.clone())
        .collect();
    validate_glob_slice(cwd, "per-file-ignores", &pfi_patterns)?;

    Ok(())
}

fn validate_glob_slice(cwd: &Path, field: &str, list: &[String]) -> Result<(), String> {
    let mut builder = OverrideBuilder::new(cwd);
    for pattern in list {
        let normalized = pattern.replace('\\', "/");
        let trimmed = normalized.trim_start_matches("./").trim_end_matches('/');
        if trimmed.is_empty() {
            return Err(format!("empty glob pattern in `{field}`"));
        }
        builder
            .add(&format!("/{}", trimmed.trim_start_matches('/')))
            .map_err(|err| format!("invalid glob `{pattern}` in `{field}`: {err}"))?;
    }
    builder
        .build()
        .map_err(|err| format!("invalid glob list in `{field}`: {err}"))?;
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
enum TomlValue {
    Bool(bool),
    Int(usize),
    Str(String),
    StringArray(Vec<String>),
}

/// Parses a strict subset of TOML tailored to `.sloplint.toml`, rejecting unknown tables,
/// unknown keys, and duplicate tables or keys.
pub fn parse_config_str(input: &str) -> Result<Config, String> {
    let mut config = Config::default();
    let mut section = String::new();
    let mut seen_tables: HashSet<String> = HashSet::new();
    let mut seen_keys: HashSet<(String, String)> = HashSet::new();

    let lines: Vec<&str> = input
        .strip_prefix('\u{FEFF}')
        .unwrap_or(input)
        .lines()
        .collect();

    let mut idx = 0;
    while idx < lines.len() {
        let line_no = idx + 1;
        let stripped = strip_toml_comment(lines[idx]).trim();
        if stripped.is_empty() {
            idx += 1;
            continue;
        }

        if stripped.starts_with('[') {
            if !stripped.ends_with(']') || stripped.starts_with("[[") {
                return Err(format!("line {line_no}: invalid table header `{stripped}`"));
            }
            let name = stripped[1..stripped.len() - 1].trim();
            if !SCHEMA_ALL_TABLES.contains(&name) {
                let hint = format_did_you_mean(name, SCHEMA_ALL_TABLES);
                return Err(format!(
                    "line {line_no}: unknown configuration table `[{name}]`{hint}"
                ));
            }
            if !seen_tables.insert(name.to_string()) {
                return Err(format!(
                    "line {line_no}: duplicate configuration table `[{name}]`"
                ));
            }
            section = name.to_string();
            idx += 1;
            continue;
        }

        if section == "banned-terms.terms" {
            let (term, note) = parse_term_assignment(stripped, line_no)?;
            if !seen_keys.insert((section.clone(), term.clone())) {
                return Err(format!(
                    "line {line_no}: duplicate term `{term}` in `[banned-terms.terms]`"
                ));
            }
            config.banned_terms.terms.push(BannedTerm { term, note });
            idx += 1;
            continue;
        }

        if section == "per-file-ignores" {
            let (glob, rest) = parse_toml_key(stripped, line_no)?;
            if glob.trim().is_empty() {
                return Err(format!(
                    "line {line_no}: empty glob key in `[per-file-ignores]`"
                ));
            }
            let rest = rest.trim_start();
            let Some(after_eq) = rest.strip_prefix('=') else {
                return Err(format!(
                    "line {line_no}: expected `=` after glob `{glob}` in `[per-file-ignores]`"
                ));
            };
            let rhs = collect_multiline_rhs(&lines, &mut idx, after_eq.trim(), &glob, line_no)?;
            if !seen_keys.insert((section.clone(), glob.clone())) {
                return Err(format!(
                    "line {line_no}: duplicate glob `{glob}` in `[per-file-ignores]`"
                ));
            }
            let value = parse_toml_value(&rhs, line_no)?;
            let TomlValue::StringArray(raw_rules) = value else {
                return Err(format!(
                    "line {line_no}: `per-file-ignores.{glob}` must be an array of rule IDs"
                ));
            };
            if raw_rules.is_empty() {
                return Err(format!(
                    "line {line_no}: `per-file-ignores.{glob}` cannot be empty"
                ));
            }
            let mut rules = Vec::with_capacity(raw_rules.len());
            for raw_rule in raw_rules {
                let rule = RuleId::parse(&raw_rule).ok_or_else(|| {
                    let hint = format_did_you_mean(&raw_rule, RuleId::ALL_NAMES);
                    format!(
                        "line {line_no}: unknown rule `{raw_rule}` in `[per-file-ignores]`{hint}"
                    )
                })?;
                if !rules.contains(&rule) {
                    rules.push(rule);
                }
            }
            config.per_file_ignores.push((glob, rules));
            idx += 1;
            continue;
        }

        let Some((raw_key, raw_rhs)) = stripped.split_once('=') else {
            return Err(format!("line {line_no}: expected `key = value` assignment"));
        };
        let key = raw_key.trim();
        let rhs = collect_multiline_rhs(&lines, &mut idx, raw_rhs.trim(), key, line_no)?;

        if !seen_keys.insert((section.clone(), key.to_string())) {
            let full_key = if section.is_empty() {
                key.to_string()
            } else {
                format!("{section}.{key}")
            };
            return Err(format!(
                "line {line_no}: duplicate configuration key `{full_key}`"
            ));
        }

        let value = parse_toml_value(&rhs, line_no)?;
        apply_setting(&mut config, &section, key, value, line_no)?;
        idx += 1;
    }

    Ok(config)
}

fn collect_multiline_rhs(
    lines: &[&str],
    idx: &mut usize,
    initial_rhs: &str,
    key: &str,
    line_no: usize,
) -> Result<String, String> {
    let mut rhs = initial_rhs.to_string();
    if rhs.starts_with('[') && !array_is_closed(&rhs) {
        loop {
            *idx += 1;
            if *idx >= lines.len() {
                return Err(format!("line {line_no}: unterminated array for `{key}`"));
            }
            let next_part = strip_toml_comment(lines[*idx]).trim();
            if !next_part.is_empty() {
                rhs.push(' ');
                rhs.push_str(next_part);
            }
            if array_is_closed(&rhs) {
                break;
            }
        }
    }
    Ok(rhs)
}

fn apply_setting(
    config: &mut Config,
    section: &str,
    key: &str,
    value: TomlValue,
    line_no: usize,
) -> Result<(), String> {
    let full_key = if section.is_empty() {
        key.to_string()
    } else {
        format!("{section}.{key}")
    };

    let expect_bool = |v: TomlValue| match v {
        TomlValue::Bool(b) => Ok(b),
        _ => Err(format!("line {line_no}: `{full_key}` must be a boolean")),
    };
    let expect_int = |v: TomlValue| match v {
        TomlValue::Int(n) => Ok(n),
        _ => Err(format!(
            "line {line_no}: `{full_key}` must be a non-negative integer"
        )),
    };
    let expect_string = |v: TomlValue| match v {
        TomlValue::Str(s) => Ok(s),
        _ => Err(format!("line {line_no}: `{full_key}` must be a string")),
    };
    let expect_array = |v: TomlValue| match v {
        TomlValue::StringArray(arr) => Ok(arr),
        _ => Err(format!(
            "line {line_no}: `{full_key}` must be an array of strings"
        )),
    };
    let expect_non_empty_array = |v: TomlValue| -> Result<Vec<String>, String> {
        let arr = expect_array(v)?;
        if arr.iter().any(|item| item.is_empty()) {
            return Err(format!(
                "line {line_no}: `{full_key}` cannot contain empty strings"
            ));
        }
        Ok(arr)
    };

    match (section, key) {
        ("", "include") => config.include = expect_array(value)?,
        ("", "exclude") => config.exclude = expect_array(value)?,
        ("", "skip-archived-decisions") => config.skip_archived_decisions = expect_bool(value)?,
        ("rules", "zh-slash") => config.rules.zh_slash = expect_bool(value)?,
        ("rules", "zh-slash-mixed") => config.rules.zh_slash_mixed = expect_bool(value)?,
        ("rules", "banned-terms") => config.rules.banned_terms = expect_bool(value)?,
        ("rules", "list-semicolons") => config.rules.list_semicolons = expect_bool(value)?,
        ("rules", "forbid-cjk-comments") => {
            config.rules.forbid_cjk_comments = expect_bool(value)?;
        }
        ("zh-slash", "allow") => config.zh_slash.allow = expect_non_empty_array(value)?,
        ("zh-slash", "hint") => config.zh_slash.hint = Some(expect_string(value)?),
        ("banned-terms", "terms-files") => {
            config.banned_terms.terms_files = expect_non_empty_array(value)?;
        }
        ("banned-terms", "words") => config.banned_terms.words = expect_non_empty_array(value)?,
        ("banned-terms", "allow-terms") => {
            config.banned_terms.allow_terms = expect_non_empty_array(value)?;
        }
        ("banned-terms", "allow-phrases") => {
            config.banned_terms.allow_phrases = expect_non_empty_array(value)?;
        }
        ("banned-terms", "hint") => config.banned_terms.hint = Some(expect_string(value)?),
        ("list-semicolons", "max") => config.list_semicolons.max = expect_int(value)?,
        ("list-semicolons", "hint") => config.list_semicolons.hint = Some(expect_string(value)?),
        ("forbid-cjk-comments", "paths") => {
            config.forbid_cjk_comments.paths = expect_array(value)?;
        }
        ("forbid-cjk-comments", "hint") => {
            config.forbid_cjk_comments.hint = Some(expect_string(value)?);
        }
        _ => {
            let candidates: &[&str] = if section.is_empty() {
                SCHEMA_TOP_KEYS
            } else {
                SCHEMA_SECTION_KEYS
                    .iter()
                    .find(|(sec, _)| *sec == section)
                    .map_or(&[], |(_, keys)| *keys)
            };
            let hint = format_did_you_mean(key, candidates);
            return Err(format!(
                "line {line_no}: unknown configuration key `{full_key}`{hint}"
            ));
        }
    }
    Ok(())
}

fn parse_toml_value(raw: &str, line_no: usize) -> Result<TomlValue, String> {
    if raw == "true" {
        return Ok(TomlValue::Bool(true));
    }
    if raw == "false" {
        return Ok(TomlValue::Bool(false));
    }
    if raw.starts_with('"') || raw.starts_with('\'') {
        let (parsed, trailing) = parse_toml_string(raw, line_no)?;
        if !trailing.trim().is_empty() {
            return Err(format!(
                "line {line_no}: unexpected trailing content `{}`",
                trailing.trim()
            ));
        }
        return Ok(TomlValue::Str(parsed));
    }
    if raw.starts_with('[') {
        if !raw.ends_with(']') {
            return Err(format!("line {line_no}: malformed array `{raw}`"));
        }
        let inner = &raw[1..raw.len() - 1];
        return parse_string_array(inner, line_no).map(TomlValue::StringArray);
    }
    if let Ok(num) = raw.parse::<usize>() {
        return Ok(TomlValue::Int(num));
    }
    Err(format!("line {line_no}: unsupported value `{raw}`"))
}

/// Returns `" (did you mean `<candidate>`?)"` when `input` is close to a known candidate.
pub(crate) fn format_did_you_mean(input: &str, candidates: &[&str]) -> String {
    suggest_closest(input, candidates)
        .map(|best| format!(" (did you mean `{best}`?)"))
        .unwrap_or_default()
}

pub(crate) fn suggest_closest<'a>(input: &str, candidates: &[&'a str]) -> Option<&'a str> {
    let max_dist = if input.len() <= 4 { 1 } else { 3 };
    let mut best: Option<(&'a str, usize)> = None;
    for &candidate in candidates {
        let dist = edit_distance(input, candidate);
        if dist <= max_dist && best.is_none_or(|(_, best_dist)| dist < best_dist) {
            best = Some((candidate, dist));
        }
    }
    best.map(|(cand, _)| cand)
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a_chars: Vec<char> = a.chars().collect();
    let b_chars: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b_chars.len()).collect();
    let mut curr = vec![0; b_chars.len() + 1];
    for (i, &ac) in a_chars.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &bc) in b_chars.iter().enumerate() {
            let cost = usize::from(ac != bc);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[b_chars.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_full_multiline_config_with_terms_files_inline_terms_and_per_file_ignores() {
        let src = r#"
#:schema https://raw.githubusercontent.com/Cattle0Horse/sloplint/main/schema/sloplint.schema.json
exclude = [
  "src/content/**", # blog posts
  'vendor/**',
]
skip-archived-decisions = false

[rules]
zh-slash = true
zh-slash-mixed = false
forbid-cjk-comments = true

[banned-terms]
terms-files = ["./terms/a.toml", "./terms/b.toml"]
allow-terms = ["秒级"]
allow-phrases = ["悬浮卡片"]
hint = "误报请补入 dotfiles 词库"

[banned-terms.terms]
"演示站" = "个人博客"
"切月" = ""

[list-semicolons]
max = 3
hint = ""

[forbid-cjk-comments]
paths = ["src/**"]

[per-file-ignores]
"docs/legacy/**" = ["zh-slash", "list-semicolons"]
"#;
        let cfg = parse_config_str(src).expect("valid config");
        assert_eq!(cfg.exclude, vec!["src/content/**", "vendor/**"]);
        assert!(!cfg.skip_archived_decisions);
        assert!(!cfg.rules.zh_slash_mixed);
        assert!(cfg.rules.forbid_cjk_comments);
        assert_eq!(
            cfg.banned_terms.terms_files,
            vec!["./terms/a.toml", "./terms/b.toml"]
        );
        assert_eq!(cfg.banned_terms.allow_terms, vec!["秒级"]);
        assert_eq!(cfg.banned_terms.allow_phrases, vec!["悬浮卡片"]);
        assert_eq!(
            cfg.effective_hint(RuleId::BannedTerms),
            Some("误报请补入 dotfiles 词库")
        );
        assert_eq!(cfg.effective_hint(RuleId::ListSemicolons), None);
        assert!(cfg.effective_hint(RuleId::ZhSlash).is_some());
        assert_eq!(
            cfg.banned_terms.terms,
            vec![
                BannedTerm::new("演示站", Some("个人博客")),
                BannedTerm::new("切月", None::<&str>),
            ]
        );
        assert_eq!(cfg.list_semicolons.max, 3);
        assert_eq!(cfg.forbid_cjk_comments.paths, vec!["src/**"]);
        assert_eq!(
            cfg.per_file_ignores,
            vec![(
                "docs/legacy/**".to_string(),
                vec![RuleId::ZhSlash, RuleId::ListSemicolons]
            )]
        );
    }

    #[test]
    fn rejects_unknown_duplicate_and_empty_config_entries_with_suggestions() {
        let err = parse_config_str("[rules]\nzh_slash = true\n").expect_err("typo rejected");
        assert!(err.contains("did you mean `zh-slash`"), "{err}");

        let err = parse_config_str("[rule]\nzh-slash = true\n").expect_err("table typo rejected");
        assert!(err.contains("did you mean `rules`"), "{err}");

        assert!(parse_config_str("[rules]\nzh-slash = true\n[rules]\n").is_err());
        assert!(parse_config_str("[rules]\nzh-slash = true\nzh-slash = false\n").is_err());
        assert!(parse_config_str("[banned-terms]\nwords = [\"\"]\n").is_err());
        assert!(parse_config_str("[banned-terms]\nhint = true\n").is_err());
        assert!(parse_config_str("[list-semicolons]\nmax = true\n").is_err());
    }
}

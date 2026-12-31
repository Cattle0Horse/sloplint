//! `.sloplint.toml` configuration parser (`serde` + `toml`), validator, and rule pack resolver.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    env, fs,
    path::{Path, PathBuf},
};

use ignore::overrides::OverrideBuilder;
use serde::Deserialize;

use crate::lint::{
    BuiltinRule, DeclarativeMatcher, DeclarativeRule, FailOn, RULE_SUPPRESSION_REASON,
    RULE_UNUSED_SUPPRESSION, Severity, SuppressionPolicy, parse_rules_file,
    rule_pack::{RawDeclarativeRule, format_did_you_mean},
    test_declarative_rule,
};

pub const DEFAULT_CONFIG_FILE: &str = ".sloplint.toml";
pub const DEFAULT_BASELINE_FILE: &str = ".sloplint-baseline.json";
pub const SCHEMA_URL: &str =
    "https://raw.githubusercontent.com/Cattle0Horse/sloplint/main/schema/sloplint.schema.json";

/// Canonical top-level keys accepted in `.sloplint.toml` (locked in sync with JSON Schema).
#[doc(hidden)]
pub const SCHEMA_TOP_KEYS: &[&str] = &[
    "include",
    "exclude",
    "respect-gitignore",
    "baseline",
    "cache",
    "fail-on",
    "rule-files",
];

/// Canonical top-level table sections accepted in `.sloplint.toml` (locked in sync with JSON Schema).
#[doc(hidden)]
pub const SCHEMA_TOP_TABLES: &[&str] = &[
    "suppressions",
    "rules",
    "override",
    "per-file-ignores",
    "rule",
];

/// Canonical fixed keys inside non-map top-level table sections (locked in sync with JSON Schema).
#[doc(hidden)]
pub const SCHEMA_SECTION_KEYS: &[(&str, &[&str])] = &[(
    "suppressions",
    &["require-reason", "unused", "hotspot-threshold"],
)];

/// Canonical keys accepted inside `[override.<rule-id>]` (locked in sync with JSON Schema).
#[doc(hidden)]
pub const SCHEMA_OVERRIDE_KEYS: &[&str] = &[
    "mixed",
    "allow",
    "max",
    "paths",
    "allow-words",
    "allow-phrases",
    "unless",
    "hint",
    "agent-hint",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltinSeverities {
    pub zh_slash: Severity,
    pub list_semicolons: Severity,
    pub forbid_cjk_comments: Severity,
    pub chat_artifacts: Severity,
    pub elision_comments: Severity,
}

impl Default for BuiltinSeverities {
    fn default() -> Self {
        Self {
            zh_slash: BuiltinRule::ZhSlash.default_severity(),
            list_semicolons: BuiltinRule::ListSemicolons.default_severity(),
            forbid_cjk_comments: BuiltinRule::ForbidCjkComments.default_severity(),
            chat_artifacts: BuiltinRule::ChatArtifacts.default_severity(),
            elision_comments: BuiltinRule::ElisionComments.default_severity(),
        }
    }
}

impl BuiltinSeverities {
    pub fn get(&self, rule: BuiltinRule) -> Severity {
        match rule {
            BuiltinRule::ZhSlash => self.zh_slash,
            BuiltinRule::ListSemicolons => self.list_semicolons,
            BuiltinRule::ForbidCjkComments => self.forbid_cjk_comments,
            BuiltinRule::ChatArtifacts => self.chat_artifacts,
            BuiltinRule::ElisionComments => self.elision_comments,
        }
    }

    pub fn set(&mut self, rule: BuiltinRule, severity: Severity) {
        match rule {
            BuiltinRule::ZhSlash => self.zh_slash = severity,
            BuiltinRule::ListSemicolons => self.list_semicolons = severity,
            BuiltinRule::ForbidCjkComments => self.forbid_cjk_comments = severity,
            BuiltinRule::ChatArtifacts => self.chat_artifacts = severity,
            BuiltinRule::ElisionComments => self.elision_comments = severity,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
pub struct RuleOverride {
    pub mixed: Option<bool>,
    #[serde(default)]
    pub allow: Vec<String>,
    pub max: Option<usize>,
    #[serde(default)]
    pub paths: Vec<String>,
    #[serde(default)]
    pub allow_words: Vec<String>,
    #[serde(default)]
    pub allow_phrases: Vec<String>,
    #[serde(default)]
    pub unless: Vec<String>,
    pub hint: Option<String>,
    pub agent_hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZhSlashConfig {
    pub mixed: bool,
    pub allow: Vec<String>,
}

impl Default for ZhSlashConfig {
    fn default() -> Self {
        Self {
            mixed: true,
            allow: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListSemicolonsConfig {
    pub max: usize,
}

impl Default for ListSemicolonsConfig {
    fn default() -> Self {
        Self { max: 2 }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ForbidCjkCommentsConfig {
    pub paths: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "kebab-case")]
struct RawConfig {
    #[serde(default)]
    include: Vec<String>,
    #[serde(default)]
    exclude: Vec<String>,
    #[serde(default = "default_true")]
    respect_gitignore: bool,
    baseline: Option<String>,
    #[serde(default = "default_true")]
    cache: bool,
    #[serde(default = "default_fail_on")]
    fail_on: FailOn,
    #[serde(default)]
    rule_files: Vec<String>,
    #[serde(default)]
    suppressions: SuppressionPolicy,
    #[serde(default)]
    rules: BTreeMap<String, Severity>,
    #[serde(default, rename = "override")]
    overrides: BTreeMap<String, RuleOverride>,
    #[serde(default)]
    per_file_ignores: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    rule: Vec<RawDeclarativeRule>,
}

const fn default_true() -> bool {
    true
}

const fn default_fail_on() -> FailOn {
    FailOn::Error
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub respect_gitignore: bool,
    pub baseline: Option<String>,
    pub cache: bool,
    pub fail_on: FailOn,
    pub rule_files: Vec<String>,
    pub suppressions: SuppressionPolicy,
    pub builtins: BuiltinSeverities,
    pub zh_slash: ZhSlashConfig,
    pub list_semicolons: ListSemicolonsConfig,
    pub forbid_cjk_comments: ForbidCjkCommentsConfig,
    pub per_file_ignores: Vec<(String, Vec<String>)>,
    pub resolved_rules: Vec<DeclarativeRule>,
    pub custom_hints: BTreeMap<String, String>,
    pub custom_agent_hints: BTreeMap<String, String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            include: Vec::new(),
            exclude: Vec::new(),
            respect_gitignore: true,
            baseline: None,
            cache: true,
            fail_on: FailOn::Error,
            rule_files: Vec::new(),
            suppressions: SuppressionPolicy::default(),
            builtins: BuiltinSeverities::default(),
            zh_slash: ZhSlashConfig::default(),
            list_semicolons: ListSemicolonsConfig::default(),
            forbid_cjk_comments: ForbidCjkCommentsConfig::default(),
            per_file_ignores: Vec::new(),
            resolved_rules: Vec::new(),
            custom_hints: BTreeMap::new(),
            custom_agent_hints: BTreeMap::new(),
        }
    }
}

/// Intermediate result of deserializing `.sloplint.toml` before external `rule-files`,
/// `[rules]`, and `[override.*]` are resolved into the finalized `Config`.
struct ParsedConfig {
    config: Config,
    inline_rules: Vec<DeclarativeRule>,
    raw_rule_severities: BTreeMap<String, Severity>,
    raw_overrides: BTreeMap<String, RuleOverride>,
}

impl Config {
    pub fn all_known_rule_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = BuiltinRule::ALL_NAMES
            .iter()
            .map(|&s| s.to_string())
            .collect();
        ids.push(RULE_SUPPRESSION_REASON.to_string());
        ids.push(RULE_UNUSED_SUPPRESSION.to_string());
        for rule in &self.resolved_rules {
            ids.push(rule.id.clone());
        }
        ids
    }

    pub fn is_known_rule(&self, id: &str) -> bool {
        BuiltinRule::parse(id).is_some()
            || id == RULE_SUPPRESSION_REASON
            || id == RULE_UNUSED_SUPPRESSION
            || self.resolved_rules.iter().any(|r| r.id == id)
    }

    #[must_use]
    pub fn effective_human_hint(&self, rule_id: &str) -> Option<String> {
        if let Some(configured) = self.custom_hints.get(rule_id) {
            return (!configured.trim().is_empty()).then(|| configured.clone());
        }
        if let Some(builtin) = BuiltinRule::parse(rule_id) {
            return Some(builtin.human_hint().to_string());
        }
        if rule_id == RULE_SUPPRESSION_REASON {
            return Some(
                "Add a reason after `:` in the inline suppression (e.g. `sloplint-ignore[id]: business term`), or set `suppressions.require-reason = false`."
                    .to_string(),
            );
        }
        if rule_id == RULE_UNUSED_SUPPRESSION {
            return Some(
                "Remove stale inline suppressions that no longer match any diagnostic.".to_string(),
            );
        }
        Some(format!(
            "If `{rule_id}` is a false positive: run `sloplint tune`, or configure `[override.{rule_id}]` in `.sloplint.toml`."
        ))
    }

    #[must_use]
    pub fn effective_agent_hint(&self, rule_id: &str) -> Option<String> {
        if let Some(configured) = self.custom_agent_hints.get(rule_id) {
            return (!configured.trim().is_empty()).then(|| configured.clone());
        }
        if let Some(builtin) = BuiltinRule::parse(rule_id) {
            return Some(builtin.agent_hint().to_string());
        }
        if rule_id == RULE_SUPPRESSION_REASON {
            return Some(
                "Append a concrete reason after `:` to the inline suppression, or fix the underlying text instead of suppressing."
                    .to_string(),
            );
        }
        if rule_id == RULE_UNUSED_SUPPRESSION {
            return Some(
                "Delete the unused inline suppression comment so no stale directives remain."
                    .to_string(),
            );
        }
        let base_boundary = format!(
            "Prefer rewriting the flagged text for `{rule_id}`. Only for unavoidable domain terms, add a reasoned inline ignore (e.g. `sloplint-ignore[{rule_id}]: <reason>`) and mention repo-level allowlist suggestions in your reply; do not weaken `.sloplint.toml`."
        );
        if let Some(custom) = self.custom_hints.get(rule_id)
            && !custom.trim().is_empty()
            && !custom.contains("sloplint tune")
        {
            return Some(format!("{custom} ({base_boundary})"));
        }
        Some(base_boundary)
    }

    pub fn apply_rule_filters(
        &mut self,
        only: &[String],
        ignored: &[String],
    ) -> Result<(), String> {
        let known = self.all_known_rule_ids();
        let known_refs: Vec<&str> = known.iter().map(String::as_str).collect();
        for id in only.iter().chain(ignored.iter()) {
            if !self.is_known_rule(id) {
                let hint = format_did_you_mean(id, &known_refs);
                return Err(format!(
                    "unknown rule `{id}`{hint} (run `sloplint rules` to list active rule IDs)"
                ));
            }
        }

        if !only.is_empty() {
            for &builtin in BuiltinRule::ALL {
                if !only.iter().any(|id| id == builtin.as_str()) {
                    self.builtins.set(builtin, Severity::Off);
                } else if !self.builtins.get(builtin).is_enabled() {
                    self.builtins.set(builtin, Severity::Error);
                }
            }
            for rule in &mut self.resolved_rules {
                if !only.iter().any(|id| id == &rule.id) {
                    rule.severity = Severity::Off;
                } else if !rule.severity.is_enabled() {
                    rule.severity = Severity::Error;
                }
            }
            if !only.iter().any(|id| id == RULE_SUPPRESSION_REASON) {
                self.suppressions.require_reason = false;
            }
            if !only.iter().any(|id| id == RULE_UNUSED_SUPPRESSION) {
                self.suppressions.unused = Severity::Off;
            }
        }

        for id in ignored {
            if let Some(builtin) = BuiltinRule::parse(id) {
                self.builtins.set(builtin, Severity::Off);
            } else if id == RULE_SUPPRESSION_REASON {
                self.suppressions.require_reason = false;
            } else if id == RULE_UNUSED_SUPPRESSION {
                self.suppressions.unused = Severity::Off;
            } else if let Some(rule) = self.resolved_rules.iter_mut().find(|r| &r.id == id) {
                rule.severity = Severity::Off;
            }
        }

        Ok(())
    }

    pub fn validate_rule_examples(&self) -> Result<usize, Vec<String>> {
        let mut checked = 0usize;
        let mut failures = Vec::new();
        for rule in &self.resolved_rules {
            let count = rule.bad.len() + rule.ok.len();
            if count == 0 {
                continue;
            }
            checked += count;
            failures.extend(test_declarative_rule(rule));
        }
        if failures.is_empty() {
            Ok(checked)
        } else {
            Err(failures)
        }
    }
}

impl ParsedConfig {
    fn resolve_rules(self, base_dir: &Path) -> Result<(Config, Vec<(String, String)>), String> {
        let mut external_rules = Vec::new();
        let mut loaded_sources = Vec::new();

        for raw_path in &self.config.rule_files {
            let trimmed = raw_path.trim();
            if trimmed.is_empty() {
                return Err("`rule-files` cannot contain empty paths".to_string());
            }
            let file_path = Path::new(trimmed);
            let full_path = if file_path.is_absolute() {
                file_path.to_path_buf()
            } else {
                base_dir.join(file_path)
            };
            let raw = fs::read_to_string(&full_path)
                .map_err(|err| format!("failed to read `rule-files` entry `{raw_path}`: {err}"))?;
            let parsed = parse_rules_file(&raw)
                .map_err(|err| format!("invalid rules file `{raw_path}`: {err}"))?;
            loaded_sources.push((raw_path.clone(), raw));
            external_rules.extend(parsed);
        }

        let config = self.finalize(external_rules)?;
        Ok((config, loaded_sources))
    }

    fn finalize(mut self, external_rules: Vec<DeclarativeRule>) -> Result<Config, String> {
        let mut combined: Vec<DeclarativeRule> = Vec::new();
        let mut id_to_idx: HashMap<String, usize> = HashMap::new();

        for rule in external_rules.into_iter().chain(self.inline_rules) {
            if BuiltinRule::parse(&rule.id).is_some()
                || rule.id == RULE_SUPPRESSION_REASON
                || rule.id == RULE_UNUSED_SUPPRESSION
            {
                return Err(format!(
                    "custom rule id `{}` conflicts with a built-in rule ID",
                    rule.id
                ));
            }
            if id_to_idx.contains_key(&rule.id) {
                return Err(format!(
                    "duplicate custom rule id `{}` (rule IDs must be unique across rule-files and inline rules)",
                    rule.id
                ));
            }
            let idx = combined.len();
            id_to_idx.insert(rule.id.clone(), idx);
            combined.push(rule);
        }

        for rule in &combined {
            if let Some(ref hint) = rule.hint {
                self.config
                    .custom_hints
                    .insert(rule.id.clone(), hint.clone());
            }
            if let Some(ref ah) = rule.agent_hint {
                self.config
                    .custom_agent_hints
                    .insert(rule.id.clone(), ah.clone());
            }
        }

        let mut all_ids_owned: Vec<String> = BuiltinRule::ALL_NAMES
            .iter()
            .map(|&s| s.to_string())
            .collect();
        for rule in &combined {
            all_ids_owned.push(rule.id.clone());
        }
        let all_ids: Vec<&str> = all_ids_owned.iter().map(String::as_str).collect();

        for (id, severity) in self.raw_rule_severities {
            if let Some(builtin) = BuiltinRule::parse(&id) {
                self.config.builtins.set(builtin, severity);
            } else if let Some(&idx) = id_to_idx.get(&id) {
                combined[idx].severity = severity;
            } else {
                let hint = format_did_you_mean(&id, &all_ids);
                return Err(format!("unknown rule `{id}` in `[rules]`{hint}"));
            }
        }

        for (id, ov) in self.raw_overrides {
            if ov.allow.iter().any(String::is_empty)
                || ov.allow_words.iter().any(String::is_empty)
                || ov.allow_phrases.iter().any(String::is_empty)
                || ov.unless.iter().any(String::is_empty)
            {
                return Err(format!(
                    "`[override.{id}]` arrays cannot contain empty strings"
                ));
            }

            if let Some(hint) = ov.hint {
                self.config.custom_hints.insert(id.clone(), hint);
            }
            if let Some(ah) = ov.agent_hint {
                self.config.custom_agent_hints.insert(id.clone(), ah);
            }

            if let Some(builtin) = BuiltinRule::parse(&id) {
                if !ov.allow_words.is_empty()
                    || !ov.allow_phrases.is_empty()
                    || !ov.unless.is_empty()
                {
                    return Err(format!(
                        "`[override.{id}]` cannot use declarative rule keys (`allow-words`, `allow-phrases`, `unless`)"
                    ));
                }
                match builtin {
                    BuiltinRule::ZhSlash => {
                        if ov.max.is_some() || !ov.paths.is_empty() {
                            return Err(
                                "`[override.zh-slash]` only accepts `mixed`, `allow`, `hint`, and `agent-hint`"
                                    .to_string(),
                            );
                        }
                        if let Some(mixed) = ov.mixed {
                            self.config.zh_slash.mixed = mixed;
                        }
                        if !ov.allow.is_empty() {
                            self.config.zh_slash.allow = ov.allow;
                        }
                    }
                    BuiltinRule::ListSemicolons => {
                        if ov.mixed.is_some() || !ov.allow.is_empty() || !ov.paths.is_empty() {
                            return Err(
                                "`[override.list-semicolons]` only accepts `max`, `hint`, and `agent-hint`"
                                    .to_string(),
                            );
                        }
                        if let Some(max) = ov.max {
                            self.config.list_semicolons.max = max;
                        }
                    }
                    BuiltinRule::ForbidCjkComments => {
                        if ov.mixed.is_some() || !ov.allow.is_empty() || ov.max.is_some() {
                            return Err(
                                "`[override.forbid-cjk-comments]` only accepts `paths`, `hint`, and `agent-hint`"
                                    .to_string(),
                            );
                        }
                        if !ov.paths.is_empty() {
                            self.config.forbid_cjk_comments.paths = ov.paths;
                        }
                    }
                    BuiltinRule::ChatArtifacts | BuiltinRule::ElisionComments => {
                        if ov.mixed.is_some()
                            || !ov.allow.is_empty()
                            || ov.max.is_some()
                            || !ov.paths.is_empty()
                        {
                            return Err(format!(
                                "`[override.{id}]` only accepts `hint` and `agent-hint`"
                            ));
                        }
                    }
                }
            } else if let Some(&idx) = id_to_idx.get(&id) {
                if ov.mixed.is_some()
                    || !ov.allow.is_empty()
                    || ov.max.is_some()
                    || !ov.paths.is_empty()
                {
                    return Err(format!(
                        "`[override.{id}]` uses built-in option keys (`mixed`, `allow`, `max`, or `paths`) on a custom rule"
                    ));
                }
                let rule = &mut combined[idx];
                if !ov.allow_words.is_empty() {
                    match &mut rule.matcher {
                        DeclarativeMatcher::Words { entries, .. } => {
                            let removed: HashSet<&str> =
                                ov.allow_words.iter().map(String::as_str).collect();
                            entries.retain(|e| !removed.contains(e.term.as_str()));
                        }
                        DeclarativeMatcher::Sequence { .. } => {
                            return Err(format!(
                                "`[override.{id}].allow-words` is only valid for `words` rules, not `sequence` rules"
                            ));
                        }
                    }
                }
                for phrase in ov.allow_phrases {
                    if !rule.allow_phrases.contains(&phrase) {
                        rule.allow_phrases.push(phrase);
                    }
                }
                for cond in ov.unless {
                    if !rule.unless.contains(&cond) {
                        rule.unless.push(cond);
                    }
                }
            } else {
                let hint = format_did_you_mean(&id, &all_ids);
                return Err(format!("unknown rule `{id}` in `[override.{id}]`{hint}"));
            }
        }

        let mut pfi_candidates = all_ids;
        pfi_candidates.push(RULE_SUPPRESSION_REASON);
        pfi_candidates.push(RULE_UNUSED_SUPPRESSION);
        for (_, rules) in &self.config.per_file_ignores {
            for rule_id in rules {
                if rule_id == "*" {
                    continue;
                }
                if !pfi_candidates.iter().any(|&known| known == rule_id) {
                    let hint = format_did_you_mean(rule_id, &pfi_candidates);
                    return Err(format!(
                        "unknown rule `{rule_id}` in `[per-file-ignores]`{hint}"
                    ));
                }
            }
        }

        self.config.resolved_rules = combined;
        Ok(self.config)
    }
}

#[derive(Debug, Clone)]
pub struct LoadedConfig {
    pub path: Option<PathBuf>,
    pub project_root: PathBuf,
    pub is_user_fallback: bool,
    pub has_schema_header: bool,
    pub fingerprint_inputs: Vec<(String, String)>,
    pub config: Config,
}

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
            fingerprint_inputs: vec![("(no-config)".to_string(), String::new())],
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
                    fingerprint_inputs: vec![("(defaults)".to_string(), String::new())],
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
    let parsed = parse_config_raw(&content).map_err(|err| format!("{}: {err}", path.display()))?;

    let base_dir = path
        .parent()
        .filter(|d| !d.as_os_str().is_empty())
        .unwrap_or(cwd);
    let (config, rule_sources) = parsed
        .resolve_rules(base_dir)
        .map_err(|err| format!("{}: {err}", path.display()))?;

    validate_config_globs(&project_root, &config)
        .map_err(|err| format!("{}: {err}", path.display()))?;

    let mut fingerprint_inputs = Vec::with_capacity(1 + rule_sources.len());
    fingerprint_inputs.push((path.to_string_lossy().into_owned(), content));
    fingerprint_inputs.extend(rule_sources);

    Ok(LoadedConfig {
        path: Some(path),
        project_root,
        is_user_fallback,
        has_schema_header,
        fingerprint_inputs,
        config,
    })
}

/// Parses `.sloplint.toml` from memory and validates rules when no external `rule-files` are declared.
pub fn parse_config_str(input: &str) -> Result<Config, String> {
    let parsed = parse_config_raw(input)?;
    if parsed.config.rule_files.is_empty() {
        parsed.finalize(Vec::new())
    } else {
        Ok(parsed.config)
    }
}

fn parse_config_raw(input: &str) -> Result<ParsedConfig, String> {
    let body = input.strip_prefix('\u{FEFF}').unwrap_or(input);
    let raw: RawConfig = toml::from_str(body).map_err(|err| err.to_string())?;

    if raw.rule_files.iter().any(String::is_empty) {
        return Err("`rule-files` cannot contain empty paths".to_string());
    }

    let mut inline_rules = Vec::with_capacity(raw.rule.len());
    for raw_rule in raw.rule {
        inline_rules.push(raw_rule.into_rule()?);
    }

    let mut per_file_ignores = Vec::with_capacity(raw.per_file_ignores.len());
    for (glob, rules) in raw.per_file_ignores {
        if glob.trim().is_empty() {
            return Err("empty glob key in `[per-file-ignores]`".to_string());
        }
        if rules.is_empty() {
            return Err(format!("`per-file-ignores.{glob}` cannot be empty"));
        }
        if rules.iter().any(|r| r.trim().is_empty()) {
            return Err(format!(
                "`per-file-ignores.{glob}` cannot contain empty rule IDs"
            ));
        }
        let mut dedup = Vec::with_capacity(rules.len());
        for r in rules {
            if !dedup.contains(&r) {
                dedup.push(r);
            }
        }
        per_file_ignores.push((glob, dedup));
    }

    let baseline = raw.baseline.filter(|s| !s.trim().is_empty());

    Ok(ParsedConfig {
        config: Config {
            include: raw.include,
            exclude: raw.exclude,
            respect_gitignore: raw.respect_gitignore,
            baseline,
            cache: raw.cache,
            fail_on: raw.fail_on,
            rule_files: raw.rule_files,
            suppressions: raw.suppressions,
            builtins: BuiltinSeverities::default(),
            zh_slash: ZhSlashConfig::default(),
            list_semicolons: ListSemicolonsConfig::default(),
            forbid_cjk_comments: ForbidCjkCommentsConfig::default(),
            per_file_ignores,
            resolved_rules: Vec::new(),
            custom_hints: BTreeMap::new(),
            custom_agent_hints: BTreeMap::new(),
        },
        inline_rules,
        raw_rule_severities: raw.rules,
        raw_overrides: raw.overrides,
    })
}

pub(crate) fn find_project_config_upward(start: &Path) -> Option<PathBuf> {
    let home = dirs::home_dir();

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
    if let Some(home_dir) = dirs::home_dir() {
        candidates.push(
            home_dir
                .join(".config")
                .join("sloplint")
                .join("sloplint.toml"),
        );
    }
    if let Some(cfg_dir) = dirs::config_dir() {
        candidates.push(cfg_dir.join("sloplint").join("sloplint.toml"));
    }
    if let Some(home_dir) = dirs::home_dir() {
        candidates.push(home_dir.join(DEFAULT_CONFIG_FILE));
    }

    candidates.into_iter().find(|path| path.is_file())
}

fn normalize_windows_path(path: &Path) -> String {
    path.to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase()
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
    cfg!(windows) && normalize_windows_path(a) == normalize_windows_path(b)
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
        let a = normalize_windows_path(ancestor);
        let c = normalize_windows_path(child);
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
            "override.forbid-cjk-comments.paths",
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_v2_config_with_overrides_suppressions_and_inline_rules() {
        let src = r#"
#:schema https://raw.githubusercontent.com/Cattle0Horse/sloplint/main/schema/sloplint.schema.json
exclude = ["vendor/**"]
baseline = ".sloplint-baseline.json"
cache = false
fail-on = "warn"

[suppressions]
require-reason = true
unused = "error"
hotspot-threshold = 3

[rules]
zh-slash = "error"
forbid-cjk-comments = "error"
custom-jargon = "warn"

[override.zh-slash]
mixed = false
allow = ["I/O"]

[override.forbid-cjk-comments]
paths = ["src/**"]

[override.custom-jargon]
allow-words = ["护栏"]
allow-phrases = ["悬浮卡片"]
unless = ["示例"]
hint = "改为直白中文"

[per-file-ignores]
"docs/legacy/**" = ["zh-slash", "custom-jargon"]
"tests/fixtures/**" = ["*"]

[[rule]]
id = "custom-jargon"
severity = "error"
scope = ["prose", "comment"]
words = ["护栏", "浮卡"]
bad = ["点击浮卡查看"]
ok = ["打开悬浮卡片查看"]
"#;
        let cfg = parse_config_str(src).expect("valid v2 config");
        assert_eq!(cfg.baseline.as_deref(), Some(".sloplint-baseline.json"));
        assert!(!cfg.cache);
        assert_eq!(cfg.fail_on, FailOn::Warn);
        assert_eq!(cfg.suppressions.unused, Severity::Error);
        assert_eq!(cfg.suppressions.hotspot_threshold, 3);
        assert!(!cfg.zh_slash.mixed);
        assert_eq!(cfg.zh_slash.allow, vec!["I/O"]);
        assert_eq!(cfg.forbid_cjk_comments.paths, vec!["src/**"]);
        assert_eq!(cfg.resolved_rules.len(), 1);
        assert_eq!(cfg.resolved_rules[0].severity, Severity::Warn);
        assert_eq!(cfg.resolved_rules[0].allow_phrases, vec!["悬浮卡片"]);
        assert_eq!(cfg.resolved_rules[0].unless, vec!["示例"]);
        assert_eq!(cfg.validate_rule_examples().expect("examples pass"), 2);
    }

    #[test]
    fn rejects_unknown_keys_duplicate_ids_and_invalid_overrides() {
        let err = parse_config_str("[rules]\nzh_slash = \"error\"\n").expect_err("typo");
        assert!(err.contains("did you mean `zh-slash`"), "{err}");

        let err = parse_config_str("[[rule]]\nid = \"zh-slash\"\nwords = [\"a\"]\n")
            .expect_err("builtin conflict");
        assert!(err.contains("conflicts with a built-in"), "{err}");

        let err = parse_config_str("[override.zh-slash]\nmax = 3\n").expect_err("wrong override");
        assert!(err.contains("only accepts"), "{err}");

        // `apply_rule_filters` enables an off-by-default rule via `--rule`, disables via
        // `--ignore-rule`, and suggests audit rule IDs on typos.
        let mut cfg = Config::default();
        cfg.apply_rule_filters(&["forbid-cjk-comments".to_string()], &[])
            .expect("enable only forbid-cjk-comments");
        assert_eq!(cfg.builtins.forbid_cjk_comments, Severity::Error);
        assert_eq!(cfg.builtins.zh_slash, Severity::Off);
        assert!(!cfg.suppressions.require_reason);

        let mut cfg2 = Config::default();
        let err = cfg2
            .apply_rule_filters(&[], &["suppression-reasn".to_string()])
            .expect_err("typo in audit rule");
        assert!(err.contains("did you mean `suppression-reason`"), "{err}");
    }
}

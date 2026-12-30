//! Repository engineering invariants:
//! 1. Strict acyclic module layering and pure in-memory `src/lint/` boundary.
//! 2. 1-to-1 sync across JSON Schemas, config parser key sets, `RULES_CATALOG`, `STARTER_CONFIG`, and `presets/*.toml`.
//! 3. Lean dependency budget in `Cargo.toml`.
//! 4. `justfile` group/umbrella discipline and Markdown doc recipe/link integrity.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use sloplint::{
    RuleId, all_rules,
    cli::STARTER_CONFIG,
    config::{
        SCHEMA_SECTION_KEYS, SCHEMA_TOP_KEYS, SCHEMA_TOP_TABLES, SCHEMA_URL, parse_config_str,
    },
    parse_terms_toml,
};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

// ---------------------------------------------------------------------------
// 1. Module dependency DAG and pure in-memory boundary
// ---------------------------------------------------------------------------

fn check_layer_violations(rel_path: &str, src: &str) -> Vec<String> {
    let code = strip_rust_comments_and_strings(src);
    let forbidden: &[&str] = if rel_path.starts_with("src/lint/") {
        &[
            "crate::config",
            "crate::files",
            "crate::cli",
            "crate::json",
            "std::fs",
            "std::process",
            "std::env",
        ]
    } else if rel_path == "src/json.rs" {
        &[
            "crate::cli",
            "crate::files",
            "crate::config",
            "crate::lint",
            "std::fs",
            "std::process",
            "std::env",
        ]
    } else if rel_path == "src/config.rs" {
        &["crate::files", "crate::cli"]
    } else if rel_path.starts_with("src/files/") {
        &["crate::cli"]
    } else {
        &[]
    };

    let mut violations = Vec::new();
    for &pat in forbidden {
        if code.contains(pat) {
            violations.push(format!(
                "{rel_path}: forbidden layer/IO reference `{pat}` (see AGENTS.md)"
            ));
        }
    }
    violations
}

fn strip_rust_comments_and_strings(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    let mut block_depth = 0usize;
    let mut in_str = false;

    while i < bytes.len() {
        if block_depth > 0 {
            if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
                block_depth += 1;
                i += 2;
            } else if i + 1 < bytes.len() && bytes[i] == b'*' && bytes[i + 1] == b'/' {
                block_depth -= 1;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if in_str {
            if bytes[i] == b'\\' && i + 1 < bytes.len() {
                i += 2;
                continue;
            }
            if bytes[i] == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            block_depth = 1;
            i += 2;
            continue;
        }
        if bytes[i] == b'"' {
            in_str = true;
            out.push(' ');
            i += 1;
            continue;
        }
        let ch = src[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn collect_rs_files(dir: &Path, root: &Path, out: &mut Vec<(String, PathBuf)>) {
    for entry in fs::read_dir(dir).expect("read src dir") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, root, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            let rel = path
                .strip_prefix(root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            out.push((rel, path));
        }
    }
}

#[test]
fn module_layering_and_pure_lint_boundary_hold_with_falsifier() {
    let root = repo_root();
    let mut files = Vec::new();
    collect_rs_files(&root.join("src"), &root, &mut files);
    assert!(!files.is_empty());

    let mut violations = Vec::new();
    for (rel, path) in files {
        let content = fs::read_to_string(&path).expect("read rs file");
        violations.extend(check_layer_violations(&rel, &content));
    }
    assert!(
        violations.is_empty(),
        "module boundary violations:\n{}",
        violations.join("\n")
    );

    // Falsifiers: prove the boundary checker rejects real violations and ignores comments/strings.
    assert!(
        !check_layer_violations(
            "src/lint/rules.rs",
            "use std::fs;\nfn f() { let _ = std::fs::read(\"a\"); }"
        )
        .is_empty()
    );
    assert!(
        !check_layer_violations("src/config.rs", "use crate::files::collect_targets;").is_empty()
    );
    assert!(
        check_layer_violations(
            "src/lint/rules.rs",
            "// std::fs is forbidden here\nconst DOC: &str = \"crate::cli\";\n"
        )
        .is_empty()
    );
}

// ---------------------------------------------------------------------------
// 2. Schema <-> Parser <-> Catalog <-> Starter Config <-> Presets sync
// ---------------------------------------------------------------------------

#[derive(Debug)]
enum MiniJson {
    Null,
    Bool,
    Number,
    Str(String),
    Arr(Vec<MiniJson>),
    Obj(BTreeMap<String, MiniJson>),
}

impl MiniJson {
    fn as_obj(&self) -> Option<&BTreeMap<String, MiniJson>> {
        match self {
            Self::Obj(map) => Some(map),
            _ => None,
        }
    }

    fn as_arr(&self) -> Option<&[MiniJson]> {
        match self {
            Self::Arr(items) => Some(items),
            _ => None,
        }
    }

    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s),
            _ => None,
        }
    }
}

fn parse_mini_json(src: &str) -> MiniJson {
    fn skip_ws(b: &[u8], i: &mut usize) {
        while *i < b.len() && matches!(b[*i], b' ' | b'\t' | b'\r' | b'\n') {
            *i += 1;
        }
    }
    fn parse_str(s: &str, b: &[u8], i: &mut usize) -> String {
        assert_eq!(b[*i], b'"');
        *i += 1;
        let mut out = String::new();
        while *i < b.len() {
            if b[*i] == b'"' {
                *i += 1;
                return out;
            }
            if b[*i] == b'\\' {
                *i += 2;
                out.push('?');
                continue;
            }
            let ch = s[*i..].chars().next().unwrap();
            out.push(ch);
            *i += ch.len_utf8();
        }
        panic!("unterminated json string");
    }
    fn parse_val(s: &str, b: &[u8], i: &mut usize) -> MiniJson {
        skip_ws(b, i);
        match b[*i] {
            b'{' => {
                *i += 1;
                let mut map = BTreeMap::new();
                skip_ws(b, i);
                if b[*i] == b'}' {
                    *i += 1;
                    return MiniJson::Obj(map);
                }
                loop {
                    skip_ws(b, i);
                    let k = parse_str(s, b, i);
                    skip_ws(b, i);
                    assert_eq!(b[*i], b':');
                    *i += 1;
                    let v = parse_val(s, b, i);
                    map.insert(k, v);
                    skip_ws(b, i);
                    if b[*i] == b',' {
                        *i += 1;
                    } else {
                        assert_eq!(b[*i], b'}');
                        *i += 1;
                        return MiniJson::Obj(map);
                    }
                }
            }
            b'[' => {
                *i += 1;
                let mut items = Vec::new();
                skip_ws(b, i);
                if b[*i] == b']' {
                    *i += 1;
                    return MiniJson::Arr(items);
                }
                loop {
                    items.push(parse_val(s, b, i));
                    skip_ws(b, i);
                    if b[*i] == b',' {
                        *i += 1;
                    } else {
                        assert_eq!(b[*i], b']');
                        *i += 1;
                        return MiniJson::Arr(items);
                    }
                }
            }
            b'"' => MiniJson::Str(parse_str(s, b, i)),
            b't' => {
                *i += 4;
                MiniJson::Bool
            }
            b'f' => {
                *i += 5;
                MiniJson::Bool
            }
            b'n' => {
                *i += 4;
                MiniJson::Null
            }
            _ => {
                while *i < b.len()
                    && !matches!(b[*i], b',' | b']' | b'}' | b' ' | b'\t' | b'\r' | b'\n')
                {
                    *i += 1;
                }
                MiniJson::Number
            }
        }
    }
    let mut i = 0;
    parse_val(src, src.as_bytes(), &mut i)
}

#[test]
fn schemas_parser_catalog_starter_config_and_presets_stay_in_sync() {
    let root = repo_root();

    // 1. Check `schema/sloplint.schema.json` matches parser constants 1-to-1.
    let schema_raw =
        fs::read_to_string(root.join("schema/sloplint.schema.json")).expect("read sloplint schema");
    let schema = parse_mini_json(&schema_raw);
    let props = schema
        .as_obj()
        .and_then(|o| o.get("properties"))
        .and_then(MiniJson::as_obj)
        .expect("root properties");

    let actual_top: BTreeSet<&str> = props.keys().map(String::as_str).collect();
    let mut expected_top: BTreeSet<&str> = SCHEMA_TOP_KEYS.iter().copied().collect();
    expected_top.extend(SCHEMA_TOP_TABLES.iter().copied());
    assert_eq!(
        actual_top, expected_top,
        "schema/sloplint.schema.json top-level properties drifted from src/config.rs"
    );

    let mut all_schema_dotted_keys: BTreeSet<String> = BTreeSet::new();
    for &(section, expected_keys) in SCHEMA_SECTION_KEYS {
        let sec_props = props
            .get(section)
            .and_then(MiniJson::as_obj)
            .and_then(|o| o.get("properties"))
            .and_then(MiniJson::as_obj)
            .unwrap_or_else(|| panic!("missing schema properties for section `{section}`"));
        let actual_keys: BTreeSet<&str> = sec_props.keys().map(String::as_str).collect();
        let expected_set: BTreeSet<&str> = expected_keys.iter().copied().collect();
        assert_eq!(
            actual_keys, expected_set,
            "schema section `{section}` drifted from src/config.rs"
        );
        for key in expected_keys {
            all_schema_dotted_keys.insert(format!("{section}.{key}"));
        }
    }

    // Check `per-file-ignores` rule enum matches `RuleId::ALL_NAMES`.
    let pfi_enum: BTreeSet<&str> = props
        .get("per-file-ignores")
        .and_then(MiniJson::as_obj)
        .and_then(|o| o.get("additionalProperties"))
        .and_then(MiniJson::as_obj)
        .and_then(|o| o.get("items"))
        .and_then(MiniJson::as_obj)
        .and_then(|o| o.get("enum"))
        .and_then(MiniJson::as_arr)
        .expect("per-file-ignores rule enum")
        .iter()
        .filter_map(MiniJson::as_str)
        .collect();
    let expected_rules: BTreeSet<&str> = RuleId::ALL_NAMES.iter().copied().collect();
    assert_eq!(pfi_enum, expected_rules);

    // 2. Check `RULES_CATALOG` covers every RuleId and references only valid schema keys.
    let catalog_ids: BTreeSet<&str> = all_rules().iter().map(|r| r.id.as_str()).collect();
    assert_eq!(catalog_ids, expected_rules);
    for info in all_rules() {
        for &cfg_key in info.config_keys {
            assert!(
                all_schema_dotted_keys.contains(cfg_key),
                "RULES_CATALOG key `{cfg_key}` for `{}` does not exist in schema/sloplint.schema.json",
                info.id
            );
        }
    }

    // 3. Check `schema/terms.schema.json` properties stay `["terms", "words"]`.
    let terms_schema_raw =
        fs::read_to_string(root.join("schema/terms.schema.json")).expect("read terms schema");
    let terms_schema = parse_mini_json(&terms_schema_raw);
    let terms_props: BTreeSet<&str> = terms_schema
        .as_obj()
        .and_then(|o| o.get("properties"))
        .and_then(MiniJson::as_obj)
        .expect("terms schema properties")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(terms_props, BTreeSet::from(["terms", "words"]));

    // 4. Check `STARTER_CONFIG` declares SCHEMA_URL and parses cleanly.
    assert!(STARTER_CONFIG.contains(SCHEMA_URL));
    parse_config_str(STARTER_CONFIG).expect("STARTER_CONFIG must parse cleanly");

    // 5. Check every `presets/*.toml` file parses cleanly.
    let presets_dir = root.join("presets");
    let mut preset_count = 0;
    for entry in fs::read_dir(&presets_dir).expect("read presets dir") {
        let path = entry.expect("preset entry").path();
        if path.extension().is_some_and(|e| e == "toml") {
            let raw = fs::read_to_string(&path).expect("read preset file");
            let parsed = parse_terms_toml(&raw)
                .unwrap_or_else(|err| panic!("invalid preset `{}`: {err}", path.display()));
            assert!(!parsed.is_empty(), "preset `{}` is empty", path.display());
            preset_count += 1;
        }
    }
    assert!(preset_count >= 2);
}

// ---------------------------------------------------------------------------
// 3. Lean dependency budget
// ---------------------------------------------------------------------------

#[test]
fn cargo_dependencies_stay_lean() {
    let raw = fs::read_to_string(repo_root().join("Cargo.toml")).expect("read Cargo.toml");
    let mut in_deps = false;
    let mut direct_deps = BTreeSet::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_deps = trimmed == "[dependencies]";
            continue;
        }
        if in_deps
            && !trimmed.is_empty()
            && !trimmed.starts_with('#')
            && let Some((name, _)) = trimmed.split_once('=')
        {
            direct_deps.insert(name.trim().to_string());
        }
    }
    let expected: BTreeSet<String> = ["aho-corasick", "ignore", "lexopt"]
        .into_iter()
        .map(String::from)
        .collect();
    assert_eq!(
        direct_deps, expected,
        "direct dependencies changed; review AGENTS.md lean-dependency constraint"
    );
}

// ---------------------------------------------------------------------------
// 4. justfile discipline & doc recipe/link integrity
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct JustRecipe {
    name: String,
    group: Option<String>,
    has_doc_comment: bool,
    deps: Vec<String>,
}

fn parse_justfile_recipes(src: &str) -> Vec<JustRecipe> {
    let mut recipes = Vec::new();
    let mut pending_doc = false;
    let mut pending_group: Option<String> = None;

    for raw in src.lines() {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            pending_doc = false;
            pending_group = None;
            continue;
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            continue;
        }
        if let Some(comment) = trimmed.strip_prefix('#') {
            if !comment.trim().is_empty() {
                pending_doc = true;
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("[group('")
            && let Some(end) = rest.find("')]")
        {
            pending_group = Some(rest[..end].to_string());
            continue;
        }
        if trimmed.starts_with('[') || trimmed.starts_with("set ") {
            continue;
        }
        if let Some((lhs, rhs)) = line.split_once(':') {
            if rhs.starts_with('=') {
                continue;
            }
            let Some(name) = lhs.split_whitespace().next() else {
                continue;
            };
            let deps = rhs
                .split('#')
                .next()
                .unwrap_or("")
                .split_whitespace()
                .map(String::from)
                .collect();
            recipes.push(JustRecipe {
                name: name.to_string(),
                group: pending_group.take(),
                has_doc_comment: pending_doc,
                deps,
            });
            pending_doc = false;
        }
    }
    recipes
}

fn check_doc_references(
    doc_path: &Path,
    content: &str,
    valid_recipes: &BTreeSet<String>,
    valid_groups: &BTreeSet<String>,
) -> Vec<String> {
    let mut errors = Vec::new();
    let doc_dir = doc_path.parent().expect("doc parent");
    let mut in_fence = false;

    for (idx, raw) in content.lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = raw.trim();
        if trimmed.starts_with("```") {
            in_fence = !in_fence;
            continue;
        }
        if in_fence {
            continue;
        }

        // Check backtick `just ...` invocations.
        let mut rest = raw;
        while let Some(open) = rest.find('`') {
            let after_open = &rest[open + 1..];
            let Some(close) = after_open.find('`') else {
                break;
            };
            let span = &after_open[..close];
            if let Some(after_just) = span.strip_prefix("just ") {
                let mut tokens = after_just.split_whitespace();
                if let Some(first) = tokens.next() {
                    if first == "--list" {
                        if tokens.next() == Some("--group")
                            && let Some(group_enum) = tokens.next()
                            && let Some(inner) = group_enum
                                .strip_prefix('<')
                                .and_then(|s| s.strip_suffix('>'))
                        {
                            let doc_groups: BTreeSet<String> =
                                inner.split('|').map(String::from).collect();
                            if doc_groups != *valid_groups {
                                errors.push(format!(
                                    "{}:{}: group enum `{group_enum}` does not match justfile groups {:?}",
                                    doc_path.display(),
                                    line_no,
                                    valid_groups
                                ));
                            }
                        }
                    } else if !first.starts_with('-') && !valid_recipes.contains(first) {
                        errors.push(format!(
                            "{}:{}: unknown just recipe `just {first}`",
                            doc_path.display(),
                            line_no
                        ));
                    }
                }
            }
            rest = &after_open[close + 1..];
        }

        // Check relative Markdown links `[text](target)`.
        let mut cursor = raw;
        while let Some(open) = cursor.find("](") {
            let after = &cursor[open + 2..];
            let Some(close) = after.find(')') else {
                break;
            };
            let target = after[..close].trim();
            if !target.is_empty()
                && !target.starts_with("http://")
                && !target.starts_with("https://")
                && !target.starts_with('#')
                && !target.starts_with("mailto:")
            {
                let path_only = target.split('#').next().unwrap_or(target);
                if !path_only.is_empty() && !doc_dir.join(path_only).exists() {
                    errors.push(format!(
                        "{}:{}: broken relative link `{target}`",
                        doc_path.display(),
                        line_no
                    ));
                }
            }
            cursor = &after[close + 1..];
        }
    }

    errors
}

#[test]
fn justfile_discipline_and_doc_references_hold_with_falsifier() {
    let root = repo_root();
    let just_src = fs::read_to_string(root.join("justfile")).expect("read justfile");
    let recipes = parse_justfile_recipes(&just_src);
    let recipe_map: BTreeMap<String, &JustRecipe> =
        recipes.iter().map(|r| (r.name.clone(), r)).collect();

    let allowed_groups: BTreeSet<&str> = ["setup", "maintain", "format", "check", "test", "dev"]
        .into_iter()
        .collect();
    let mut actual_groups = BTreeSet::new();
    for recipe in &recipes {
        assert!(
            recipe.has_doc_comment,
            "justfile recipe `{}` is missing a doc comment",
            recipe.name
        );
        if recipe.name != "default" {
            let group = recipe.group.as_deref().unwrap_or_else(|| {
                panic!(
                    "justfile recipe `{}` is missing `[group(...)]`",
                    recipe.name
                )
            });
            assert!(
                allowed_groups.contains(group),
                "justfile recipe `{}` uses unexpected group `{group}`",
                recipe.name
            );
            actual_groups.insert(group.to_string());
        }
    }

    // Verify paired `format-*` / `format-*-check` and umbrella completeness.
    let fmt_subs: BTreeSet<String> = recipes
        .iter()
        .filter(|r| {
            r.name.starts_with("format-") && !r.name.ends_with("-check") && r.name != "format-check"
        })
        .map(|r| r.name.clone())
        .collect();
    let fmt_check_subs: BTreeSet<String> = recipes
        .iter()
        .filter(|r| {
            r.name.starts_with("format-") && r.name.ends_with("-check") && r.name != "format-check"
        })
        .map(|r| r.name.clone())
        .collect();
    for sub in &fmt_subs {
        let paired = format!("{sub}-check");
        assert!(
            fmt_check_subs.contains(&paired),
            "missing paired recipe `{paired}` for `{sub}`"
        );
    }
    let fmt_umbrella: BTreeSet<String> = recipe_map["format"].deps.iter().cloned().collect();
    assert_eq!(
        fmt_umbrella, fmt_subs,
        "`format` umbrella missed sub-recipes"
    );

    let fmt_check_umbrella: BTreeSet<String> =
        recipe_map["format-check"].deps.iter().cloned().collect();
    assert_eq!(
        fmt_check_umbrella, fmt_check_subs,
        "`format-check` umbrella missed sub-recipes"
    );

    let lint_subs: BTreeSet<String> = recipes
        .iter()
        .filter(|r| r.name.starts_with("lint-") || r.name.starts_with("check-"))
        .map(|r| r.name.clone())
        .collect();
    let lint_umbrella: BTreeSet<String> = recipe_map["lint"].deps.iter().cloned().collect();
    assert_eq!(
        lint_umbrella, lint_subs,
        "`lint` umbrella missed sub-recipes"
    );

    let check_deps: BTreeSet<String> = recipe_map["check"].deps.iter().cloned().collect();
    assert_eq!(
        check_deps,
        BTreeSet::from(["format-check".to_string(), "lint".to_string()])
    );

    // Check doc references across root docs.
    let valid_recipes: BTreeSet<String> = recipe_map.keys().cloned().collect();
    let mut doc_errors = Vec::new();
    for rel in ["AGENTS.md", "README.md"] {
        let doc_path = root.join(rel);
        let content = fs::read_to_string(&doc_path).expect("read doc");
        doc_errors.extend(check_doc_references(
            &doc_path,
            &content,
            &valid_recipes,
            &actual_groups,
        ));
    }
    assert!(
        doc_errors.is_empty(),
        "doc reference violations:\n{}",
        doc_errors.join("\n")
    );

    // Falsifiers: prove unknown `just` recipes, drifted group enums, and broken links are caught.
    let fake_doc = root.join("AGENTS.md");
    assert!(
        !check_doc_references(
            &fake_doc,
            "Run `just nonexistent-recipe` and [missing](no/such/file.md).",
            &valid_recipes,
            &actual_groups,
        )
        .is_empty()
    );
    assert!(
        !check_doc_references(
            &fake_doc,
            "List via `just --list --group <setup|check>`.",
            &valid_recipes,
            &actual_groups,
        )
        .is_empty()
    );
}

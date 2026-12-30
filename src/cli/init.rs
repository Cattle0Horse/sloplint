//! `sloplint init` starter `.sloplint.toml` generation and safe `.agents/hooks.json` merge.

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use crate::{
    config::{DEFAULT_CONFIG_FILE, SCHEMA_URL},
    json::{self, JsonValue},
};

use super::args::{HookHost, InitArgs};

pub const STARTER_CONFIG: &str = "\
#:schema https://raw.githubusercontent.com/Cattle0Horse/sloplint/main/schema/sloplint.schema.json

# Optional global include globs (empty = scan all supported files respecting .gitignore)
include = []

# Relative path globs to exclude (for example, personal content directories)
exclude = []

# Skip archived decision records with frontmatter `status: superseded` or `rejected`
skip-archived-decisions = true

[rules]
zh-slash = true
zh-slash-mixed = true
banned-terms = true
list-semicolons = true
forbid-cjk-comments = false

[zh-slash]
# Literal slash expressions allowed in this repository
allow = []

[banned-terms]
# Paths (relative to .sloplint.toml or symlinks) to external TOML term dictionaries (schema/terms.schema.json)
terms-files = []
# Plain list of banned terms without extra explanation
words = []
# Exact banned terms explicitly removed from loaded terms-files
allow-terms = []
# Safe superstring phrases exempted when they cover a banned term match
allow-phrases = []
# Optional custom false-positive hint (omit for built-in default, \"\" to disable)
# hint = \"\"

[banned-terms.terms]
# Banned terms with optional explanation or rewrite guidance: \"term\" = \"note\" (or \"\")

[list-semicolons]
# Maximum allowed Chinese semicolons (`；`) per Markdown list item
max = 2

[forbid-cjk-comments]
# Relative path globs where CJK characters in code comments are forbidden
paths = []

[per-file-ignores]
# Map relative path globs to arrays of suppressed rule IDs, e.g.:
# \"docs/legacy/**\" = [\"zh-slash\"]
";

pub(super) fn run_init<W: Write, E: Write>(
    args: &InitArgs,
    cwd: &Path,
    mut stdout: W,
    mut stderr: E,
) -> Result<(), u8> {
    debug_assert!(STARTER_CONFIG.contains(SCHEMA_URL));

    let config_path = cwd.join(DEFAULT_CONFIG_FILE);
    if config_path.exists() && !args.force {
        let _ = writeln!(
            stderr,
            "error: `{DEFAULT_CONFIG_FILE}` already exists (use `--force` to overwrite)"
        );
        return Err(2);
    }

    // Validate and prepare `.agents/hooks.json` in memory before touching disk so an invalid
    // existing hooks file never leaves behind a partially initialized `.sloplint.toml`.
    let prepared_hook = match args.hook {
        Some(HookHost::Antigravity) => Some(prepare_antigravity_hook(cwd).map_err(|err| {
            let _ = writeln!(
                stderr,
                "error: failed to prepare `.agents/hooks.json`: {err}"
            );
            2u8
        })?),
        None => None,
    };

    fs::write(&config_path, STARTER_CONFIG).map_err(|err| {
        let _ = writeln!(
            stderr,
            "error: failed to write `{DEFAULT_CONFIG_FILE}`: {err}"
        );
        2u8
    })?;
    let _ = writeln!(stdout, "created {DEFAULT_CONFIG_FILE}");

    if let Some((hooks_path, serialized)) = prepared_hook {
        if let Some(parent) = hooks_path.parent() {
            fs::create_dir_all(parent).map_err(|err| {
                let _ = writeln!(stderr, "error: failed to create `.agents` directory: {err}");
                2u8
            })?;
        }
        fs::write(&hooks_path, serialized).map_err(|err| {
            let _ = writeln!(
                stderr,
                "error: failed to update `.agents/hooks.json`: {err}"
            );
            2u8
        })?;
        let _ = writeln!(
            stdout,
            "updated .agents/hooks.json (Stop -> sloplint hook antigravity)"
        );
    }

    Ok(())
}

fn prepare_antigravity_hook(cwd: &Path) -> Result<(PathBuf, String), String> {
    let hooks_path = cwd.join(".agents").join("hooks.json");

    let mut root = if hooks_path.exists() {
        let raw = fs::read_to_string(&hooks_path).map_err(|err| err.to_string())?;
        if raw.trim().is_empty() {
            JsonValue::Object(Vec::new())
        } else {
            json::parse(&raw)?
        }
    } else {
        JsonValue::Object(Vec::new())
    };

    let hook_entry = JsonValue::Object(vec![(
        "Stop".to_string(),
        JsonValue::Array(vec![JsonValue::Object(vec![
            ("type".to_string(), JsonValue::String("command".to_string())),
            (
                "command".to_string(),
                JsonValue::String("sloplint hook antigravity".to_string()),
            ),
            ("timeout".to_string(), JsonValue::Number("10".to_string())),
        ])]),
    )]);

    root.set_field("sloplint".to_string(), hook_entry)?;
    Ok((hooks_path, root.to_pretty_string()))
}

//! `sloplint init` starter `.sloplint.toml` generation and safe `.agents/hooks.json` merge.

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use serde_json::{Value, json};

use crate::config::{DEFAULT_CONFIG_FILE, SCHEMA_URL};

use super::{
    args::{HookHost, InitArgs},
    runner::{EXIT_ERROR, EXIT_OK},
};

pub const STARTER_CONFIG: &str = "\
#:schema https://raw.githubusercontent.com/Cattle0Horse/sloplint/main/schema/sloplint.schema.json

include = []
exclude = []
respect-gitignore = true
# baseline = \".sloplint-baseline.json\"
cache = true
fail-on = \"error\"
rule-files = []

[suppressions]
require-reason = true
unused = \"warn\"
hotspot-threshold = 5

[rules]
zh-slash = \"error\"
list-semicolons = \"error\"
forbid-cjk-comments = \"off\"
chat-artifacts = \"error\"
elision-comments = \"error\"

[override.zh-slash]
mixed = true
allow = []

[override.list-semicolons]
max = 2

[override.forbid-cjk-comments]
paths = []

[per-file-ignores]
# \"docs/legacy/**\" = [\"zh-slash\"]
";

pub(super) fn run_init<W: Write, E: Write>(
    args: &InitArgs,
    cwd: &Path,
    mut stdout: W,
    mut stderr: E,
) -> u8 {
    debug_assert!(STARTER_CONFIG.contains(SCHEMA_URL));

    let config_path = cwd.join(DEFAULT_CONFIG_FILE);
    if config_path.exists() && !args.force {
        let _ = writeln!(
            stderr,
            "error: `{DEFAULT_CONFIG_FILE}` already exists (use `--force` to overwrite)"
        );
        return EXIT_ERROR;
    }

    let prepared_hook = match args.hook {
        Some(HookHost::Antigravity) => match prepare_antigravity_hook(cwd) {
            Ok(prepared) => Some(prepared),
            Err(err) => {
                let _ = writeln!(
                    stderr,
                    "error: failed to prepare `.agents/hooks.json`: {err}"
                );
                return EXIT_ERROR;
            }
        },
        None => None,
    };

    if let Err(err) = fs::write(&config_path, STARTER_CONFIG) {
        let _ = writeln!(
            stderr,
            "error: failed to write `{DEFAULT_CONFIG_FILE}`: {err}"
        );
        return EXIT_ERROR;
    }
    let _ = writeln!(stdout, "created {DEFAULT_CONFIG_FILE}");

    if let Some((hooks_path, serialized)) = prepared_hook {
        if let Some(parent) = hooks_path.parent()
            && let Err(err) = fs::create_dir_all(parent)
        {
            let _ = writeln!(stderr, "error: failed to create `.agents` directory: {err}");
            return EXIT_ERROR;
        }
        if let Err(err) = fs::write(&hooks_path, serialized) {
            let _ = writeln!(
                stderr,
                "error: failed to update `.agents/hooks.json`: {err}"
            );
            return EXIT_ERROR;
        }
        let _ = writeln!(
            stdout,
            "updated .agents/hooks.json (Stop -> sloplint hook antigravity)"
        );
    }

    EXIT_OK
}

fn prepare_antigravity_hook(cwd: &Path) -> Result<(PathBuf, String), String> {
    let hooks_path = cwd.join(".agents").join("hooks.json");

    let mut root: Value = if hooks_path.exists() {
        let raw = fs::read_to_string(&hooks_path).map_err(|err| err.to_string())?;
        let body = raw.strip_prefix('\u{FEFF}').unwrap_or(&raw);
        if body.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(body).map_err(|err| err.to_string())?
        }
    } else {
        json!({})
    };

    let Some(map) = root.as_object_mut() else {
        return Err("JSON root must be an object".to_string());
    };
    map.insert(
        "sloplint".to_string(),
        json!({
            "Stop": [
                {
                    "type": "command",
                    "command": "sloplint hook antigravity",
                    "timeout": 10
                }
            ]
        }),
    );

    let mut serialized = serde_json::to_string_pretty(&root).map_err(|err| err.to_string())?;
    serialized.push('\n');
    Ok((hooks_path, serialized))
}

use std::{
    ffi::OsString,
    fs,
    io::{self, Cursor, Read},
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
};

use sloplint::cli::{EXIT_ERROR, EXIT_OK, EXIT_VIOLATIONS, run};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(prefix: &str) -> Self {
        let id = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("sloplint-{prefix}-{}-{id}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn write(&self, rel: &str, content: &str) {
        let full = self.path.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(full, content).expect("write file");
    }

    fn write_bytes(&self, rel: &str, content: &[u8]) {
        let full = self.path.join(rel);
        if let Some(parent) = full.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(full, content).expect("write bytes");
    }

    fn git(&self, args: &[&str]) {
        let status = Command::new("git")
            .args(args)
            .current_dir(&self.path)
            .output()
            .expect("run git");
        assert!(
            status.status.success(),
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&status.stderr)
        );
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct PanicOnRead;

impl Read for PanicOnRead {
    fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
        panic!("command unexpectedly attempted to read from stdin");
    }
}

fn invoke_tty(
    cwd: &Path,
    args: &[&str],
    stdin: &str,
    stdin_is_terminal: bool,
) -> (u8, String, String) {
    let mut os_args = vec![OsString::from("sloplint")];
    os_args.extend(args.iter().map(OsString::from));
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = run(
        os_args,
        cwd,
        Cursor::new(stdin.as_bytes()),
        stdin_is_terminal,
        &mut stdout,
        &mut stderr,
    );
    (
        code,
        String::from_utf8(stdout).expect("utf8 stdout"),
        String::from_utf8(stderr).expect("utf8 stderr"),
    )
}

fn invoke(cwd: &Path, args: &[&str], stdin: &str) -> (u8, String, String) {
    invoke_tty(cwd, args, stdin, false)
}

fn invoke_no_stdin_read(
    cwd: &Path,
    args: &[&str],
    stdin_is_terminal: bool,
) -> (u8, String, String) {
    let mut os_args = vec![OsString::from("sloplint")];
    os_args.extend(args.iter().map(OsString::from));
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = run(
        os_args,
        cwd,
        PanicOnRead,
        stdin_is_terminal,
        &mut stdout,
        &mut stderr,
    );
    (
        code,
        String::from_utf8(stdout).expect("utf8 stdout"),
        String::from_utf8(stderr).expect("utf8 stderr"),
    )
}

#[test]
fn v2_rule_files_overrides_severities_fail_on_and_examples_work_end_to_end() {
    let dir = TempDir::new("v2-rules");
    dir.write(
        "rules/writing.toml",
        r#"#:schema https://raw.githubusercontent.com/Cattle0Horse/sloplint/main/schema/rules.schema.json

[[rule]]
id = "zh-jargon"
severity = "error"
scope = ["prose", "comment"]
words = ["纯禁用词"]
allow-phrases = ["悬浮卡片"]
message = "避免使用「{match}」"
bad = ["使用纯禁用词和浮卡"]
ok = ["打开悬浮卡片"]

[rule.notes]
"浮卡" = "悬浮卡片"
"护栏" = "静态检查"
"秒级" = "可验证行为边界"

[[rule]]
id = "en-style"
severity = "warn"
scope = ["prose", "comment"]
case-sensitive = false
words = ["delve"]
message = "Avoid `{match}`"
bad = ["Delve deeper."]
ok = ["Inspect deeper."]
"#,
    );
    dir.write(
        ".sloplint.toml",
        r#"#:schema https://raw.githubusercontent.com/Cattle0Horse/sloplint/main/schema/sloplint.schema.json
exclude = ["content/**"]
cache = false
fail-on = "error"
rule-files = ["rules/writing.toml"]

[rules]
forbid-cjk-comments = "error"

[override.forbid-cjk-comments]
paths = ["src/**"]

[override.zh-jargon]
allow-words = ["秒级"]
allow-phrases = ["道路护栏"]

[per-file-ignores]
"docs/legacy.md" = ["zh-slash"]
"fixtures/**" = ["*"]

[[rule]]
id = "repo-old-name"
severity = "error"
scope = ["prose", "inline-code", "comment"]
words = ["legacyStore"]
message = "Old identifier `{match}` removed"
bad = ["Use `legacyStore` directly."]
ok = ["Use `newStore` directly."]
"#,
    );
    dir.write(
        "AGENTS.md",
        "# 指南\n\n干净的中文文档，秒级已放行，悬浮卡片与道路护栏也放行。\n",
    );
    dir.write(
        "docs/warn_only.md",
        "# Guide\n\nLet's Delve into architecture.\n",
    );
    dir.write(
        "docs/bad.md",
        "# 说明\n\n检查构建/浏览器、护栏、纯禁用词和 `legacyStore`。\n",
    );
    dir.write(
        "docs/legacy.md",
        "# 旧文档\n\n放行构建/浏览器但拦截护栏。\n",
    );
    dir.write("fixtures/ignored.md", "构建/浏览器 护栏 Delve\n");
    dir.write("src/app.ts", "// 中文源码注释\n// Delve into logic\n");

    // 1. `config check` validates schema + all embedded `bad`/`ok` examples.
    let (code, stdout, stderr) = invoke(&dir.path, &["config", "check", "--require-schema"], "");
    assert_eq!(code, EXIT_OK, "stderr: {stderr}");
    assert!(stdout.contains("6 rule example(s) passed"), "{stdout}");

    // 2. Clean file passes.
    let (code, stdout, _) = invoke(&dir.path, &["check", "AGENTS.md"], "");
    assert_eq!(code, EXIT_OK, "{stdout}");

    // 3. Warn-only file exits 0 under default `fail-on = "error"`, and exits 1 under `--fail-on warn`.
    let (code, stdout, _) = invoke(&dir.path, &["check", "docs/warn_only.md"], "");
    assert_eq!(code, EXIT_OK, "{stdout}");
    assert!(stdout.contains("[warn] [en-style]"), "{stdout}");

    let (code, stdout, _) = invoke(
        &dir.path,
        &["check", "--fail-on", "warn", "docs/warn_only.md"],
        "",
    );
    assert_eq!(code, EXIT_VIOLATIONS, "{stdout}");

    // 4. Single-rule `[per-file-ignores]` suppresses only `zh-slash` on `docs/legacy.md`,
    // wildcard suppresses all rules on `fixtures/**`, and `docs/bad.md` catches all active rules.
    let (code, stdout, _) = invoke(&dir.path, &["check", "--format", "json", "docs/bad.md"], "");
    assert_eq!(code, EXIT_VIOLATIONS, "{stdout}");
    let bad_json: serde_json::Value = serde_json::from_str(&stdout).expect("valid json");
    let bad_rules: Vec<&str> = bad_json["issues"]
        .as_array()
        .expect("issues array")
        .iter()
        .map(|i| i["rule"].as_str().expect("rule"))
        .collect();
    assert!(bad_rules.contains(&"zh-slash"), "{bad_rules:?}");
    assert!(bad_rules.contains(&"zh-jargon"), "{bad_rules:?}");
    assert!(bad_rules.contains(&"repo-old-name"), "{bad_rules:?}");

    let (code, stdout, _) = invoke(
        &dir.path,
        &["check", "--format", "json", "docs/legacy.md"],
        "",
    );
    assert_eq!(code, EXIT_VIOLATIONS, "{stdout}");
    let legacy_json: serde_json::Value = serde_json::from_str(&stdout).expect("valid json");
    let legacy_rules: Vec<&str> = legacy_json["issues"]
        .as_array()
        .expect("issues array")
        .iter()
        .map(|i| i["rule"].as_str().expect("rule"))
        .collect();
    assert_eq!(legacy_rules, vec!["zh-jargon"]);

    let (code, stdout, _) = invoke(&dir.path, &["check", "fixtures/ignored.md"], "");
    assert_eq!(code, EXIT_OK, "{stdout}");

    // 5. English comment in `src/app.ts` triggers `en-style` warn alongside `forbid-cjk-comments` error.
    let (code, stdout, _) = invoke(
        &dir.path,
        &["check", "--format", "github", "src/app.ts"],
        "",
    );
    assert_eq!(code, EXIT_VIOLATIONS, "{stdout}");
    assert!(stdout.contains("::error file=src/app.ts"), "{stdout}");
    assert!(stdout.contains("::warning file=src/app.ts"), "{stdout}");

    // 6. Broken rule example fails `config check`.
    dir.write(
        "rules/broken.toml",
        "[[rule]]\nid = \"bad-example\"\nwords = [\"foo\"]\nbad = [\"bar\"]\n",
    );
    dir.write(".sloplint.toml", "rule-files = [\"rules/broken.toml\"]\n");
    let (code, _, stderr) = invoke(&dir.path, &["config", "check"], "");
    assert_eq!(code, EXIT_ERROR);
    assert!(
        stderr.contains("bad example #1 was not flagged"),
        "{stderr}"
    );
}

#[test]
fn baseline_survives_line_shifts_catches_new_duplicates_and_prunes_without_absorbing() {
    let dir = TempDir::new("baseline-flow");
    dir.write(
        ".sloplint.toml",
        "cache = false\nbaseline = \".sloplint-baseline.json\"\n",
    );
    dir.write("docs/legacy.md", "# 旧文档\n\n第一行构建/浏览器。\n");

    // Initially fails before baseline exists.
    let (code, _, _) = invoke(&dir.path, &["check"], "");
    assert_eq!(code, EXIT_VIOLATIONS);

    // Record baseline -> now check exits 0 and reports 1 suppressed.
    let (code, stdout, stderr) = invoke(&dir.path, &["baseline"], "");
    assert_eq!(code, EXIT_OK, "stderr: {stderr}");
    assert!(stdout.contains("1 issue(s)"), "{stdout}");

    let (code, stdout, _) = invoke(&dir.path, &["check"], "");
    assert_eq!(code, EXIT_OK, "{stdout}");
    assert!(stdout.contains("baseline: 1 suppressed"), "{stdout}");

    // `--no-baseline` reveals baselined findings; explicit missing `--baseline` exits 2.
    let (code, stdout, _) = invoke(&dir.path, &["check", "--no-baseline"], "");
    assert_eq!(code, EXIT_VIOLATIONS, "{stdout}");
    let (code, _, stderr) = invoke(&dir.path, &["check", "--baseline", "missing.json"], "");
    assert_eq!(code, EXIT_ERROR);
    assert!(stderr.contains("baseline file not found"), "{stderr}");

    // Shifting lines downward MUST NOT invalidate the baseline entry.
    dir.write(
        "docs/legacy.md",
        "# 旧文档\n\n新增说明段落一。\n\n新增说明段落二。\n\n第一行构建/浏览器。\n",
    );
    let (code, stdout, _) = invoke(&dir.path, &["check"], "");
    assert_eq!(code, EXIT_OK, "{stdout}");
    assert!(stdout.contains("baseline: 1 suppressed"), "{stdout}");

    // `--no-baseline` reveals baselined findings; explicit missing `--baseline` exits 2.
    let (code, stdout, _) = invoke(&dir.path, &["check", "--no-baseline"], "");
    assert_eq!(code, EXIT_VIOLATIONS, "{stdout}");
    let (code, _, stderr) = invoke(&dir.path, &["check", "--baseline", "missing.json"], "");
    assert_eq!(code, EXIT_ERROR);
    assert!(stderr.contains("baseline file not found"), "{stderr}");

    // Duplicating the identical bad line in the same file MUST flag the 2nd occurrence!
    dir.write(
        "docs/legacy.md",
        "# 旧文档\n\n第一行构建/浏览器。\n\n第一行构建/浏览器。\n",
    );
    let (code, stdout, _) = invoke(&dir.path, &["check"], "");
    assert_eq!(code, EXIT_VIOLATIONS, "{stdout}");
    assert!(stdout.contains("found 1 issue(s)"), "{stdout}");
    assert!(stdout.contains("baseline: 1 suppressed"), "{stdout}");

    // Editing the offending line itself invalidates the old entry and flags it as new.
    dir.write("docs/legacy.md", "# 旧文档\n\n改过的第一行构建/浏览器。\n");
    let (code, stdout, _) = invoke(&dir.path, &["check"], "");
    assert_eq!(code, EXIT_VIOLATIONS, "{stdout}");
    assert!(stdout.contains("1 stale"), "{stdout}");

    // `--prune` removes the stale old entry and MUST NOT absorb the newly edited issue.
    let (code, stdout, stderr) = invoke(&dir.path, &["baseline", "--prune"], "");
    assert_eq!(code, EXIT_OK, "stderr: {stderr}");
    assert!(stdout.contains("pruned 1 resolved issue(s)"), "{stdout}");

    let (code, stdout, _) = invoke(&dir.path, &["check"], "");
    assert_eq!(code, EXIT_VIOLATIONS, "{stdout}");
    assert!(!stdout.contains("stale"), "{stdout}");

    // Refuses to overwrite an unrelated non-baseline JSON file.
    dir.write("other.json", "{\"hello\": \"world\"}\n");
    let (code, _, stderr) = invoke(&dir.path, &["baseline", "--baseline", "other.json"], "");
    assert_eq!(code, EXIT_ERROR);
    assert!(stderr.contains("refusing to overwrite"), "{stderr}");
}

#[test]
fn file_cache_reuses_unchanged_results_and_invalidates_on_rule_file_changes() {
    let dir = TempDir::new("cache-test");
    let cache_dir = TempDir::new("cache-store");
    dir.write(
        "rules/custom.toml",
        "[[rule]]\nid = \"my-rule\"\nwords = [\"护栏\"]\n",
    );
    dir.write(
        ".sloplint.toml",
        "cache = true\nrule-files = [\"rules/custom.toml\"]\n",
    );
    dir.write("a.md", "# 正常\n\n没有命中。\n");
    dir.write("b.md", "# 测试\n\n使用护栏。\n");

    let bin = env!("CARGO_BIN_EXE_sloplint");

    // 1st run populates cache (cachedFiles == 0).
    let out1 = Command::new(bin)
        .args(["check", "--format", "json"])
        .current_dir(&dir.path)
        .env("SLOPLINT_CACHE_DIR", &cache_dir.path)
        .output()
        .expect("run 1");
    assert_eq!(out1.status.code(), Some(1));
    let j1: serde_json::Value = serde_json::from_slice(&out1.stdout).expect("valid json output 1");
    assert_eq!(j1["cachedFiles"].as_u64(), Some(0), "{j1}");
    assert_eq!(j1["issueCount"].as_u64(), Some(1), "{j1}");

    // 2nd run hits cache for all 4 scanned files (`a.md`, `b.md`, `.sloplint.toml`, `rules/custom.toml`).
    let out2 = Command::new(bin)
        .args(["check", "--format", "json"])
        .current_dir(&dir.path)
        .env("SLOPLINT_CACHE_DIR", &cache_dir.path)
        .output()
        .expect("run 2");
    assert_eq!(out2.status.code(), Some(1));
    let j2: serde_json::Value = serde_json::from_slice(&out2.stdout).expect("valid json output 2");
    assert_eq!(j2["cachedFiles"].as_u64(), Some(4), "{j2}");
    assert_eq!(j2["issueCount"].as_u64(), Some(1), "{j2}");

    // Updating the external rule file MUST invalidate the cache immediately!
    dir.write(
        "rules/custom.toml",
        "[[rule]]\nid = \"my-rule\"\nwords = [\"护栏\", \"没有命中\"]\n",
    );
    let out3 = Command::new(bin)
        .args(["check", "--format", "json"])
        .current_dir(&dir.path)
        .env("SLOPLINT_CACHE_DIR", &cache_dir.path)
        .output()
        .expect("run 3");
    assert_eq!(out3.status.code(), Some(1));
    let j3: serde_json::Value = serde_json::from_slice(&out3.stdout).expect("valid json output 3");
    assert_eq!(j3["cachedFiles"].as_u64(), Some(0), "{j3}");
    assert_eq!(j3["issueCount"].as_u64(), Some(2), "{j3}");
}

#[test]
fn stats_reports_clusters_and_suppression_hotspots() {
    let dir = TempDir::new("stats-hotspots");
    dir.write(
        ".sloplint.toml",
        r#"cache = false

[suppressions]
require-reason = true
hotspot-threshold = 2

[[rule]]
id = "jargon"
words = ["护栏"]
"#,
    );
    dir.write(
        "docs/a.md",
        "\
安装安全护栏并验收
检查安全护栏高度
给模型加一道护栏
忽略一：护栏 <!-- sloplint-disable-line jargon: 工程术语一 -->
忽略二：护栏 <!-- sloplint-disable-line jargon: 工程术语二 -->
",
    );

    let (code, stdout, _) = invoke(&dir.path, &["check", "--stats"], "");
    assert_eq!(code, EXIT_VIOLATIONS, "{stdout}");
    assert!(stdout.contains("安全护栏"), "{stdout}");
    assert!(stdout.contains("suppression hotspots"), "{stdout}");
    assert!(stdout.contains("suppressed inline 2 time(s)"), "{stdout}");
    assert!(stdout.contains("工程术语一"), "{stdout}");
}

#[test]
fn tune_rejects_non_tty_and_interactively_previews_and_updates_config() {
    let dir = TempDir::new("tune-flow");
    dir.write(
        ".sloplint.toml",
        r#"# Keep this comment intact
cache = false

[[rule]]
id = "jargon"
words = ["护栏"]
"#,
    );
    dir.write(
        "docs/a.md",
        "安装安全护栏并验收\n检查安全护栏高度\n给模型加一道护栏\n",
    );

    // 1. Non-interactive terminal must fail fast with exit 2 without reading stdin.
    let (code, _, stderr) = invoke_no_stdin_read(&dir.path, &["tune"], false);
    assert_eq!(code, EXIT_ERROR);
    assert!(stderr.contains("interactive terminal"), "{stderr}");

    // 2. Interactive session chooses candidate #1, confirms `y`, and writes
    // `[override.jargon] allow-phrases` while keeping comments intact.
    let (code, stdout, stderr) = invoke_tty(&dir.path, &["tune"], "1\ny\n", true);
    assert_eq!(code, EXIT_OK, "stdout: {stdout}\nstderr: {stderr}");
    assert!(
        stdout.contains("suppresses 2 / 3 hit(s), keeps 1 hit(s)"),
        "{stdout}"
    );
    assert!(
        stdout.contains("saved: [override.jargon] allow-phrases += \"安全护栏\""),
        "{stdout}"
    );

    let updated_cfg = fs::read_to_string(dir.path.join(".sloplint.toml")).expect("read cfg");
    assert!(
        updated_cfg.contains("# Keep this comment intact"),
        "{updated_cfg}"
    );
    assert!(
        updated_cfg.contains("allow-phrases = [\"安全护栏\"]"),
        "{updated_cfg}"
    );

    // Re-running `sloplint check` now leaves only the 1 real hit.
    let (code, stdout, _) = invoke(&dir.path, &["check"], "");
    assert_eq!(code, EXIT_VIOLATIONS, "{stdout}");
    assert!(stdout.contains("found 1 issue(s)"), "{stdout}");

    // Appending a custom phrase to an existing array and baselining remaining hits preserves
    // comments and keeps `.sloplint.toml` valid.
    dir.write(
        "docs/a.md",
        "安装安全护栏并验收\n使用道路护栏。\n给模型加一道护栏\n",
    );
    let (code, _, stderr) = invoke_tty(&dir.path, &["tune"], "e\n道路护栏\ny\n", true);
    assert_eq!(code, EXIT_OK, "stderr: {stderr}");
    let updated2 = fs::read_to_string(dir.path.join(".sloplint.toml")).expect("read cfg 2");
    assert!(
        updated2.contains("安全护栏") && updated2.contains("道路护栏"),
        "{updated2}"
    );

    let (code, _, stderr) = invoke_tty(&dir.path, &["tune"], "b\n", true);
    assert_eq!(code, EXIT_OK, "stderr: {stderr}");
    let (code, stdout, _) = invoke(&dir.path, &["check"], "");
    assert_eq!(code, EXIT_OK, "{stdout}");
    assert!(stdout.contains("baseline: 1 suppressed"), "{stdout}");
}

#[test]
fn antigravity_stop_hook_respects_fail_on_baseline_loop_guards_and_agent_safe_hints() {
    let dir = TempDir::new("git-hook");
    dir.git(&["init"]);
    dir.git(&["config", "user.name", "Test"]);
    dir.git(&["config", "user.email", "test@example.com"]);

    dir.write(
        ".sloplint.toml",
        r#"cache = false
baseline = ".sloplint-baseline.json"
fail-on = "error"

[[rule]]
id = "jargon"
severity = "error"
words = ["落点"]
hint = "若为业务词，运行 sloplint tune 处理"

[[rule]]
id = "soft-style"
severity = "warn"
words = ["delve"]
"#,
    );
    dir.write("legacy.md", "# 历史\n\n存量落点。\n");
    let (bcode, _, berr) = invoke(&dir.path, &["baseline"], "");
    assert_eq!(bcode, EXIT_OK, "{berr}");
    dir.git(&["add", "."]);
    dir.git(&["commit", "-m", "init"]);

    // 1. Warn-only change must NOT block under `fail-on = "error"`.
    dir.write("docs/soft.md", "# Note\n\nLet's delve into it.\n");
    let payload = r#"{"cwd":".","terminationReason":"NO_TOOL_CALL","continuationActive":false}"#;
    let (code, stdout, _) = invoke(&dir.path, &["hook", "antigravity"], payload);
    assert_eq!(code, EXIT_OK);
    assert_eq!(stdout.trim(), "{}");

    // 2. Error-level new hit blocks with agent-safe hint (MUST NOT tell agent to run `sloplint tune`!).
    dir.write("docs/new.md", "# 指南\n\n避免写落点。\n");
    let (code, stdout, stderr) = invoke(
        &dir.path,
        &["hook", "antigravity", "--dry-run", "--stdin"],
        payload,
    );
    assert_eq!(code, EXIT_OK, "stderr: {stderr}");
    assert!(stdout.contains("\"decision\": \"continue\""), "{stdout}");
    assert!(stdout.contains("docs/new.md:3"), "{stdout}");
    assert!(
        !stdout.contains("sloplint tune"),
        "hook must NEVER tell agent to run interactive `sloplint tune`: {stdout}"
    );
    assert!(
        stdout.contains("do not weaken `.sloplint.toml`"),
        "{stdout}"
    );

    // 3. Bare `--dry-run` never reads stdin; bare hook on TTY fails fast.
    let (code, stdout, _) =
        invoke_no_stdin_read(&dir.path, &["hook", "antigravity", "--dry-run"], true);
    assert_eq!(code, EXIT_OK);
    assert!(stdout.contains("\"decision\": \"continue\""), "{stdout}");

    let (code, _, stderr) = invoke_no_stdin_read(&dir.path, &["hook", "antigravity"], true);
    assert_eq!(code, EXIT_ERROR);
    assert!(stderr.contains("--dry-run"), "{stderr}");

    // 4. Loop guards always allow stop (`{}`).
    let loop_payload =
        r#"{"cwd":".","terminationReason":"NO_TOOL_CALL","continuationActive":true}"#;
    let (code, stdout, _) = invoke(&dir.path, &["hook", "antigravity"], loop_payload);
    assert_eq!(code, EXIT_OK);
    assert_eq!(stdout.trim(), "{}");

    let cancel_payload =
        r#"{"cwd":".","terminationReason":"USER_CANCELED","continuationActive":false}"#;
    let (code, stdout, _) = invoke(&dir.path, &["hook", "antigravity"], cancel_payload);
    assert_eq!(code, EXIT_OK);
    assert_eq!(stdout.trim(), "{}");
}

#[test]
fn git_scopes_staged_index_init_atomicity_and_user_fallback_work() {
    let dir = TempDir::new("git-staged");
    dir.git(&["init"]);
    dir.git(&["config", "user.name", "Test"]);
    dir.git(&["config", "user.email", "test@example.com"]);

    dir.write(".agents/hooks.json", "{ broken");
    let (code, _, _) = invoke(&dir.path, &["init", "--hook", "antigravity"], "");
    assert_eq!(code, EXIT_ERROR);
    assert!(!dir.path.join(".sloplint.toml").exists());

    dir.write(".agents/hooks.json", "{}\n");
    let (code, _, stderr) = invoke(&dir.path, &["init", "--hook", "antigravity"], "");
    assert_eq!(code, EXIT_OK, "{stderr}");

    dir.write("docs/guide.md", "# 指南\n\n初始干净。\n");
    dir.git(&["add", "."]);
    dir.git(&["commit", "-m", "init"]);

    // Stage a violation then clean working tree -> `--staged` must STILL fail on index blob.
    dir.write("docs/guide.md", "# 指南\n\n构建/浏览器\n");
    dir.git(&["add", "docs/guide.md"]);
    dir.write("docs/guide.md", "# 指南\n\n工作区已改干净。\n");
    let (code, stdout, _) = invoke(&dir.path, &["check", "--staged"], "");
    assert_eq!(code, EXIT_VIOLATIONS, "{stdout}");
    assert!(stdout.contains("docs/guide.md:3"), "{stdout}");

    // User fallback applies only when project `.sloplint.toml` is absent.
    let user_dir = TempDir::new("user-fallback");
    user_dir.write(
        "rules.toml",
        "[[rule]]\nid = \"personal\"\nwords = [\"个人黑词\"]\n",
    );
    user_dir.write(
        "sloplint.toml",
        "cache = false\nrule-files = [\"rules.toml\"]\n",
    );
    let repo = TempDir::new("repo-no-cfg");
    repo.write("AGENTS.md", "# 指南\n\n包含个人黑词。\n");

    let bin = env!("CARGO_BIN_EXE_sloplint");
    let out1 = Command::new(bin)
        .args(["check"])
        .current_dir(&repo.path)
        .env("SLOPLINT_USER_CONFIG", user_dir.path.join("sloplint.toml"))
        .output()
        .expect("run fallback");
    assert_eq!(out1.status.code(), Some(1));

    // Adding project `.sloplint.toml` completely shields user fallback.
    repo.write(".sloplint.toml", "cache = false\n");
    let out2 = Command::new(bin)
        .args(["check"])
        .current_dir(&repo.path)
        .env("SLOPLINT_USER_CONFIG", user_dir.path.join("sloplint.toml"))
        .output()
        .expect("run shielded");
    assert_eq!(out2.status.code(), Some(0));

    // Invalid UTF-8 explicit file exits 2, directory walk skips it.
    repo.write_bytes("sub/bad.md", &[0xFF, 0xFE]);
    let (code, _, _) = invoke(&repo.path, &["check", "sub"], "");
    assert_eq!(code, EXIT_OK);
    let (code, _, _) = invoke(&repo.path, &["check", "sub/bad.md"], "");
    assert_eq!(code, EXIT_ERROR);
}

#[test]
fn stdin_cli_filters_git_base_subdir_and_git_config_boundary_work() {
    let dir = TempDir::new("cli-boundaries");
    dir.git(&["init"]);
    dir.git(&["config", "user.name", "Test"]);
    dir.git(&["config", "user.email", "test@example.com"]);

    dir.write(
        ".sloplint.toml",
        "cache = false\n\n[[rule]]\nid = \"repo-only\"\nwords = [\"项目专词\"]\n",
    );
    dir.write("a/ok.md", "# 正常\n");
    dir.write("b/ok.md", "# 正常\n");
    dir.git(&["add", "."]);
    dir.git(&["commit", "-m", "init"]);

    // 1. `--stdin` + `--stdin-filename` routes to Rust comment scanner; `--rule` enables an
    // off-by-default rule while silencing other rules.
    let (code, stdout, stderr) = invoke(
        &dir.path,
        &[
            "check",
            "--stdin",
            "--stdin-filename",
            "src/demo.rs",
            "--rule",
            "forbid-cjk-comments",
        ],
        "// 中文注释 构建/浏览器\n",
    );
    assert_eq!(code, EXIT_VIOLATIONS, "stderr: {stderr}");
    assert!(stdout.contains("[forbid-cjk-comments]"), "{stdout}");
    assert!(!stdout.contains("[zh-slash]"), "{stdout}");

    // 2. `--no-config` / `--isolated` ignore repo custom rules.
    let (code, stdout, _) = invoke(
        &dir.path,
        &["check", "--isolated", "--stdin"],
        "包含项目专词。\n",
    );
    assert_eq!(code, EXIT_OK, "{stdout}");

    // 3. `--base=<ref>` rejects leading `-` refs to prevent Git flag injection.
    let (code, _, stderr) = invoke(&dir.path, &["check", "--base=--exec=evil"], "");
    assert_eq!(code, EXIT_ERROR);
    assert!(stderr.contains("invalid --base ref"), "{stderr}");

    // 4. Invoking `--changed` and `--base HEAD` inside subdirectory `b/` scopes results to `b/`.
    dir.write("a/bad.md", "构建/浏览器\n");
    dir.write("b/bad.md", "项目专词\n");
    let sub_b = dir.path.join("b");
    for flag_args in [
        &["check", "--changed"][..],
        &["check", "--base", "HEAD"][..],
    ] {
        let (code, stdout, stderr) = invoke(&sub_b, flag_args, "");
        assert_eq!(code, EXIT_VIOLATIONS, "args={flag_args:?} stderr={stderr}");
        assert!(
            stdout.contains("bad.md") && stdout.contains("[repo-only]"),
            "{stdout}"
        );
        assert!(!stdout.contains("a/bad.md"), "leaked outside cwd: {stdout}");
    }

    // 5. Inner `.git` closed boundary stops upward `.sloplint.toml` search (parent config does
    // not leak into a nested repository).
    let inner = dir.path.join("nested-repo");
    fs::create_dir_all(inner.join(".git")).expect("create inner .git");
    fs::write(inner.join("doc.md"), "包含项目专词。\n").expect("write inner doc");
    let (code, stdout, stderr) = invoke(&inner, &["check"], "");
    assert_eq!(
        code, EXIT_OK,
        "parent config leaked across .git boundary: stdout={stdout} stderr={stderr}"
    );
}

#[test]
fn respect_gitignore_dot_ignore_and_no_exclude_are_independent() {
    let dir = TempDir::new("ignore-align");
    dir.git(&["init"]);
    dir.write(".gitignore", "gitignored.md\n");
    dir.write(".ignore", "dotignored.md\n");
    dir.write(
        ".sloplint.toml",
        "cache = false\nexclude = [\"excluded.md\"]\n",
    );
    dir.write("gitignored.md", "构建/浏览器\n");
    dir.write("dotignored.md", "构建/浏览器\n");
    dir.write("excluded.md", "构建/浏览器\n");
    dir.write("docs/normal.md", "# 正常\n");

    // 1. Defaults: directory walk skips `.gitignore`, `.ignore`, and `exclude`.
    let (code, stdout, stderr) = invoke(&dir.path, &["check"], "");
    assert_eq!(code, EXIT_OK, "stdout={stdout} stderr={stderr}");

    // 2. Explicit file paths bypass `.gitignore`/`.ignore`, while still honoring `exclude`.
    let (code, stdout, _) = invoke(&dir.path, &["check", "gitignored.md"], "");
    assert_eq!(code, EXIT_VIOLATIONS, "{stdout}");
    let (code, stdout, _) = invoke(&dir.path, &["check", "excluded.md"], "");
    assert_eq!(
        code, EXIT_OK,
        "excluded explicit file must be skipped: {stdout}"
    );

    // 3. `--respect-gitignore=false` scans `.gitignore` & `.ignore` while STILL honoring `exclude`.
    let (code, stdout, _) = invoke(&dir.path, &["check", "--respect-gitignore=false"], "");
    assert_eq!(code, EXIT_VIOLATIONS, "{stdout}");
    assert!(stdout.contains("gitignored.md"), "{stdout}");
    assert!(stdout.contains("dotignored.md"), "{stdout}");
    assert!(!stdout.contains("excluded.md"), "{stdout}");

    // 4. `--no-exclude` scans `exclude` (dir walk & explicit file) while STILL honoring `.gitignore`/`.ignore`.
    let (code, stdout, _) = invoke(&dir.path, &["check", "--no-exclude"], "");
    assert_eq!(code, EXIT_VIOLATIONS, "{stdout}");
    assert!(stdout.contains("excluded.md"), "{stdout}");
    assert!(!stdout.contains("gitignored.md"), "{stdout}");
    assert!(!stdout.contains("dotignored.md"), "{stdout}");

    // 5. Config `respect-gitignore = false` works; CLI `--respect-gitignore` re-enables it
    // cleanly even when followed by a positional path.
    dir.write(
        ".sloplint.toml",
        "cache = false\nrespect-gitignore = false\nexclude = [\"excluded.md\"]\n",
    );
    let (code, stdout, _) = invoke(&dir.path, &["check"], "");
    assert_eq!(code, EXIT_VIOLATIONS, "{stdout}");
    assert!(
        stdout.contains("gitignored.md") && stdout.contains("dotignored.md"),
        "{stdout}"
    );
    assert!(!stdout.contains("excluded.md"), "{stdout}");

    let (code, stdout, stderr) = invoke(&dir.path, &["check", "--respect-gitignore", "."], "");
    assert_eq!(code, EXIT_OK, "stdout={stdout} stderr={stderr}");

    // 6. `--no-ignore` bypasses both ignore files and `exclude`, while `--include` scopes results.
    let (code, stdout, _) = invoke(
        &dir.path,
        &["check", "--no-ignore", "--include", "excluded.md"],
        "",
    );
    assert_eq!(code, EXIT_VIOLATIONS, "{stdout}");
    assert!(stdout.contains("excluded.md"), "{stdout}");
    assert!(!stdout.contains("gitignored.md"), "{stdout}");
}

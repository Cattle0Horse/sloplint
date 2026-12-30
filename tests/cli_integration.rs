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

fn invoke(cwd: &Path, args: &[&str], stdin: &str) -> (u8, String, String) {
    let mut os_args = vec![OsString::from("sloplint")];
    os_args.extend(args.iter().map(OsString::from));
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let code = run(
        os_args,
        cwd,
        Cursor::new(stdin.as_bytes()),
        false,
        &mut stdout,
        &mut stderr,
    );
    (
        code,
        String::from_utf8(stdout).expect("utf8 stdout"),
        String::from_utf8(stderr).expect("utf8 stderr"),
    )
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
fn check_supports_terms_files_per_file_ignores_path_normalization_and_formats() {
    let dir = TempDir::new("cli-paths");
    dir.write(
        "dict/shared.toml",
        "words = [\"纯禁用词\"]\nallow-phrases = [\"悬浮卡片\"]\n\n[terms]\n\"浮卡\" = \"悬浮卡片\"\n\"护栏\" = \"静态检查\"\n\"秒级\" = \"可验证行为边界\"\n",
    );
    dir.write(
        ".sloplint.toml",
        r#"#:schema https://raw.githubusercontent.com/Cattle0Horse/sloplint/main/schema/sloplint.schema.json
exclude = ["content/**"]

[rules]
forbid-cjk-comments = true

[forbid-cjk-comments]
paths = ["src/**"]

[banned-terms]
terms-files = ["dict/shared.toml"]
words = ["内联纯词"]
allow-terms = ["秒级"]
allow-phrases = ["道路护栏"]

[banned-terms.terms]
"旧词" = "新词"

[per-file-ignores]
"docs/legacy.md" = ["zh-slash"]
"#,
    );
    dir.write(
        "AGENTS.md",
        "# 指南\n\n干净的中文文档，秒级已放行，悬浮卡片与道路护栏也放行。\n",
    );
    dir.write(
        "docs/bad.md",
        "# 说明\n\n检查构建/浏览器、护栏、纯禁用词、内联纯词和旧词。\n",
    );
    dir.write(
        "docs/legacy.md",
        "# 旧文档\n\n放行构建/浏览器但拦截护栏。\n",
    );
    dir.write(
        "content/post.md",
        "# 博客\n\n这里有构建/浏览器和护栏，但被排除了。\n",
    );
    dir.write("src/app.ts", "// 中文源码注释\nexport const ok = 1\n");

    // Clean explicit file passes (including exempted term).
    let (code, stdout, _) = invoke(&dir.path, &["check", "AGENTS.md"], "");
    assert_eq!(code, EXIT_OK, "{stdout}");

    // Excluded file cannot bypass `exclude` via `..`, and reports skipped count cleanly.
    let (code, stdout, _) = invoke(&dir.path, &["check", "docs/../content/post.md"], "");
    assert_eq!(code, EXIT_OK, "{stdout}");
    assert!(stdout.contains("skipped by include/exclude"), "{stdout}");

    let (code, stdout, _) = invoke(&dir.path, &["check", "--no-ignore", "content/post.md"], "");
    assert_eq!(code, EXIT_VIOLATIONS, "{stdout}");

    // `[per-file-ignores]` suppresses only `zh-slash` on `docs/legacy.md`, keeping `banned-terms`
    // and emitting only the `banned-terms` false-positive hint.
    let (code, stdout, _) = invoke(&dir.path, &["check", "docs/legacy.md"], "");
    assert_eq!(code, EXIT_VIOLATIONS, "{stdout}");
    assert!(stdout.contains("[banned-terms]"), "{stdout}");
    assert!(stdout.contains("banned-terms.allow-phrases"), "{stdout}");
    assert!(!stdout.contains("[zh-slash]"), "{stdout}");
    assert!(!stdout.contains("zh-slash.allow"), "{stdout}");

    // Explicit directory scans only files within that directory and emits JSON cleanly.
    let (code, stdout, _) = invoke(&dir.path, &["check", "--format", "json", "docs"], "");
    assert_eq!(code, EXIT_VIOLATIONS);
    assert!(stdout.contains("\"issueCount\": 6"), "{stdout}");
    assert!(stdout.contains("docs/bad.md"), "{stdout}");
    assert!(stdout.contains("静态检查"), "{stdout}");

    // Full repo scan catches docs/bad.md, docs/legacy.md, and src/app.ts while skipping content/.
    let (code, stdout, _) = invoke(&dir.path, &["check", "--format", "github"], "");
    assert_eq!(code, EXIT_VIOLATIONS);
    assert!(stdout.contains("::error file=docs/bad.md"), "{stdout}");
    assert!(stdout.contains("::error file=src/app.ts"), "{stdout}");
    assert!(!stdout.contains("content/post.md"), "{stdout}");
}

#[test]
fn git_scopes_upward_config_staged_index_and_subdir_execution_work_together() {
    let dir = TempDir::new("git-subdir");
    dir.git(&["init"]);
    dir.git(&["config", "user.name", "Test"]);
    dir.git(&["config", "user.email", "test@example.com"]);

    dir.write(
        ".sloplint.toml",
        "[rules]\nforbid-cjk-comments = true\n\n[forbid-cjk-comments]\npaths = [\"src/**\"]\n\n[banned-terms.terms]\n\"落点\" = \"归属位置\"\n",
    );
    dir.write("legacy.md", "# 历史\n\n存量落点与构建/浏览器。\n");
    dir.write("docs/guide.md", "# 指南\n\n初始干净内容。\n");
    dir.write("build/generated.md", "# 构建产物\n\n这里有构建/浏览器。\n");
    dir.git(&["add", "."]);
    dir.git(&["commit", "-m", "init"]);

    // 1. Subdirectory execution discovers root `.sloplint.toml` upward and resolves Git paths cleanly.
    dir.write("docs/guide.md", "# 指南\n\n新增落点。\n");
    let docs_dir = dir.path.join("docs");
    let (code, stdout, stderr) = invoke(&docs_dir, &["check", "--changed"], "");
    assert_eq!(code, EXIT_VIOLATIONS, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stdout.contains("guide.md:3"), "{stdout}");
    assert!(!stdout.contains("legacy.md"), "{stdout}");

    let (code, stdout, stderr) = invoke(&docs_dir, &["check", "--base", "HEAD"], "");
    assert_eq!(code, EXIT_VIOLATIONS, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stdout.contains("guide.md:3"), "{stdout}");

    // 2. `--staged` reads the Git index snapshot rather than the working tree.
    dir.git(&["add", "docs/guide.md"]);
    // Clean the working tree file AFTER staging the violation: `--staged` must STILL fail!
    dir.write("docs/guide.md", "# 指南\n\n工作区已改干净。\n");
    let (code, stdout, stderr) = invoke(&dir.path, &["check", "--staged"], "");
    assert_eq!(code, EXIT_VIOLATIONS, "stdout: {stdout}\nstderr: {stderr}");
    assert!(stdout.contains("docs/guide.md:3"), "{stdout}");

    // 3. `--no-ignore` inside a Git repo must NOT drop `build/` directories.
    let (code, stdout, _) = invoke(&dir.path, &["check", "--no-ignore", "build"], "");
    assert_eq!(code, EXIT_VIOLATIONS, "{stdout}");
    assert!(stdout.contains("build/generated.md"), "{stdout}");

    // 4. `--base` rejects Git option injection (leading `-`).
    let (code, _, stderr) = invoke(&dir.path, &["check", "--base=--output=evil.txt"], "");
    assert_eq!(code, EXIT_ERROR);
    assert!(stderr.contains("invalid --base"), "{stderr}");
    assert!(!dir.path.join("evil.txt").exists());
}

#[test]
fn antigravity_stop_hook_respects_loop_guards_relative_cwd_and_dry_run() {
    let dir = TempDir::new("git-hook");
    dir.git(&["init"]);
    dir.git(&["config", "user.name", "Test"]);
    dir.git(&["config", "user.email", "test@example.com"]);

    dir.write(
        ".sloplint.toml",
        "[banned-terms.terms]\n\"落点\" = \"归属位置\"\n",
    );
    dir.write("legacy.md", "# 历史\n\n存量落点与构建/浏览器。\n");
    dir.git(&["add", ".sloplint.toml", "legacy.md"]);
    dir.git(&["commit", "-m", "init"]);

    // Clean working tree -> Stop hook returns `{}`.
    let clean_payload =
        r#"{"cwd":".","terminationReason":"NO_TOOL_CALL","continuationActive":false}"#;
    let (code, stdout, _) = invoke(&dir.path, &["hook", "antigravity"], clean_payload);
    assert_eq!(code, EXIT_OK);
    assert_eq!(stdout.trim(), "{}");

    // Modified file in subdir with relative `cwd` + `--dry-run --stdin`.
    dir.write("docs/new.md", "# 指南\n\n避免写落点。\n");
    let sub_payload =
        r#"{"cwd":"docs","terminationReason":"NO_TOOL_CALL","continuationActive":false}"#;
    let (code, stdout, stderr) = invoke(
        &dir.path,
        &["hook", "antigravity", "--dry-run", "--stdin"],
        sub_payload,
    );
    assert_eq!(code, EXIT_OK);
    assert!(stdout.contains("\"decision\": \"continue\""), "{stdout}");
    assert!(stdout.contains("new.md:3"), "{stdout}");
    assert!(stdout.contains("banned-terms.allow-phrases"), "{stdout}");
    assert!(stderr.contains("dry-run"), "{stderr}");

    // Bare `--dry-run` (without `--stdin`) must NEVER read stdin — neither in a TTY nor in
    // a non-interactive shell with an open stdin pipe.
    for is_tty in [false, true] {
        let (code, stdout, stderr) =
            invoke_no_stdin_read(&dir.path, &["hook", "antigravity", "--dry-run"], is_tty);
        assert_eq!(code, EXIT_OK, "stderr: {stderr}");
        assert!(stdout.contains("\"decision\": \"continue\""), "{stdout}");
        assert!(stdout.contains("docs/new.md:3"), "{stdout}");
        assert!(stderr.contains("dry-run"), "{stderr}");
    }

    // Running `hook antigravity` (without `--dry-run`) directly in an interactive terminal
    // must fail fast instead of blocking forever waiting for EOF on stdin.
    let (code, stdout, stderr) = invoke_no_stdin_read(&dir.path, &["hook", "antigravity"], true);
    assert_eq!(code, EXIT_ERROR);
    assert!(stdout.is_empty(), "{stdout}");
    assert!(stderr.contains("--dry-run"), "{stderr}");

    // Loop protection: continuationActive = true must always allow stop (`{}`).
    let loop_payload =
        r#"{"cwd":".","terminationReason":"NO_TOOL_CALL","continuationActive":true}"#;
    let (code, stdout, _) = invoke(&dir.path, &["hook", "antigravity"], loop_payload);
    assert_eq!(code, EXIT_OK);
    assert_eq!(stdout.trim(), "{}");

    // Non-normal stop reason must always allow stop (`{}`).
    let cancel_payload =
        r#"{"cwd":".","terminationReason":"USER_CANCELED","continuationActive":false}"#;
    let (code, stdout, _) = invoke(&dir.path, &["hook", "antigravity"], cancel_payload);
    assert_eq!(code, EXIT_OK);
    assert_eq!(stdout.trim(), "{}");
}

#[test]
fn init_is_atomic_on_invalid_hooks_json_and_config_flags_are_validated() {
    let dir = TempDir::new("init-config");
    dir.write(".agents/hooks.json", "{ broken json");

    // Failed hook merge must NOT leave a stray `.sloplint.toml` on disk.
    let (code, _, stderr) = invoke(&dir.path, &["init", "--hook", "antigravity"], "");
    assert_eq!(code, EXIT_ERROR);
    assert!(stderr.contains("hooks.json"), "{stderr}");
    assert!(!dir.path.join(".sloplint.toml").exists());

    // Valid existing hooks.json merges cleanly.
    dir.write(
        ".agents/hooks.json",
        "{\n  \"existing\": {\n    \"enabled\": true\n  }\n}\n",
    );
    let (code, stdout, stderr) = invoke(&dir.path, &["init", "--hook", "antigravity"], "");
    assert_eq!(code, EXIT_OK, "stderr: {stderr}");
    assert!(stdout.contains("created .sloplint.toml"), "{stdout}");

    let (code, _, stderr) = invoke(&dir.path, &["init"], "");
    assert_eq!(code, EXIT_ERROR);
    assert!(stderr.contains("already exists"), "{stderr}");

    let hooks_raw = fs::read_to_string(dir.path.join(".agents/hooks.json")).expect("read hooks");
    assert!(hooks_raw.contains("\"existing\""), "{hooks_raw}");
    assert!(hooks_raw.contains("\"sloplint\""), "{hooks_raw}");

    let (code, stdout, stderr) = invoke(&dir.path, &["config", "check", "--require-schema"], "");
    assert_eq!(code, EXIT_OK, "stderr: {stderr}");
    assert!(stdout.contains("verified"), "{stdout}");

    // `config show --require-schema` and `--stdin-filename` without `--stdin` must error.
    let (code, _, stderr) = invoke(&dir.path, &["config", "show", "--require-schema"], "");
    assert_eq!(code, EXIT_ERROR);
    assert!(stderr.contains("--require-schema"), "{stderr}");

    let (code, _, stderr) = invoke(&dir.path, &["check", "--stdin-filename", "a.md"], "");
    assert_eq!(code, EXIT_ERROR);
    assert!(stderr.contains("--stdin"), "{stderr}");
}

#[test]
fn stdin_honors_forbid_cjk_paths_and_github_format_escapes_file_properties() {
    let dir = TempDir::new("stdin-github");
    dir.write(
        ".sloplint.toml",
        "[rules]\nforbid-cjk-comments = true\n\n[forbid-cjk-comments]\npaths = [\"src/**\"]\n",
    );

    // `src/app.ts` matches `forbid-cjk-comments.paths` -> flagged.
    let (code, stdout, _) = invoke(
        &dir.path,
        &["check", "--stdin", "--stdin-filename", "src/app.ts"],
        "// 中文注释\nconst x = 1;\n",
    );
    assert_eq!(code, EXIT_VIOLATIONS, "{stdout}");
    assert!(stdout.contains("[forbid-cjk-comments]"), "{stdout}");

    // `scripts/tool.ts` is outside `src/**` -> clean.
    let (code, stdout, _) = invoke(
        &dir.path,
        &["check", "--stdin", "--stdin-filename", "scripts/tool.ts"],
        "// 中文注释\nconst x = 1;\n",
    );
    assert_eq!(code, EXIT_OK, "{stdout}");

    // GitHub Actions `file` property escapes colons and commas cleanly.
    let (code, stdout, _) = invoke(
        &dir.path,
        &[
            "check",
            "--stdin",
            "--stdin-filename",
            "C:/repo/a,b.md",
            "--format",
            "github",
        ],
        "构建/浏览器\n",
    );
    assert_eq!(code, EXIT_VIOLATIONS, "{stdout}");
    assert!(
        stdout.contains("::error file=C%3A/repo/a%2Cb.md,"),
        "{stdout}"
    );
}

#[test]
fn mixed_explicit_file_and_dir_with_invalid_utf8_and_parallel_batch_determinism() {
    let dir = TempDir::new("utf8-parallel");
    dir.write("ok.md", "# 正常文档\n");
    dir.write_bytes("sub/bad_utf8.md", &[0xFF, 0xFE, 0x80]);

    // Directory walk skips non-UTF-8 files even when an explicit clean file is also passed.
    let (code, stdout, stderr) = invoke(&dir.path, &["check", "ok.md", "sub"], "");
    assert_eq!(code, EXIT_OK, "stdout: {stdout}\nstderr: {stderr}");

    // Passing the invalid UTF-8 file explicitly still exits 2.
    let (code, _, stderr) = invoke(&dir.path, &["check", "sub/bad_utf8.md"], "");
    assert_eq!(code, EXIT_ERROR);
    assert!(stderr.contains("UTF-8"), "{stderr}");

    // Parallel batch (>= 16 files) produces deterministic sorted diagnostics.
    for i in 0..20 {
        dir.write(&format!("batch/file_{i:02}.md"), "# 标题\n\n构建/浏览器\n");
    }
    let (code1, out1, _) = invoke(&dir.path, &["check", "batch"], "");
    let (code2, out2, _) = invoke(&dir.path, &["check", "batch"], "");
    assert_eq!(code1, EXIT_VIOLATIONS);
    assert_eq!(code2, EXIT_VIOLATIONS);
    assert_eq!(out1, out2);
    assert!(out1.contains("20 issue(s)"), "{out1}");
}

#[test]
fn user_fallback_config_applies_only_when_project_config_is_absent() {
    let user_dir = TempDir::new("user-cfg");
    user_dir.write("terms.toml", "[terms]\n\"个人黑词\" = \"换个词\"\n");
    user_dir.write(
        "sloplint.toml",
        "[banned-terms]\nterms-files = [\"terms.toml\"]\n",
    );
    let user_cfg_path = user_dir.path.join("sloplint.toml");

    let repo_dir = TempDir::new("repo-fallback");
    repo_dir.write("AGENTS.md", "# 指南\n\n包含个人黑词。\n");

    let bin = env!("CARGO_BIN_EXE_sloplint");

    // 1. Without project `.sloplint.toml`, user fallback config takes effect.
    let out = Command::new(bin)
        .args(["check"])
        .current_dir(&repo_dir.path)
        .env("SLOPLINT_USER_CONFIG", &user_cfg_path)
        .output()
        .expect("run sloplint");
    assert_eq!(out.status.code(), Some(i32::from(EXIT_VIOLATIONS)));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("个人黑词"), "{stdout}");

    // 2. `--isolated` ignores user fallback config.
    let out = Command::new(bin)
        .args(["check", "--isolated"])
        .current_dir(&repo_dir.path)
        .env("SLOPLINT_USER_CONFIG", &user_cfg_path)
        .output()
        .expect("run sloplint");
    assert_eq!(out.status.code(), Some(i32::from(EXIT_OK)));

    // 3. Adding a project `.sloplint.toml` completely shadows (never merges) user fallback config.
    repo_dir.write(".sloplint.toml", "[rules]\nbanned-terms = true\n");
    let out = Command::new(bin)
        .args(["check"])
        .current_dir(&repo_dir.path)
        .env("SLOPLINT_USER_CONFIG", &user_cfg_path)
        .output()
        .expect("run sloplint");
    assert_eq!(out.status.code(), Some(i32::from(EXIT_OK)));
}

#[test]
fn custom_per_rule_hints_override_or_disable_default_hints_in_check_and_hook() {
    let dir = TempDir::new("custom-hints");
    dir.git(&["init"]);
    dir.git(&["config", "user.name", "Test"]);
    dir.git(&["config", "user.email", "test@example.com"]);

    dir.write(
        ".sloplint.toml",
        "[zh-slash]\nhint = \"\"\n\n[banned-terms]\nhint = \"误报请补充到 dotfiles/sloplint/terms.toml\"\n\n[banned-terms.terms]\n\"落点\" = \"归属位置\"\n",
    );
    dir.git(&["add", ".sloplint.toml"]);
    dir.git(&["commit", "-m", "init"]);

    dir.write("doc.md", "检查构建/浏览器和落点。\n");

    // `check` prints custom banned-terms hint and suppresses empty zh-slash hint.
    let (code, stdout, _) = invoke(&dir.path, &["check", "doc.md"], "");
    assert_eq!(code, EXIT_VIOLATIONS, "{stdout}");
    assert!(
        stdout.contains("hint: 误报请补充到 dotfiles/sloplint/terms.toml"),
        "{stdout}"
    );
    assert!(!stdout.contains("zh-slash.allow"), "{stdout}");
    assert!(!stdout.contains("banned-terms.allow-phrases"), "{stdout}");

    // `hook antigravity` uses the same custom hint and suppresses empty zh-slash hint.
    let payload = r#"{"cwd":".","terminationReason":"NO_TOOL_CALL","continuationActive":false}"#;
    let (code, stdout, _) = invoke(&dir.path, &["hook", "antigravity"], payload);
    assert_eq!(code, EXIT_OK);
    assert!(
        stdout.contains("误报请补充到 dotfiles/sloplint/terms.toml"),
        "{stdout}"
    );
    assert!(!stdout.contains("zh-slash.allow"), "{stdout}");
}

#[test]
fn config_show_displays_effective_settings_without_reading_stdin_or_scanning_workspace() {
    let dir = TempDir::new("config-show");
    dir.write(
        ".sloplint.toml",
        "exclude = [\"vendor/**\"]\n\n[banned-terms.terms]\n\"落点\" = \"归属位置\"\n",
    );
    dir.write("docs/guide.md", "# 指南\n");

    let (code, stdout, stderr) = invoke_no_stdin_read(&dir.path, &["config", "show"], true);
    assert_eq!(code, EXIT_OK, "stderr: {stderr}");
    assert!(stdout.contains("config source:"), "{stdout}");
    assert!(stdout.contains(".sloplint.toml"), "{stdout}");
    assert!(stdout.contains("vendor/**"), "{stdout}");
    assert!(stdout.contains("active=1"), "{stdout}");
    assert!(!stdout.contains("matched workspace files"), "{stdout}");
}

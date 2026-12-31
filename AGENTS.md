# 仓库指南

`sloplint` 是面向多仓库复用的单职责 Rust CLI 与 `prek` Hook 工具，用于静态检查中英文文档与源码注释中的模型表达癖好、复制残留与注释质量，提供统一声明式规则、旧账基线、文件级本地缓存、交互式分诊与 Antigravity `Stop` 生命周期 Hook 支持

## 架构边界与不变量

- **单向分层与公开面**：[src/lib.rs](src/lib.rs) 对外仅暴露纯内存检查接口、聚类与配置类型（`cli` 为带 `#[doc(hidden)]` 的内部入口）；模块依赖严格单向无环（`main.rs` → `cli` → `files` → `config` → `lint`），`src/lint/` 保持纯内存无 I/O，文件系统遍历、`.gitignore`、Git 变更探测、基线与本地缓存集中在 `src/files/`，由 [tests/repo_invariants.rs](tests/repo_invariants.rs) 自动检查
- **依赖边界**：避免引入带原生构建链的重型依赖（如 `tree-sitter`），CLI 解析、Markdown 解析、TOML 读写与保格式编辑、JSON 编解码、跨平台目录定位与 SHA-256 均复用纯 Rust 成熟 crate（`aho-corasick`、`clap`、`dirs`、`ignore`、`pulldown-cmark`、`serde`、`serde_json`、`sha2`、`toml`、`toml_edit`），由 [tests/repo_invariants.rs](tests/repo_invariants.rs) 锁定直接依赖清单
- **派生契约自动校验**：[schema/sloplint.schema.json](schema/sloplint.schema.json)、[schema/rules.schema.json](schema/rules.schema.json)、`src/config.rs` 与 `src/lint/rule_pack.rs` 键集、`RULES_CATALOG` 与 `STARTER_CONFIG` 的一致性由 `just check-invariants` 强制锁定，禁止单边改动
- **引擎与主观词库解耦**：二进制本体仅内置极少数低误报结构硬规则（`zh-slash`、`list-semicolons`、`forbid-cjk-comments`、`chat-artifacts`、`elision-comments`），不写死任何主观淘汰词表；中英文词表与有界间隔句式均通过外部 TOML 规则包（[schema/rules.schema.json](schema/rules.schema.json)）或内联 `[[rule]]` 声明，增删规则无需重新编译
- **配置发现与优先级**：沿当前目录向上查找 `.sloplint.toml`（遇 `.git` 闭边界停止，遇 `$HOME` 开边界停止），按命令行显式 `--config` > 项目 `.sloplint.toml` > 用户级兜底配置（`$SLOPLINT_USER_CONFIG`、`$XDG_CONFIG_HOME/sloplint/sloplint.toml`、`~/.config/sloplint/sloplint.toml`、`%APPDATA%/sloplint/sloplint.toml` 或 `~/.sloplint.toml`）解析；项目配置存在时完全屏蔽用户级配置且不合并，传 `--no-config` 或 `--isolated` 忽略全部配置文件
- **全仓默认扫描加显式排除**：默认遵守 `.gitignore`、`.ignore` 与 `.git/info/exclude`（可通过 `respect-gitignore = false` 或 `--respect-gitignore=false` 关闭，与 `exclude` 及 `--no-exclude` 独立控制，显式单文件路径绕过 `.gitignore` 但仍受 `exclude` 约束），跳过常见锁文件与二进制文件；按文件类型自动路由 Markdown 正文扫描或 6 类源码注释扫描（中英文注释均覆盖），`prose` 作用域默认跳过 Markdown 引用块、行内代码、代码块与 URL
- **基线、缓存与只读检查**：`check` 不自动改写源码，仅通过 `baseline` 冻结历史债务（内容指纹 + 计数抵消，`--prune` 只删不增），文件级缓存存在项目外用户缓存目录并绑定生效配置与规则文件哈希
- **交互分诊与 Hook 提示隔离**：`sloplint tune` 仅限交互终端，非交互立即退出 `2`；`sloplint hook antigravity` 仅在命中达到 `fail-on` 门槛时拦截，在 `continuationActive == true` 或 `terminationReason != "NO_TOOL_CALL"` 时必须直接输出 `{}` 放行，且绝不向 Agent 输出交互命令或鼓励其放宽 `.sloplint.toml`
- **退出码契约**：`0` 表示通过或执行完成，`1` 表示 `check` 发现达到 `fail-on` 门槛的违规，`2` 表示参数、配置、规则样例自检或 I/O 错误
- **日期版本发布**：对外 Git tag 采用 `YYYY.MM.DD`（同日修订追加 `.N`），不加 `v` 前缀；`Cargo.toml` 保留合规 SemVer，Release 构建通过 `SLOPLINT_VERSION` 将日期 tag 注入 `--version`
- **工作流与工具链锁定**：开发辅助工具统一由 [mise.toml](mise.toml) 与 [mise.lock](mise.lock) 锁定；`.github/workflows/` 第三方 `uses:` 锁为完整 40 位 Commit SHA 并显式固定工具版本，顶层 `permissions: {}`、按 job 授最小权限、`persist-credentials: false`

## 常用入口

- 常用顶层命令：`just check`、`just format`、`just test`、`just build`、`just setup`
- 完整清单可执行 `just --list --group <setup|maintain|format|check|test|dev>` 或 `just --list` 查看

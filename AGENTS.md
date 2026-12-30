# 仓库指南

`sloplint` 是面向多仓库复用的单职责 Rust CLI 与 `prek` Hook 工具，用于静态检查文档与代码注释中的模型表达癖好、黑话与注释语言边界，并内置 Antigravity `Stop` 生命周期 Hook 支持

## 架构边界与不变量

- **单向分层与公开面**：[src/lib.rs](src/lib.rs) 对外仅暴露纯内存检查接口与配置类型（`cli` 为带 `#[doc(hidden)]` 的内部入口）；模块依赖严格单向无环（`main.rs` → `cli` → `files` → `config` → `lint`，`json` 为独立工具模块），`src/lint/` 保持纯内存无 I/O，文件系统遍历、`.gitignore` 与 Git 变更探测集中在 `src/files/`，由 [tests/repo_invariants.rs](tests/repo_invariants.rs) 自动检查
- **精简依赖树**：避免引入 `clap`、`serde`、`schemars` 等过程宏依赖，仅维持 `ignore`、`lexopt` 与 `aho-corasick`（零新增传递依赖）；`.sloplint.toml` 解析与 JSON 编解码在仓库内以零依赖纯 Rust 实现
- **派生契约自动校验**：[schema/sloplint.schema.json](schema/sloplint.schema.json)、[schema/terms.schema.json](schema/terms.schema.json)、`src/config.rs` 键集、`RULES_CATALOG` 与 `STARTER_CONFIG` 的一致性由 `just check-invariants` 强制锁定，禁止单边改动
- **引擎与词库彻底解耦**：二进制与本仓库均不内置或预设淘汰词表，也不做 `include_str!` 编译期嵌入；仅提供 [schema/terms.schema.json](schema/terms.schema.json) 契约、`allow-phrases` 超串豁免与误报提示，由用户在个人配置仓库或目标仓库维护词表，通过 `terms-files` 或用户级兜底配置引用，增删词库无需重新编译
- **配置发现与优先级**：沿当前目录向上查找 `.sloplint.toml`（遇 `.git` 闭边界停止，遇 `$HOME` 开边界停止），按命令行显式 `--config` > 项目 `.sloplint.toml` > 用户级兜底配置（`$SLOPLINT_USER_CONFIG`、`$XDG_CONFIG_HOME/sloplint/sloplint.toml`、`~/.config/sloplint/sloplint.toml`、`%APPDATA%/sloplint/sloplint.toml` 或 `~/.sloplint.toml`）解析；项目配置存在时完全屏蔽用户级配置且不合并，传 `--no-config` 或 `--isolated` 忽略全部配置文件
- **全仓默认扫描加显式排除**：遵循 `.gitignore`，跳过常见锁文件与二进制文件；按文件类型自动路由 Markdown 正文扫描或语言专属注释扫描，不由工具内置不透明的文件白名单，按仓排除统一在 `.sloplint.toml` 的 `exclude` 或 `[per-file-ignores]` 中声明
- **只读检查不做自动改写**：不提供自动 `fix` 或 `format` 命令，避免机械替换破坏中文语义；所有诊断给出精确 `file:line:col` 与规则 ID
- **Antigravity `Stop` hook 防循环契约**：`sloplint hook antigravity` 在 `continuationActive == true` 或 `terminationReason != "NO_TOOL_CALL"` 时必须直接输出 `{}` 放行，仅扫描本次 Git 变更文件
- **退出码契约**：`0` 表示通过或执行完成，`1` 表示 `check` 发现违规，`2` 表示参数、配置或 I/O 错误
- **日期版本发布**：对外 Git tag 采用 `YYYY.MM.DD`（同日修订追加 `.N`），不加 `v` 前缀；`Cargo.toml` 保留合规 SemVer，Release 构建通过 `SLOPLINT_VERSION` 将日期 tag 注入 `--version`
- **工作流与工具链锁定**：开发辅助工具统一由 [mise.toml](mise.toml) 与 [mise.lock](mise.lock) 锁定；`.github/workflows/` 第三方 `uses:` 锁为完整 40 位 Commit SHA 并显式固定工具版本，顶层 `permissions: {}`、按 job 授最小权限、`persist-credentials: false`

## 常用入口

- 常用顶层命令：`just check`、`just format`、`just test`、`just build`、`just setup`
- 完整清单可执行 `just --list --group <setup|maintain|format|check|test|dev>` 或 `just --list` 查看

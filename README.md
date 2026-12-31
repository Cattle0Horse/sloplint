# sloplint

面向多仓库复用的轻量 Rust 静态检查工具，用于检查中英文文档与多语言源码注释中的模型表达癖好、复制残留与注释质量，提供统一声明式规则、旧账基线（`baseline`）、文件级本地缓存、命中聚类、交互式分诊以及 Antigravity `Stop` 生命周期 Hook 支持

## 命令概览

```text
sloplint check [OPTIONS] [PATHS...]     检查全仓、指定路径或 Git 变更（支持 --changed / --staged / --base / --stdin / --format / --fail-on / --stats / --respect-gitignore / --no-exclude / --no-ignore / --no-baseline / --no-cache）
sloplint baseline [--prune]             生成或刷新 .sloplint-baseline.json（--prune 仅清理已修复旧账，绝不吞入新问题）
sloplint tune [--rule ID]               在交互终端按规则聚类分诊误报，实时预览影响后安全写回本仓配置或基线
sloplint hook antigravity [--dry-run]   处理 Antigravity Stop 事件（--dry-run 直接试跑当前目录，不等待 stdin；自定义事件 JSON 可加 --stdin）
sloplint init [--force] [--hook HOST]   生成初始 .sloplint.toml，可选合并 .agents/hooks.json
sloplint rules [RULE_ID]                列出内置与已配置自定义规则，或查看单条规则详情
sloplint config <check|show> [PATH]     校验 .sloplint.toml、外部规则包与所有规则内嵌 bad/ok 样例，或打印生效配置
```

其中 `--staged` 直接读取 Git 暂存区索引对象而非工作区文件；在仓库任意子目录运行 `--changed`、`--staged`、`--base` 或 Hook 时均自动定位仓库根目录

## 内置规则

二进制本体只内置 5 条近乎零误报的通用结构规则，不写死任何主观词表：

| 规则 ID | 默认级别 | 说明 |
| --- | --- | --- |
| `zh-slash` | `error` | 拦截中文行文与中文注释中用 `/` 替代顿号、「与」或「或」（跳过代码块、行内代码、URL 与纯 ASCII 组合） |
| `list-semicolons` | `error` | 拦截单条 Markdown 列表项（含缩进续行）超过 `max`（默认 `2`）个中文分号 `；` |
| `forbid-cjk-comments` | `off` | 按 `paths` 约束指定目录源码注释禁止包含中文 |
| `chat-artifacts` | `error` | 拦截粘贴残留（`utm_source=chatgpt.com`、零宽与窄不换行空格、聊天引用标记、未删干净的中英文助手开场白） |
| `elision-comments` | `error` | 拦截源码注释中的省略代码占位符（如 `// ... rest of the code`、`// 其余代码省略`） |

此外，行内忽略指令由 `[suppressions]` 统一审计：缺原因报 `suppression-reason`、过期未生效报 `unused-suppression`，高频忽略会触发忽略热点汇总

## 统一声明式规则包

中英文词表与句式规则均放在外部 TOML 规则包（Schema 见 [schema/rules.schema.json](schema/rules.schema.json)）或 `.sloplint.toml` 内联 `[[rule]]` 中，增删规则无需重新编译：

```toml
#:schema https://raw.githubusercontent.com/Cattle0Horse/sloplint/main/schema/rules.schema.json

[[rule]]
id = "zh-jargon"
severity = "error"
scope = ["prose", "comment"]
words = ["落点", "收口", "浮卡"]
allow-phrases = ["悬浮卡片", "验收口径"]
message = "避免使用黑话或生译词「{match}」"
bad = ["把这块逻辑收口一下", "点击浮卡查看"]
ok = ["打开悬浮卡片查看"]

[rule.notes]
"浮卡" = "过度压缩简称，可改为「悬浮卡片」"

[[rule]]
id = "en-ai-vocab"
severity = "warn"
scope = ["prose", "comment"]
case-sensitive = false
words = ["delve", "tapestry"]
message = "Avoid overused LLM word `{match}`"
bad = ["Delve into the internals."]
ok = ["Inspect the internals."]

[[rule]]
id = "zh-antithesis"
severity = "warn"
scope = ["prose"]
sequence = ["不是", "而是"]
max-gap = 25
stop-at = "sentence"
message = "谨慎使用「不是……而是……」对立句式：{match}"
bad = ["这不是工具的问题，而是习惯的问题。"]
ok = ["这不是默认行为。另一处而是旧实现。"]
```

每条 `[[rule]]` 支持的作用域（`scope`）包括 `prose`（正文，默认跳过 Markdown `>` 引用块、行内代码、代码块与 URL）、`inline-code`、`heading`、`comment`（中英文源码注释均扫描）与 `raw`；支持位置限定 `at`（`any`、`line-start`、`sentence-start`、`paragraph-start`、`paragraph-end`）以及同行排除 `unless`

## 项目配置（`.sloplint.toml`）

完整 Schema 见 [schema/sloplint.schema.json](schema/sloplint.schema.json)：

```toml
#:schema https://raw.githubusercontent.com/Cattle0Horse/sloplint/main/schema/sloplint.schema.json

include = []
exclude = ["docs/vendor/**"]
respect-gitignore = true
baseline = ".sloplint-baseline.json"
cache = true
fail-on = "error"
rule-files = ["./rules/writing.toml"]

[suppressions]
require-reason = true
unused = "warn"
hotspot-threshold = 5

[rules]
zh-slash = "error"
forbid-cjk-comments = "error"
en-ai-vocab = "warn"

[override.forbid-cjk-comments]
paths = ["src/**", "tests/**"]

[override.zh-jargon]
allow-words = ["护栏"]
allow-phrases = ["道路护栏"]
unless = ["道路工程"]

[per-file-ignores]
"docs/legacy/**" = ["zh-slash"]
"tests/fixtures/**" = ["*"]
```

### 配置加载优先级

1. `--no-config`（或 `--isolated`）：忽略全部配置文件，仅用内置默认规则（零主观词表）
2. `--config <PATH>`：仅加载指定配置文件
3. 向上查找项目 `.sloplint.toml`（遇 `.git` 目录后停止，且不跨入 `$HOME`）：**一旦存在即完全屏蔽用户级配置，不与本机配置合并**，保证本机与 CI 一致
4. 用户级兜底配置（仅当项目无 `.sloplint.toml` 时生效）：依次查找 `$SLOPLINT_USER_CONFIG`、`$XDG_CONFIG_HOME/sloplint/sloplint.toml`、`~/.config/sloplint/sloplint.toml`、`%APPDATA%/sloplint/sloplint.toml` 与 `~/.sloplint.toml`

## 豁免指令与审计

行内忽略默认要求在冒号后写明理由（可通过 `[suppressions] require-reason = false` 关闭）：

- Markdown：`<!-- sloplint-disable-file zh-slash: 理由 -->`、`<!-- sloplint-disable-line zh-slash: 理由 -->`、`<!-- sloplint-disable-next-line en-ai-vocab: 理由 -->` 或 `<!-- sloplint-disable zh-slash: 理由 -->` 与 `<!-- sloplint-enable -->`
- 代码注释：`sloplint-ignore-file[zh-slash]: reason`、`sloplint-ignore[zh-slash]: reason` 或 `sloplint-ignore-next-line[zh-slash]: reason`

## 旧账基线与本地缓存

- **旧账基线**：运行 `sloplint baseline` 生成 `.sloplint-baseline.json`，不记录易抖动的行号，仅记录 `(path, rule, sha256(规范化整行 + snippet), count, preview)`。修改别的行导致行号移动不会破坏基线，修改旧账所在行或新增相同违规行则会立刻拦截；运行 `sloplint baseline --prune` 可安全清理已修复旧账
- **文件级增量缓存**：默认开启（`cache = true`），缓存在项目外的用户缓存目录（`$SLOPLINT_CACHE_DIR`、`$XDG_CACHE_HOME/sloplint`、`%LOCALAPPDATA%/sloplint` 或 `~/.cache/sloplint`），键绑定程序版本、生效配置与全部规则文件内容哈希

## Antigravity 工作区 Hook

执行 `sloplint init --hook antigravity`，或在 `.agents/hooks.json` 中配置：

```json
{
  "sloplint": {
    "Stop": [
      {
        "type": "command",
        "command": "sloplint hook antigravity",
        "timeout": 10
      }
    ]
  }
}
```

Hook 仅扫描本次 Git 变更文件，遵守基线与 `fail-on` 门槛，内置 `continuationActive` 与 `terminationReason` 防死循环保护，且向 Agent 输出独立的非交互提示（不会引导 Agent 运行交互式 `sloplint tune` 或自行放宽 `.sloplint.toml`）

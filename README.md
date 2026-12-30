# sloplint

面向多仓库复用的轻量 Rust 静态检查工具，用于拦截文档与代码注释中的模型表达癖好、中文斜杠并列、单条列表分号堆叠、自定义淘汰词以及按目录约束的注释语言边界，并内置 Antigravity `Stop` 生命周期 Hook 支持

## 命令概览

```text
sloplint check [OPTIONS] [PATHS...]     检查全仓、指定文件或目录（支持 --changed / --staged / --base / --stdin / --format）
sloplint hook antigravity [--dry-run]   处理 Antigravity Stop 事件（--dry-run 直接试跑当前目录，不等待 stdin；自定义事件 JSON 可加 --stdin）
sloplint init [--force] [--hook HOST]   生成初始 .sloplint.toml，可选合并 .agents/hooks.json
sloplint rules [RULE_ID]                列出内置规则，或查看单条规则示例与配置键
sloplint config <check|show> [PATH]     校验 .sloplint.toml 及引用词库文件，或打印生效配置
```

其中 `--staged` 直接读取 Git 暂存区索引对象而非工作区文件；在仓库任意子目录运行 `--changed`、`--staged`、`--base` 或 Hook 时均自动定位仓库根目录

## 输出示例

默认 `text` 格式：

```text
docs/guide.md:12:8 [zh-slash] 中文行文请用顿号、「与」或「或」替代「/」：构建/浏览器
docs/guide.md:15:4 [banned-terms] 避免使用「最便宜层」：英文生译词，可改为「开销最小的层级」
docs/guide.md:18:2 [banned-terms] 避免使用「演示站」
docs/guide.md:21:14 [list-semicolons] 单条列表项包含 3 个中文分号（上限 2），建议按主题拆分为独立条目
src/app.ts:4:4 [forbid-cjk-comments] 该路径下的源码注释禁止包含中文字符

sloplint: found 5 issue(s) across 12 checked file(s)
hint: 若「zh-slash」为误报：固定写法加入 .sloplint.toml 的 zh-slash.allow，单处豁免用 <!-- sloplint-disable-line zh-slash --> 或注释 sloplint-ignore[zh-slash]
hint: 若「banned-terms」为误报：合法超串加入 .sloplint.toml 的 banned-terms.allow-phrases（或对应词库 allow-phrases），停用整词加入 allow-terms，单处豁免用 <!-- sloplint-disable-line banned-terms --> 或注释 sloplint-ignore[banned-terms]
```

`--format json`：

```json
{
  "checkedFiles": 12,
  "issueCount": 1,
  "issues": [
    {
      "path": "docs/guide.md",
      "line": 15,
      "col": 4,
      "rule": "banned-terms",
      "message": "避免使用「最便宜层」：英文生译词，可改为「开销最小的层级」",
      "snippet": "最便宜层"
    }
  ]
}
```

`--format github`（用于 GitHub Actions 行内注解）：

```text
::error file=docs/guide.md,line=12,col=8,title=sloplint(zh-slash)::中文行文请用顿号、「与」或「或」替代「/」：构建/浏览器
```

## 内置规则

| 规则 ID | 默认状态 | 说明 |
| --- | --- | --- |
| `zh-slash` | 开启 | 拦截中文行文与中文注释中用 `/` 替代顿号、「与」或「或」（跳过代码块、行内代码、URL 与纯 ASCII 组合） |
| `banned-terms` | 开启 | 拦截通过 `terms-files`、`words` 或 `[banned-terms.terms]` 配置的禁用词（二进制不内置默认词表） |
| `list-semicolons` | 开启 | 拦截单条 Markdown 列表项（含缩进续行）超过 `list-semicolons.max`（默认 `2`）个中文分号 `；` |
| `forbid-cjk-comments` | 关闭 | 按 `forbid-cjk-comments.paths` 约束指定目录源码注释禁止包含中文 |

## 词库数据文件与配置

`sloplint` 二进制与本仓库均不内置默认淘汰词表，仅提供外部词库 Schema 契约（[schema/terms.schema.json](schema/terms.schema.json)）与匹配引擎。你可以在个人 `dotfiles` 或目标仓库自行维护 TOML 词库文件，增删词库无需重新编译二进制

外部词库文件示例（支持纯数组 `words`、合法超串豁免 `allow-phrases`、附自定义说明的 `[terms]` 映射或任意组合）：

```toml
#:schema https://raw.githubusercontent.com/Cattle0Horse/sloplint/main/schema/terms.schema.json

words = ["纯禁用词一", "纯禁用词二"]
allow-phrases = ["悬浮卡片", "验收口径"]

[terms]
"浮卡" = "过度压缩简称，可改为「悬浮卡片」"
"收口" = "自造黑话，可改为「统一管理」或「归入」"
```

在 `.sloplint.toml`（完整 Schema 见 [schema/sloplint.schema.json](schema/sloplint.schema.json)）中通过相对路径或符号链接引用，也可按仓追加词条与豁免：

```toml
[banned-terms]
terms-files = ["./terms/zh-style.toml"]
words = ["本仓额外纯词"]
allow-terms = ["示例放行词"]
allow-phrases = ["道路护栏"]
hint = "若为合法词组请补入 terms/zh-style.toml 的 allow-phrases"

[banned-terms.terms]
"旧定位词" = "项目已调整定位，删去旧称谓"
"仅报错无说明词" = ""

[per-file-ignores]
"docs/legacy/**" = ["zh-slash", "list-semicolons"]
```

各规则分组（`[zh-slash]`、`[banned-terms]`、`[list-semicolons]`、`[forbid-cjk-comments]`）均支持可选 `hint` 覆盖默认误报提示；省略使用内置提示，设为空串 `""` 关闭该规则提示

### 配置加载优先级

1. `--no-config`（或 `--isolated`）：忽略全部配置文件，仅用内置默认规则开关（零淘汰词）
2. `--config <PATH>`：仅加载指定配置文件
3. 向上查找项目 `.sloplint.toml`（遇 `.git` 目录后停止，且不跨入 `$HOME`）：**一旦存在即完全屏蔽用户级配置，不与本机配置合并**，保证本机与 CI 一致
4. 用户级兜底配置（仅当项目无 `.sloplint.toml` 时生效）：依次查找 `$SLOPLINT_USER_CONFIG`、`$XDG_CONFIG_HOME/sloplint/sloplint.toml`、`~/.config/sloplint/sloplint.toml`、`%APPDATA%/sloplint/sloplint.toml` 与 `~/.sloplint.toml`（其中 `terms-files` 相对于该用户配置文件所在目录解析）

## 豁免指令

- Markdown 行内与文件级豁免：`<!-- sloplint-disable-file -->`、`<!-- sloplint-disable-line -->`、`<!-- sloplint-disable-next-line banned-terms -->` 或 `<!-- sloplint-disable -->` 与 `<!-- sloplint-enable -->`
- 代码注释豁免：文件级写 `sloplint-ignore-file`（或 `sloplint-ignore-file[zh-slash]`），同行写 `sloplint-ignore`（或 `sloplint-ignore[zh-slash]`），上一行写 `sloplint-ignore-next-line`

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

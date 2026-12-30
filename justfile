[windows]
set shell := ["powershell.exe", "-NoLogo", "-NoProfile", "-Command"]

# 列出所有可用任务
default:
    @just --list

# 初始化锁定工具链并注册本地 Git hooks
[group('setup')]
setup:
    mise install --locked
    mise exec -- prek install

# 安装本地 Git hooks
[group('setup')]
hooks-install:
    mise exec -- prek install

# 用 prek 手动运行 Git hooks
[group('setup')]
hooks-run *args:
    mise exec -- prek run {{ args }}

# 用 pinact 锁定或升级 GitHub Actions 引用为完整 Commit SHA
[group('maintain')]
pin-workflows *args:
    mise exec -- pinact run {{ args }}

# 用 gh 触发远程 Release 工作流自动计算日期 tag 并发布
[group('maintain')]
release *args:
    gh workflow run release.yml {{ args }}

# 格式化整个仓库代码、配置与文档
[group('format')]
format: format-rust format-toml format-justfile format-md

# 检查整个仓库代码、配置与文档格式
[group('format')]
format-check: format-rust-check format-toml-check format-justfile-check format-md-check

# 格式化 Rust 代码
[group('format')]
format-rust:
    cargo fmt

# 检查 Rust 代码格式
[group('format')]
format-rust-check:
    cargo fmt --check

# 用 tombi 格式化 TOML 文件
[group('format')]
format-toml *args:
    mise exec -- tombi format {{ args }}

# 用 tombi 检查 TOML 格式
[group('format')]
format-toml-check *args:
    mise exec -- tombi format --check {{ args }}

# 格式化 justfile
[group('format')]
format-justfile:
    mise exec -- just --fmt --unstable

# 检查 justfile 格式
[group('format')]
format-justfile-check:
    mise exec -- just --fmt --check --unstable

# 用 rumdl 格式化 Markdown 文件
[group('format')]
format-md *args=".":
    mise exec -- rumdl fmt --deny-config-warnings {{ args }}

# 用 rumdl 检查 Markdown 格式
[group('format')]
format-md-check *args=".":
    mise exec -- rumdl fmt --check --deny-config-warnings {{ args }}

# 运行全仓静态 Lint 与不变量检查
[group('check')]
lint: lint-rust lint-toml lint-md lint-workflows lint-slop check-invariants

# 检查 Rust 代码 Lint
[group('check')]
lint-rust:
    cargo clippy --all-targets -- -D warnings

# 用 tombi 检查 TOML 语法与 Schema
[group('check')]
lint-toml *args:
    mise exec -- tombi lint --error-on-warnings {{ args }}

# 用 rumdl 检查 Markdown 规范与相对链接
[group('check')]
lint-md *args=".":
    mise exec -- rumdl check --deny-config-warnings {{ args }}

# 用 pinact、actionlint 与 zizmor 检查 GitHub Actions 工作流
[group('check')]
lint-workflows *args:
    mise exec -- pinact run --fix=false --no-api {{ args }}
    mise exec -- actionlint {{ args }}
    mise exec -- zizmor --no-progress {{ if args == "" { ".github/workflows" } else { args } }}

# 用 sloplint 自检配置、文档与注释
[group('check')]
lint-slop *args:
    cargo run --quiet --locked -- config check --require-schema
    cargo run --quiet --locked -- check {{ args }}

# 检查模块依赖边界、Schema 同步与文档一致性
[group('check')]
check-invariants:
    cargo test --locked --test repo_invariants

# 运行全套静态检查
[group('check')]
check: format-check lint

# 用 cargo test 运行单元测试与集成测试
[group('test')]
test *args:
    cargo test --locked {{ args }}

# 构建 Release 二进制
[group('dev')]
build:
    cargo build --release --locked

# 仓库命令入口：顶层聚合动词覆盖全仓，细分任务按动作前缀命名并收敛参数暴露面；
# 增删任务后须保持与 AGENTS.md、prek.toml 及 tests/repo_invariants.rs 一致。

[windows]
set shell := ["powershell.exe", "-NoLogo", "-NoProfile", "-Command"]

# 列出所有可用任务
default:
    @just --list

# 初始化锁定工具链并安装本地 Git hooks
[group('setup')]
setup:
    mise install --locked
    mise exec -- prek install

# 安装本地 Git hooks
[group('setup')]
hooks-install:
    mise exec -- prek install

# 对暂存区手动运行 Git hooks
[group('setup')]
hooks-run:
    mise exec -- prek run

# 对全仓文件手动运行 Git hooks
[group('setup')]
hooks-run-all:
    mise exec -- prek run --all-files

# 锁定或升级 GitHub Actions 引用为完整 Commit SHA
[group('maintain')]
pin-workflows:
    mise exec -- pinact run

# 触发远程 Release 工作流自动计算日期 tag 并发布
[group('maintain')]
release:
    gh workflow run release.yml

# 触发远程 Release 工作流试跑构建（不建 tag 与 Release）
[group('maintain')]
release-dry-run:
    gh workflow run release.yml -f dry_run=true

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

# 格式化 TOML 文件
[group('format')]
format-toml *paths:
    mise exec -- tombi format {{ paths }}

# 检查 TOML 格式
[group('format')]
format-toml-check *paths:
    mise exec -- tombi format --check {{ paths }}

# 格式化 justfile
[group('format')]
format-justfile:
    mise exec -- just --fmt --unstable

# 检查 justfile 格式
[group('format')]
format-justfile-check:
    mise exec -- just --fmt --check --unstable

# 格式化 Markdown 文件
[group('format')]
format-md *paths=".":
    mise exec -- rumdl fmt --deny-config-warnings {{ paths }}

# 检查 Markdown 格式
[group('format')]
format-md-check *paths=".":
    mise exec -- rumdl fmt --check --deny-config-warnings {{ paths }}

# 运行全仓静态检查与仓库不变量校验
[group('check')]
lint: lint-rust lint-toml lint-md lint-workflows lint-slop check-invariants

# 检查 Rust 代码静态 Lint
[group('check')]
lint-rust:
    cargo clippy --all-targets -- -D warnings

# 检查 TOML 语法与 Schema
[group('check')]
lint-toml *paths:
    mise exec -- tombi lint --error-on-warnings {{ paths }}

# 检查 Markdown 规范与相对链接
[group('check')]
lint-md *paths=".":
    mise exec -- rumdl check --deny-config-warnings {{ paths }}

# 检查 GitHub Actions 版本锁定、语法与安全性
[group('check')]
lint-workflows *paths:
    mise exec -- pinact run --fix=false --no-api {{ paths }}
    mise exec -- actionlint {{ paths }}
    mise exec -- zizmor --no-progress {{ if paths == "" { ".github/workflows" } else { paths } }}

# 自检配置、文档与源码注释
[group('check')]
lint-slop *paths:
    cargo run --quiet --locked -- config check --require-schema
    cargo run --quiet --locked -- check {{ paths }}

# 检查模块依赖边界、Schema 同步与文档一致性
[group('check')]
check-invariants:
    cargo test --locked --test repo_invariants

# 运行全套静态检查
[group('check')]
check: format-check lint

# 运行单元测试与集成测试
[group('test')]
test *args:
    cargo test --locked {{ args }}

# 构建 Release 二进制
[group('dev')]
build:
    cargo build --release --locked

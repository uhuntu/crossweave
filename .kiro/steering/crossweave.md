# crossweave 项目说明

## 项目概况
- Rust 实现（当前版本 0.6.4），一个原生 `cw` 可执行文件。Cargo 工作区在 `rust/`：`rust/crates/cw-core`（库，按工具分的会话读取器在 `src/stores/`）和 `rust/crates/cw-cli`（`cw` 二进制，`src/main.rs` 分发子命令）。
- 统一封装多个 AI 编程 CLI（Claude Code、Codex、Kimi、step、pi、opencode、ZCode、Antigravity `agy`、Kiro、MiniMax Code `mcode`），并跨工具发现、恢复、交接会话。
- 直接读取各工具的本地会话存储，没有守护进程，运行时不依赖 Python。
- 0.5.0 起删除了 Python 实现（原 `src/crossweave/`）和 pip 渠道；PyPI 上的 crossweave 0.3.0 不再更新。
- 命令名：`cw`、`cx`、`crossweave`，以及旧名称 `clisweave`、`aim`、`aimux`、`ai`、`ai-sessions`，都由 `install.sh` / `install.ps1` 链接（或在 Windows 上写 `.cmd` 启动器）到同一个二进制。

## 常用命令
- 构建：`cargo build --manifest-path rust/Cargo.toml --locked`
- 运行测试：`cargo test --manifest-path rust/Cargo.toml --locked`
- 代码检查：`cargo clippy --manifest-path rust/Cargo.toml --all-targets --locked -- -D warnings`（CI 的 rust-lint 任务）
- 不要对整个工作区运行 `cargo fmt`：现有代码有大量未格式化的差异，CI 不检查格式。只保持新代码整洁。
- 发布、安装冒烟测试见 `.github/workflows/release.yml`、`test.yml` 和 `ci/`。

## 代码约定
- 行宽上限 100。
- 部分读取器（如 JSONL 读取、会话目录扫描）有意吞掉解析错误，以容忍脏数据。修改它们时保留这一行为。
- 旧名称（`clisweave`、`aimux`、`ai`、`aim`、`ai-sessions`）为兼容保留，由安装脚本创建，不要删除。`ai-sessions` 通过 argv[0]（或启动器设置的 `CW_PROG`）识别，行为等同 `cw sessions`（`cli::invoked_name`、`cli::ai_sessions_args`）。
- `CodeBuddy` 和 `WorkBuddy` 支持目前已禁用。
- `cw` 会把未识别的参数原样传给底层工具（透传）。`cw claude --mcp-config <文件>` 可以直接用。
- `cw` 把 `-c` 当作 `--continue`，但 codex 下 `-c <dotted.key>=<value>` 会原样交给 codex（见 `rust/crates/cw-core/src/cli.rs` 的 `is_codex_override`）。例如 `cw codex -c mcp_servers.x.command="npx"`。其他形式的 `-c` 仍然是 `--continue`。
- 发布产物名是 `release.yml`、`install.sh`、`install.ps1` 和 `update.rs` 的 `release_asset_name()` 之间的约定；`update.rs` 的单元测试会检查它们一致。
- 集成测试的期望输出大多是从旧 Python 实现录下的黄金文件（`rust/crates/cw-cli/tests/fixtures/README.md`、`rust/crates/cw-core/tests/fixtures/readers.json`）。有意改变输出时用 `CW_BLESS=1` 重新录制并检查 diff，不要盲目重录。
- 邮件：源 MBOX 文件只读；邮件 MCP 工具默认关闭且只读（见 `MAIL_HANDOFF.md`）。

## 工作区注意事项
- `.venv` 和 `.venv-1` 是旧的本地虚拟环境，不要提交或修改。
- 修改安装脚本（`install.sh`、`install.ps1`）时，注意 Windows 上的 CI 冒烟测试（`ci/windows-installer-smoke.ps1`）。Windows 行为只能在 CI 上验证。
## Kiro 集成
- 代码：`rust/crates/cw-core/src/stores/kiro.rs`（读取）；接入点在 `cli.rs`（启动参数、`--ide`）、`stores/registry.rs`（`ToolStore` 实现）与 `stores/mod.rs`（列表、查看）、`resume.rs`（恢复、交接）、`scan.rs` 与 `search.rs`（搜索）、`rename.rs`、`delete.rs`。
- 会话存储：`~/.kiro/sessions/<工作区哈希>/sess_<id>/`，含 `session.json` 和 `messages.jsonl`。Kiro CLI 与 VS Code 的 Kiro 扩展共用此存储，所以两者的会话都出现在 `cw sessions --tool kiro`。
- `cw kiro -p` 的工具调用需要 `-y`，否则被拒绝，但回答仍会输出。
- 交接到 Kiro 用 `kiro-cli chat --trust-tools=fs_read "<提示>"`，一步进入交互会话，提示里指向导出文件。
- 设计与任务见 `.kiro/specs/kiro-integration/`（最初为 Python 实现编写）。

# Crossweave 项目整体评价

## 0.7.4 现状复评（2027-01-01）

> 以 `v0.7.4` 为准，Crossweave 是纯 Rust 单二进制项目：`rust/crates` 下共 81 个 `.rs` 文件，约 61,100 行（约 52,200 行源码 + 约 8,900 行集成与黄金样本测试），覆盖 10 个 AI 编程工具（`claude`、`codex`、`kimi`、`step`、`pi`、`opencode`、`zcode`、`agy`、`kiro`、`mcode`）。`README.md` 为 194 行，专题文档拆至 `docs/`。仓库另含可选的 VS Code 侧栏扩展与 Omarchy 栏插件，均不进入 `cw` 主二进制。

### 已解决的历史问题

1. **双实现负担已归零（0.5.0）**：Python 实现和 pip 渠道已完全移除，核心只剩 `rust/` 下的 `cw-core` + `cw-cli`，无双份同步与维护成本。
2. **多工具分发的漏项风险已收口（0.6.4–0.7.1）**：store 发现、解析、cwd、标题、轮次与交接来源统一收口到 `stores/registry.rs` 的 `ToolStore` trait，单元测试将 `ALL_STORES`、`CHECKS` 与 `TOOLS` 对照，编译期与测试期共同防漏。
3. **核心与扩展已按 Cargo feature 分层（0.6.5）**：明确五项核心能力（`wrapper`、`sessions`、`search`、`resume`、`handoff`）；`mail`、`vault`、`web`、`machines` 改为可选 feature（默认全开），`--no-default-features` 可构建仅核心的精简版，CI 通过 `ci/core-smoke.sh` 持续验证。
4. **文档与命令入口已收敛（0.7.0）**：`README.md` 从 964 行精简至 194 行，长文档拆至 `docs/`；命令别名收敛为 `cw`、`cx`、`crossweave`，移除历史旧别名。
5. **发布流水线与边缘稳定性持续加固（0.7.1–0.7.4）**：
   - `release.yml` 合并双 macOS 目标，6 目标共 12 个发布文件已验证通过；
   - 修复 `mcode` 压缩后的交接归组、轮次统计与历史恢复、VS Code 原目录缺失时的恢复及 CLI 计数单复数一致；
   - 隔离 `step` / `pi` 内部 judge 调用的会话目录与 `PWD`，并默认隐藏所有内部 judge prompt 与 `cw-judge-*` 会话，避免内部调用污染 `cw ui` / `cw sessions`。

### 当前值得关注的改进点（v0.7.4 独立复核）

1. **大文件热点已全面拆解**：已将 `common.rs`（→ `paths`/`time`/`titles`）、`note.rs`（→ `index`/`sort`/`mirror`）、`wiki.rs`（→ 新增 `links`/`project`）、`web.rs`（→ `desktop`/`server`/`wiki_api`）、`exporter.rs`（→ `client`/`cli`）、`mail_mime.rs`（→ `date`/`headers`）、`rename.rs`（→ `stores`）、`update.rs`（→ `self_update`/`tools`）与 `machines.rs`（→ `ssh`）全部按职责拆分为子模块；`cw-core/src` 中已无超过 1,500 行的单文件。
2. **工作区子 crate 与扩展 feature 已全面解耦**：已将 `cw-mail`（零 `cw-core` 依赖，承载 `encoding_rs`、`htmlize`、`roxmltree`、`zip` 等邮件依赖）、`cw-vault`（承载 `note`、`wiki`、`ask`、`lint`、`exporter`、`llmwiki`、`autoexport` 及 `sha2`，通过 `vault_hooks` 回调与 `cw-core` 解耦）与 `cw-web`（承载 Web/托盘/MCP/Chat 及 `tiny_http`、`ksni` 依赖）全部拆出为独立工作区子 crate；`cw-core` 彻底瘦身为纯核心层，`cw-cli` 通过 Cargo 弱特征转发正交组合 4 个扩展，`lint.yml` 也已守卫 `--no-default-features` 与 `--features web` 组合。
3. **功能广度仍需克制**：`docs/vault-and-memory.md` 单独已达 44 KB，知识库、版本化记忆、图谱、Web/托盘、MCP 与邮件索引共同构成相当庞大的能力面。建议继续坚持「零配置按需启用、默认关闭、不拖慢 `cw` / `cw ui` 主路径、外部扩展（如 VS Code 插件）保持薄客户端」的原则。
4. **上游存储格式与 CLI 行为漂移是长期风险**：10 个工具目前均有读取器样本（见 [fixtures/README.md](rust/crates/cw-core/tests/fixtures/README.md)）与 `cw doctor` 检查，但近期 `mcode` 压缩重写 transcript 与 `step` 内部 judge 落盘问题都说明上游行为会持续演化。继续保持「保留旧样本 + 新增脱敏回归用例 + 外部 CLI 调用做好环境隔离 + `cw doctor` 明确报错」的防线。

---

<details>
<summary>历史存档：早期评价（0.5.0 之前，Python + Rust 双实现时期）</summary>

> **0.5.0 说明**：以下评价针对 0.5.0 之前仍保留 Python 实现的版本，正文保留原样供对照。当时列出的 5 个主要担忧中，双实现负担、README 过长、命令别名过多、元数据不一致均已在 0.5.0–0.7.0 彻底解决。

Claude 会话 `f578c09d-3022-4802-820c-b1ba8559574e` · 第二轮对话中文译文

> **存档说明**：以下保留 Claude 当时的初步判断。后续对比中，Claude 认为自己高估了两个版本的差异。经核实，仓库已有跨语言一致性测试，CI 会通过 `cargo test` 运行这些测试。另外，正文中的 Rust 代码量偏低：实际约 72,000 行（其中约 6,200 行是测试），Python 与 Rust 合计约 96,000 行。`xweave` 是一个单独的 pip 转发包，不是 crossweave 安装的命令。

**你：** 你觉得怎么样？

**Claude：**

这个想法很好。通过一个统一的接口管理多个 AI 编程代理工具，并且无论会话最初由哪个工具创建，都能重新找到它。

直接读取各个工具的会话文件，无需守护进程，也无需配置文件，这是一个正确的选择。

**我最担心的是，这个项目已经远远超出了最初的范围。**

### 做得好的地方

1. **它解决了一个真实存在的问题**：同时使用多个 AI 代理工具时，“之前那段对话到底在哪里？”几乎没有其他工具能跨工具解决。
2. **测试做得非常扎实**：约 24,000 行 Python 代码配约 22,000 行测试，CI 覆盖测试、代码规范与发布。
3. **开发者非常用心**：邮件数据源只读且默认关闭；发布二进制带 SHA-256 校验；Linux 采用 musl 静态构建；注释既说明做了什么也说明为什么。

### 当时担心的问题

1. **所有东西都写了两遍**：同时维护约 24,000 行 Python 与约 48,000 行 Rust，两套功能同步成本高且易漂移，建议二选一并做好一致性测试。
2. **不再是“小型封装工具”**：包含邮件索引、LLM Wiki、笔记、Web UI、系统托盘、MCP Server，README 长达 813 行，难解释也难维护。
3. **依赖其他工具的内部文件格式**：建议按版本建立固定样本测试（Fixture Tests），并通过 `cw doctor` 给出明确警告。
4. **名称太多**：同时存在 `cw`、`cx`、`crossweave`、`xweave`、`clisweave`、`ai`、`aim`、`aimux`，建议逐步淘汰旧别名。
5. **小的不一致**：`pyproject.toml` 与 `README.md` 的支持工具列表存在出入。

### 当时的建议

定义精简核心（Wrapper / Sessions / Search / Resume / Handoff），将 Mail / Wiki / Notes 作为可选扩展，并先解决 Python 与 Rust 的架构二选一问题。

</details>

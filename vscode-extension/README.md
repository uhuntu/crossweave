# Crossweave Sessions — VS Code 扩展

在 VS Code 活动栏侧边栏浏览本机 crossweave（`cw`）会话，并在终端恢复。

## 功能

- 侧边栏列出所有工具（claude / codex / kimi / step / pi / opencode / zcode / agy / kiro / mcode）的会话
- 会话按时间倒序显示标题、工具、相对时间、所在目录
- 单击会话在原目录执行 `cw resume <tool> <id>`；原目录未知或不可用时，须选择有效目录或取消，不会自动切换工作区。选择其他目录将使用 `--cwd`，可能新建会话并带入原会话上下文。
- 行内按钮重命名会话（`cw rename <tool> <id> <title>`，留空则让 judge 生成建议）
- 行内按钮查看会话原文（`cw show <tool> <id>`，以 Markdown 打开）
- 工具栏：刷新、关键字过滤、工具筛选、仅当前目录
- 右键菜单：恢复会话、重命名会话、查看会话内容、复制恢复命令

## 运行前要求

- 本机已安装 `cw`，且支持 `cw sessions --json`（当前仓库构建的版本已支持）
- 如 `cw` 不在 PATH，请在 VS Code 设置中配置 `crossweave.cwPath`

## 本地调试（F5）

1. 用 VS Code 打开本目录 `vscode-extension/`，或直接打开 crossweave 仓库根目录
2. 按 F5，选择 “Run Crossweave Extension”
3. 扩展开发宿主窗口打开后，点击左侧活动栏的 Crossweave 图标

不需要安装 npm 依赖或编译步骤，`extension.js` 是纯 CommonJS 源码。

## 测试

```bash
# 使用系统 Node 或 VS Code 自带 Node
node --test test/extension.test.js
```

## 设置

- `crossweave.cwPath`：cw 可执行文件路径或命令名，默认 `cw`
- `crossweave.includeAll`：列会话时附加 `--all`，默认 `false`

## 打包 VSIX（可选）

```bash
npx @vscode/vsce package
```

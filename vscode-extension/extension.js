'use strict';

const vscode = require('vscode');
const { execFile } = require('child_process');
const fs = require('fs');
const path = require('path');

const VIEW_ID = 'crossweave.sessions';
const SHOW_SCHEME = 'crossweave-session';
const TOOLS = [
  'claude', 'codex', 'kimi', 'step', 'pi',
  'opencode', 'zcode', 'agy', 'kiro', 'mcode',
];

function config() {
  return vscode.workspace.getConfiguration('crossweave');
}

function workspaceFolderPath() {
  const folders = vscode.workspace.workspaceFolders;
  if (!folders || folders.length === 0) return undefined;
  const fsPath = folders[0].uri && folders[0].uri.fsPath;
  return existingDir(fsPath) ? fsPath : undefined;
}

function existingDir(p) {
  if (!p || p === '?') return false;
  try {
    return fs.statSync(p).isDirectory();
  } catch (_) {
    return false;
  }
}

function runCw(args, options) {
  const cwPath = config().get('cwPath', 'cw') || 'cw';
  const opts = options || {};
  return new Promise((resolve, reject) => {
    execFile(
      cwPath,
      args,
      {
        cwd: opts.cwd,
        timeout: 120000,
        maxBuffer: 64 * 1024 * 1024,
        encoding: 'utf8',
        windowsHide: true,
      },
      (err, stdout, stderr) => {
        if (err) {
          if (err.code === 'ENOENT') {
            reject(new Error(
              `找不到 cw 命令（${cwPath}）。请确认已安装 crossweave，或设置 crossweave.cwPath。`
            ));
            return;
          }
          const detail = (stderr || '').trim();
          reject(new Error(detail || err.message));
          return;
        }
        resolve(stdout);
      }
    );
  });
}

function normalizeSession(raw) {
  if (!raw || typeof raw !== 'object') return null;
  if (typeof raw.tool !== 'string' || typeof raw.id !== 'string') return null;
  if (!raw.tool || !raw.id) return null;
  return {
    ...raw,
    tool: raw.tool,
    id: raw.id,
    title: typeof raw.title === 'string' && raw.title.trim() ? raw.title : '(no title)',
    cwd: typeof raw.cwd === 'string' && raw.cwd.trim() ? raw.cwd : '?',
    when: typeof raw.when === 'string' && raw.when.trim() ? raw.when : '?',
    topic_members: Array.isArray(raw.topic_members) ? raw.topic_members : undefined,
  };
}

async function loadSessions(options) {
  const args = ['sessions', '--json', '--limit', 'all'];
  if (options.tool) args.push('--tool', options.tool);
  if (options.here) args.push('--cwd');
  if (config().get('includeAll', false)) args.push('--all');
  const stdout = await runCw(args, { cwd: workspaceFolderPath() });
  let data;
  try {
    data = JSON.parse(stdout);
  } catch (err) {
    throw new Error(`cw 返回了无法解析的 JSON: ${err.message}`);
  }
  if (!Array.isArray(data)) throw new Error('cw 返回的会话列表不是数组');
  return data.map(normalizeSession).filter(Boolean);
}

function baseName(p) {
  const cleaned = String(p || '').replace(/[\\/]+$/, '');
  if (!cleaned) return '';
  const parts = cleaned.split(/[\\/]/);
  return parts[parts.length - 1] || '';
}

function escapeMarkdown(text) {
  return String(text).replace(/[\\`*_{}\[\]()#+\-.!|>]/g, '\\$&');
}

function sessionDescription(session) {
  const parts = [session.tool, session.when || '?'];
  if (session.machine) parts.push(`@${session.machine}`);
  if (session.cwd && session.cwd !== '?') {
    const folder = baseName(session.cwd);
    if (folder) parts.push(folder);
  }
  return parts.join(' · ');
}

function sessionTooltip(session) {
  const md = new vscode.MarkdownString();
  md.appendMarkdown(`**${escapeMarkdown(session.title || '(no title)')}**\n\n`);
  md.appendMarkdown(`- 工具: \`${session.tool}\`\n`);
  md.appendMarkdown(`- 时间: ${escapeMarkdown(session.when || '?')}\n`);
  md.appendMarkdown(`- 目录: \`${escapeMarkdown(session.cwd || '?')}\`\n`);
  md.appendMarkdown(`- ID: \`${escapeMarkdown(session.id)}\`\n`);
  if (session.extra_home) {
    md.appendMarkdown(`- 外部目录: \`${escapeMarkdown(session.extra_home)}\`\n`);
  }
  if (session.machine) {
    md.appendMarkdown(`- 机器: \`${escapeMarkdown(session.machine)}\`\n`);
  }
  if (session.topic_members && session.topic_members.length > 1) {
    md.appendMarkdown(`- 同一主题: ${session.topic_members.length} 个会话\n`);
  }
  md.appendMarkdown('\n单击在终端恢复，使用右侧按钮重命名或查看内容。');
  return md;
}

function matchesFilter(session, query) {
  const words = String(query || '').toLowerCase().split(/\s+/).filter(Boolean);
  if (words.length === 0) return true;
  const members = (session.topic_members || [])
    .map((m) => `${m.tool || ''} ${m.id || ''}`)
    .join(' ');
  const haystack = [
    session.title,
    session.cwd,
    session.tool,
    session.id,
    session.extra_home,
    session.machine,
    members,
  ].filter(Boolean).join(' ').toLowerCase();
  return words.every((word) => haystack.includes(word));
}

function quoteArg(value, platform) {
  const s = String(value);
  const plat = platform || process.platform;
  if (plat === 'win32') {
    if (!/[\s"]/.test(s)) return s;
    return '"' + s.replace(/"/g, '\\"') + '"';
  }
  if (/^[A-Za-z0-9_./:@%+=,-]+$/.test(s)) return s;
  return "'" + s.replace(/'/g, "'\\''") + "'";
}

function resumeCommand(cwPath, session, platform, forcedCwd) {
  const plat = platform || process.platform;
  const args = [
    quoteArg(cwPath || 'cw', plat),
    'resume',
    quoteArg(session.tool, plat),
    quoteArg(session.id, plat),
  ];
  if (forcedCwd) {
    // Windows terminals may use PowerShell or cmd.exe. Quote even when there
    // are no spaces (e.g. a directory containing '&').
    args.push('--cwd', plat === 'win32' ? '"' + forcedCwd + '"' : quoteArg(forcedCwd, plat));
  }
  return args.join(' ');
}

function truncate(text, max) {
  const s = String(text || '');
  return s.length > max ? s.slice(0, max - 1) + '…' : s;
}

function runInTerminal(terminal, command) {
  const execute = (shellIntegration) => {
    try {
      shellIntegration.executeCommand(command);
    } catch (_) {
      terminal.sendText(command, true);
    }
  };
  if (typeof vscode.window.onDidChangeTerminalShellIntegration !== 'function') {
    terminal.sendText(command, true);
    return;
  }
  if (terminal.shellIntegration) {
    execute(terminal.shellIntegration);
    return;
  }
  let settled = false;
  let timer;
  const disposable = vscode.window.onDidChangeTerminalShellIntegration((event) => {
    if (settled || event.terminal !== terminal) return;
    settled = true;
    clearTimeout(timer);
    disposable.dispose();
    execute(event.shellIntegration);
  });
  timer = setTimeout(() => {
    if (settled) return;
    settled = true;
    disposable.dispose();
    if (terminal.shellIntegration) {
      execute(terminal.shellIntegration);
    } else {
      terminal.sendText(command, true);
    }
  }, 1500);
}

class SessionProvider {
  constructor() {
    this.emitter = new vscode.EventEmitter();
    this.onDidChangeTreeData = this.emitter.event;
    this.sessions = [];
    this.loading = false;
    this.error = null;
    this.filter = '';
    this.tool = null;
    this.here = false;
    this.requestId = 0;
    this.view = null;
  }

  attachView(view) {
    this.view = view;
    this.updateViewDescription();
  }

  fire() {
    this.updateViewDescription();
    this.emitter.fire(undefined);
  }

  visibleSessions() {
    return this.sessions.filter((s) => matchesFilter(s, this.filter));
  }

  updateViewDescription() {
    if (!this.view) return;
    const parts = [];
    if (this.tool) parts.push(`工具: ${this.tool}`);
    if (this.here) parts.push('当前目录');
    if (this.filter) parts.push(`过滤: ${truncate(this.filter, 24)}`);
    parts.push(`${this.visibleSessions().length}/${this.sessions.length}`);
    this.view.description = parts.join(' · ');
  }

  async refresh() {
    const requestId = ++this.requestId;
    this.loading = true;
    this.error = null;
    this.fire();
    try {
      const sessions = await loadSessions({ tool: this.tool, here: this.here });
      if (requestId !== this.requestId) return;
      this.sessions = sessions;
    } catch (err) {
      if (requestId !== this.requestId) return;
      this.sessions = [];
      this.error = err;
    } finally {
      if (requestId === this.requestId) {
        this.loading = false;
        this.fire();
      }
    }
  }

  messageItem(label, icon, command) {
    return { kind: 'message', label, icon, command };
  }

  getTreeItem(element) {
    if (element && element.kind === 'message') {
      const item = new vscode.TreeItem(element.label);
      item.iconPath = new vscode.ThemeIcon(element.icon || 'info');
      if (element.command) {
        item.command = { command: element.command, title: '刷新会话' };
        item.tooltip = '单击重试';
      }
      return item;
    }
    const session = element;
    const item = new vscode.TreeItem(session.title || '(no title)', vscode.TreeItemCollapsibleState.None);
    item.description = sessionDescription(session);
    item.tooltip = sessionTooltip(session);
    item.iconPath = new vscode.ThemeIcon('comment-discussion');
    item.contextValue = 'crossweaveSession';
    item.command = {
      command: 'crossweave.resumeSession',
      title: '恢复会话',
      arguments: [session],
    };
    return item;
  }

  getChildren(element) {
    if (element) return [];
    if (this.error) {
      return [this.messageItem(`加载失败: ${truncate(this.error.message, 80)}`, 'error', 'crossweave.refresh')];
    }
    if (this.loading && this.sessions.length === 0) {
      return [this.messageItem('正在加载会话…', 'sync~spin')];
    }
    const visible = this.visibleSessions();
    if (visible.length === 0) {
      const label = this.sessions.length === 0 ? '没有找到会话' : '没有匹配的会话';
      return [this.messageItem(label, 'info')];
    }
    return visible;
  }
}

function activate(context) {
  const provider = new SessionProvider();
  const treeView = vscode.window.createTreeView(VIEW_ID, {
    treeDataProvider: provider,
    showCollapseAll: false,
  });
  provider.attachView(treeView);
  context.subscriptions.push(treeView);

  const showContents = new Map();
  context.subscriptions.push(
    vscode.workspace.registerTextDocumentContentProvider(SHOW_SCHEME, {
      provideTextDocumentContent(uri) {
        return showContents.get(uri.toString()) || '';
      },
    })
  );

  async function pickSession(placeholder) {
    const sessions = provider.visibleSessions();
    if (sessions.length === 0) {
      vscode.window.showInformationMessage('没有可选择的跨工具会话。');
      return undefined;
    }
    const items = sessions.map((s) => ({
      label: s.title || '(no title)',
      description: sessionDescription(s),
      detail: s.cwd || '',
      session: s,
    }));
    const picked = await vscode.window.showQuickPick(items, {
      placeHolder: placeholder || '选择会话',
      matchOnDescription: true,
      matchOnDetail: true,
    });
    return picked ? picked.session : undefined;
  }

  async function ensureSession(arg, placeholder) {
    return arg || await pickSession(placeholder);
  }

  async function refresh() {
    await provider.refresh();
  }

  async function filter() {
    const value = await vscode.window.showInputBox({
      prompt: '按标题、路径、工具或 ID 过滤会话',
      placeHolder: '输入关键字，留空清除过滤',
      value: provider.filter,
    });
    if (value === undefined) return;
    provider.filter = value.trim();
    provider.fire();
  }

  async function selectTool() {
    const items = [
      { label: '全部工具', description: '显示所有工具的会话', tool: null },
      ...TOOLS.map((tool) => ({
        label: tool,
        tool,
        description: provider.tool === tool ? '当前' : '',
      })),
    ];
    const picked = await vscode.window.showQuickPick(items, {
      placeHolder: '选择要显示的会话工具',
    });
    if (!picked) return;
    provider.tool = picked.tool;
    await provider.refresh();
  }

  async function toggleHere() {
    if (!provider.here && !workspaceFolderPath()) {
      vscode.window.showWarningMessage('请先打开一个工作区文件夹，再启用“仅当前目录”。');
      return;
    }
    provider.here = !provider.here;
    await provider.refresh();
    vscode.window.setStatusBarMessage(
      provider.here ? '仅显示当前目录的会话' : '显示所有目录的会话',
      3000
    );
  }

  async function resumeSession(arg) {
    const session = await ensureSession(arg, '选择要恢复的会话');
    if (!session) return;
    if (session.machine) {
      vscode.window.showWarningMessage('这是另一台机器上的会话，暂不支持在扩展中直接恢复。');
      return;
    }
    const cwPath = config().get('cwPath', 'cw') || 'cw';
    let cwd = session.cwd;
    let forcedCwd;
    if (typeof cwd !== 'string' || !path.isAbsolute(cwd) || !existingDir(cwd)) {
      const choose = '选择目录…';
      const action = await vscode.window.showWarningMessage(
        `会话原始目录不可用：${cwd || '?'}`,
        {
          modal: true,
          detail: '不会自动切换到当前工作区。选择其他目录将使用 --cwd，可能新建会话并带入原会话上下文，而不是原地恢复。',
        },
        choose
      );
      if (action !== choose) return;
      const selected = await vscode.window.showOpenDialog({
        canSelectFiles: false,
        canSelectFolders: true,
        canSelectMany: false,
        openLabel: '在此目录继续',
      });
      if (!selected || selected.length === 0) return;
      cwd = selected[0].fsPath;
      if (typeof cwd !== 'string' || !path.isAbsolute(cwd) || !existingDir(cwd)) {
        vscode.window.showWarningMessage('所选目录不可用，未启动会话。');
        return;
      }
      // Do not interpolate shell expansion characters in a Windows terminal.
      // Its shell can be either PowerShell or cmd.exe.
      if (process.platform === 'win32' && /[%$!`"\r\n]/.test(cwd)) {
        vscode.window.showWarningMessage('所选目录包含终端无法安全传递的字符，未启动会话。');
        return;
      }
      forcedCwd = cwd;
    }
    const command = resumeCommand(cwPath, session, process.platform, forcedCwd);
    const options = { name: `cw: ${truncate(session.title || session.id, 32)}`, cwd };
    const terminal = vscode.window.createTerminal(options);
    terminal.show(true);
    runInTerminal(terminal, command);
    vscode.window.setStatusBarMessage(`已在终端启动: ${command}`, 4000);
  }

  async function renameSession(arg) {
    const session = await ensureSession(arg, '选择要重命名的会话');
    if (!session) return;
    if (session.machine) {
      vscode.window.showWarningMessage('这是另一台机器上的会话，暂不支持在扩展中重命名。');
      return;
    }
    if (session.extra_home) {
      vscode.window.showWarningMessage('外部目录的会话为只读，暂不支持重命名。');
      return;
    }
    const current = session.title && session.title !== '(no title)' ? session.title : '';
    const value = await vscode.window.showInputBox({
      prompt: '输入新的会话标题（留空让 judge 生成建议）',
      value: current,
    });
    if (value === undefined) return;
    const title = value.trim();
    const args = ['rename', session.tool, session.id];
    if (title) args.push(title);
    const cwd = existingDir(session.cwd) ? session.cwd : workspaceFolderPath();
    let out;
    try {
      out = await runCw(args, { cwd });
    } catch (err) {
      vscode.window.showErrorMessage(`重命名失败: ${err.message}`);
      return;
    }
    await provider.refresh();
    vscode.window.setStatusBarMessage((out || '').trim() || '已重命名会话', 4000);
  }

  async function showSession(arg) {
    const session = await ensureSession(arg, '选择要查看的会话');
    if (!session) return;
    if (session.machine) {
      vscode.window.showWarningMessage('这是另一台机器上的会话，暂不支持在扩展中查看原文。');
      return;
    }
    let text;
    try {
      const cwd = existingDir(session.cwd) ? session.cwd : workspaceFolderPath();
      text = await runCw(['show', session.tool, session.id], { cwd });
    } catch (err) {
      vscode.window.showErrorMessage(`读取会话失败: ${err.message}`);
      return;
    }
    const safe = `${session.tool}-${session.id}`.replace(/[^A-Za-z0-9._-]/g, '_');
    const uri = vscode.Uri.from({
      scheme: SHOW_SCHEME,
      path: `/${safe}.md`,
      query: String(Date.now()),
    });
    showContents.set(uri.toString(), text);
    try {
      const doc = await vscode.workspace.openTextDocument(uri);
      await vscode.window.showTextDocument(doc, { preview: true });
    } catch (err) {
      vscode.window.showErrorMessage(`打开会话失败: ${err.message}`);
    }
  }

  async function copyResumeCommand(arg) {
    const session = await ensureSession(arg, '选择要复制恢复命令的会话');
    if (!session) return;
    const cwPath = config().get('cwPath', 'cw') || 'cw';
    const command = resumeCommand(cwPath, session, process.platform);
    await vscode.env.clipboard.writeText(command);
    vscode.window.setStatusBarMessage(`已复制: ${command}`, 4000);
  }

  const commands = {
    'crossweave.refresh': refresh,
    'crossweave.filter': filter,
    'crossweave.selectTool': selectTool,
    'crossweave.toggleHere': toggleHere,
    'crossweave.resumeSession': resumeSession,
    'crossweave.renameSession': renameSession,
    'crossweave.showSession': showSession,
    'crossweave.copyResumeCommand': copyResumeCommand,
  };
  for (const [id, handler] of Object.entries(commands)) {
    context.subscriptions.push(vscode.commands.registerCommand(id, handler));
  }

  context.subscriptions.push(
    vscode.workspace.onDidChangeConfiguration((event) => {
      if (event.affectsConfiguration('crossweave')) {
        provider.refresh();
      }
    })
  );

  provider.refresh();
}

function deactivate() {}

module.exports = { activate, deactivate };

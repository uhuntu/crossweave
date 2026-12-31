'use strict';

const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const Module = require('node:module');

function shellSingleQuote(s) {
  return "'" + String(s).replace(/'/g, "'\\''") + "'";
}

test('sidebar provider lists, filters, resumes and shows sessions', { skip: process.platform === 'win32' }, async () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'cw-vscode-ext-'));
  const workspace = path.join(tmp, 'work');
  fs.mkdirSync(workspace);
  const original = path.join(tmp, 'original');
  const replacement = path.join(tmp, 'other project');
  fs.mkdirSync(original);
  fs.mkdirSync(replacement);
  const claudeRow = {
    tool: 'claude',
    id: 'claude-1',
    title: 'Fix build engine',
    cwd: original,
    when: '2h ago',
  };
  const codexRow = {
    tool: 'codex',
    id: 'codex-1',
    title: 'Review API changes',
    cwd: '/other/otherproj',
    when: '1d ago',
    topic_members: [{ tool: 'codex', id: 'codex-1' }, { tool: 'codex', id: 'codex-2' }],
  };
  const fixturePath = path.join(tmp, 'sessions.json');
  const codexFixturePath = path.join(tmp, 'sessions-codex.json');
  const logPath = path.join(tmp, 'args.log');
  fs.writeFileSync(fixturePath, JSON.stringify([claudeRow, codexRow]));
  fs.writeFileSync(codexFixturePath, JSON.stringify([codexRow]));
  const fakeCw = path.join(tmp, 'fake-cw');
  fs.writeFileSync(fakeCw, [
    '#!/bin/sh',
    `printf '%s\\n' "$*" >> ${shellSingleQuote(logPath)}`,
    'case "$1" in',
    '  sessions)',
    '    case "$*" in',
    `      *"--tool codex"*) cat ${shellSingleQuote(codexFixturePath)} ;;`,
    `      *) cat ${shellSingleQuote(fixturePath)} ;;`,
    '    esac',
    '    ;;',
    "  show) printf '# Conversation\\n\\nHello from fake cw\\n' ;;",
    '  rename) echo "renamed: Fake session -> new title" ;;',
    '  *) echo "unexpected args: $*" >&2; exit 2 ;;',
    'esac',
  ].join('\n') + '\n');
  fs.chmodSync(fakeCw, 0o755);

  const config = { cwPath: fakeCw, includeAll: false };
  const state = {
    commands: new Map(),
    contentProvider: null,
    view: null,
    terminals: [],
    clipboard: '',
    shownDoc: null,
    messages: [],
    inputBoxResult: undefined,
    quickPickResult: undefined,
    warningResult: undefined,
    openDialogResult: undefined,
    openDialogs: [],
  };

  class EventEmitter {
    constructor() {
      this.listeners = [];
      this.event = (fn) => {
        this.listeners.push(fn);
        return { dispose() {} };
      };
    }
    fire(value) {
      for (const fn of this.listeners) fn(value);
    }
    dispose() {}
  }

  class TreeItem {
    constructor(label, collapsibleState) {
      this.label = label;
      this.collapsibleState = collapsibleState;
    }
  }

  class MarkdownString {
    constructor() {
      this.value = '';
    }
    appendMarkdown(text) {
      this.value += text;
      return this;
    }
  }

  class ThemeIcon {
    constructor(id) {
      this.id = id;
    }
  }

  const vscode = {
    EventEmitter,
    TreeItem,
    MarkdownString,
    ThemeIcon,
    TreeItemCollapsibleState: { None: 0, Collapsed: 1, Expanded: 2 },
    Uri: {
      from(parts) {
        return {
          ...parts,
          toString() {
            return `${parts.scheme}:${parts.path}?${parts.query || ''}`;
          },
        };
      },
    },
    workspace: {
      workspaceFolders: [{ uri: { fsPath: workspace } }, { uri: { fsPath: original } }],
      getConfiguration: () => ({
        get(key, def) {
          return Object.prototype.hasOwnProperty.call(config, key) ? config[key] : def;
        },
      }),
      registerTextDocumentContentProvider(scheme, provider) {
        state.contentProvider = { scheme, provider };
        return { dispose() {} };
      },
      onDidChangeConfiguration() {
        return { dispose() {} };
      },
      async openTextDocument(uri) {
        return { uri };
      },
    },
    window: {
      createTreeView(id, options) {
        state.view = {
          id,
          provider: options.treeDataProvider,
          description: '',
          dispose() {},
        };
        return state.view;
      },
      createTerminal(options) {
        const terminal = {
          options,
          shown: false,
          sent: [],
          show() {
            terminal.shown = true;
          },
          sendText(text, addNewLine) {
            terminal.sent.push({ text, addNewLine });
          },
        };
        state.terminals.push(terminal);
        return terminal;
      },
      async showInputBox() {
        return state.inputBoxResult;
      },
      async showQuickPick(items) {
        return state.quickPickResult ? state.quickPickResult(items) : undefined;
      },
      showInformationMessage(message) {
        state.messages.push(['info', message]);
      },
      async showWarningMessage(message, options, ...items) {
        state.messages.push(['warn', message, options, items]);
        return state.warningResult;
      },
      async showOpenDialog(options) {
        state.openDialogs.push(options);
        return state.openDialogResult;
      },
      showErrorMessage(message) {
        state.messages.push(['error', message]);
      },
      setStatusBarMessage(message) {
        state.messages.push(['status', message]);
      },
      async showTextDocument(doc) {
        state.shownDoc = doc;
      },
    },
    commands: {
      registerCommand(id, handler) {
        state.commands.set(id, handler);
        return { dispose() {} };
      },
    },
    env: {
      clipboard: {
        async writeText(text) {
          state.clipboard = text;
        },
      },
    },
  };

  const originalLoad = Module._load;
  Module._load = function (request, parent, isMain) {
    if (request === 'vscode') return vscode;
    return originalLoad.apply(this, arguments);
  };
  let extension;
  try {
    delete require.cache[require.resolve('../extension.js')];
    extension = require('../extension.js');
  } finally {
    Module._load = originalLoad;
  }

  const context = { subscriptions: [] };
  try {
    extension.activate(context);
    assert.equal(state.view.id, 'crossweave.sessions');

    await state.commands.get('crossweave.refresh')();
    let children = state.view.provider.getChildren();
    assert.equal(children.length, 2);
    assert.equal(children[0].title, 'Fix build engine');
    assert.equal(children[1].title, 'Review API changes');

    const item = state.view.provider.getTreeItem(children[0]);
    assert.equal(item.description, `claude · 2h ago · ${path.basename(original)}`);
    assert.equal(item.command.command, 'crossweave.resumeSession');
    assert.equal(item.contextValue, 'crossweaveSession');

    state.inputBoxResult = 'codex';
    await state.commands.get('crossweave.filter')();
    children = state.view.provider.getChildren();
    assert.equal(children.length, 1);
    assert.equal(children[0].title, 'Review API changes');
    assert.match(state.view.description, /过滤: codex/);

    state.inputBoxResult = '';
    await state.commands.get('crossweave.filter')();
    assert.equal(state.view.provider.getChildren().length, 2);

    state.quickPickResult = (items) => items.find((i) => i.tool === 'codex');
    await state.commands.get('crossweave.selectTool')();
    children = state.view.provider.getChildren();
    assert.equal(children.length, 1);
    assert.equal(children[0].tool, 'codex');
    let log = fs.readFileSync(logPath, 'utf8');
    assert.match(log, /sessions --json --limit all --tool codex/);

    state.quickPickResult = (items) => items.find((i) => i.tool === null);
    await state.commands.get('crossweave.selectTool')();
    children = state.view.provider.getChildren();
    assert.equal(children.length, 2);

    await state.commands.get('crossweave.toggleHere')();
    log = fs.readFileSync(logPath, 'utf8');
    assert.match(log, /sessions --json --limit all --cwd/);
    await state.commands.get('crossweave.toggleHere')();

    const claude = children.find((s) => s.id === 'claude-1');
    await state.commands.get('crossweave.resumeSession')(claude);
    const terminal = state.terminals[state.terminals.length - 1];
    assert.equal(terminal.shown, true);
    assert.equal(terminal.options.cwd, original);
    assert.equal(terminal.sent.length, 1);
    assert.equal(terminal.sent[0].text, `${fakeCw} resume claude claude-1`);
    assert.equal(terminal.sent[0].addNewLine, true);

    // Missing and unknown recorded CWD must never fall back to workspace #1.
    const resume = state.commands.get('crossweave.resumeSession');
    const missing = { ...claude, cwd: path.join(tmp, 'missing') };
    const unknown = { ...claude, cwd: '?' };
    const baseline = state.terminals.length;
    for (const row of [missing, unknown, { ...claude, cwd: fixturePath }, { ...claude, cwd: '.' }]) {
      await resume(row);
      assert.equal(state.terminals.length, baseline);
      const warning = state.messages.at(-1);
      assert.equal(warning[0], 'warn');
      assert.ok(warning[1].includes(row.cwd));
      assert.equal(warning[2].modal, true);
    }
    assert.equal(state.openDialogs.length, 0);

    state.warningResult = '选择目录…';
    await resume(missing); // dismiss the folder picker
    assert.equal(state.terminals.length, baseline);
    assert.equal(state.openDialogs.at(-1).canSelectFolders, true);
    assert.equal(state.openDialogs.at(-1).canSelectFiles, false);

    state.openDialogResult = [{ fsPath: missing.cwd }];
    await resume(missing); // selected directory does not exist
    assert.equal(state.terminals.length, baseline);

    state.openDialogResult = [{ fsPath: replacement }];
    await resume(missing);
    let redirected = state.terminals.at(-1);
    assert.equal(state.terminals.length, baseline + 1);
    assert.equal(redirected.options.cwd, replacement);
    assert.equal(redirected.sent[0].text,
      `${fakeCw} resume claude claude-1 --cwd '${replacement}'`);

    await resume(unknown);
    redirected = state.terminals.at(-1);
    assert.equal(state.terminals.length, baseline + 2);
    assert.equal(redirected.options.cwd, replacement);
    assert.match(redirected.sent[0].text, / --cwd /);

    // Remote sessions must stop before showing a folder picker.
    const dialogs = state.openDialogs.length;
    await resume({ ...missing, machine: 'other-host' });
    assert.equal(state.terminals.length, baseline + 2);
    assert.equal(state.openDialogs.length, dialogs);

    state.warningResult = undefined;
    state.openDialogResult = undefined;

    await state.commands.get('crossweave.copyResumeCommand')(claude);
    assert.equal(state.clipboard, `${fakeCw} resume claude claude-1`);

    await state.commands.get('crossweave.showSession')(claude);
    assert.ok(state.shownDoc);
    assert.equal(state.shownDoc.uri.scheme, 'crossweave-session');
    assert.equal(
      state.contentProvider.provider.provideTextDocumentContent(state.shownDoc.uri),
      '# Conversation\n\nHello from fake cw\n'
    );
    const showLog = fs.readFileSync(logPath, 'utf8');
    assert.match(showLog, /show claude claude-1/);

    state.inputBoxResult = 'Fix build engine v2';
    await state.commands.get('crossweave.renameSession')(claude);
    const renameLines = fs.readFileSync(logPath, 'utf8').trim().split('\n');
    assert.equal(renameLines.slice(-2)[0], 'rename claude claude-1 Fix build engine v2');
    assert.equal(renameLines.slice(-1)[0], 'sessions --json --limit all');
    assert.ok(
      state.messages.some(([, msg]) => msg.includes('renamed: Fake session -> new title'))
    );

    state.inputBoxResult = '   ';
    await state.commands.get('crossweave.renameSession')(claude);
    const suggestLines = fs.readFileSync(logPath, 'utf8').trim().split('\n');
    assert.equal(suggestLines.slice(-2)[0], 'rename claude claude-1');

    state.inputBoxResult = undefined;
    const beforeCancel = fs.readFileSync(logPath, 'utf8').trim().split('\n').length;
    await state.commands.get('crossweave.renameSession')(claude);
    assert.equal(fs.readFileSync(logPath, 'utf8').trim().split('\n').length, beforeCancel);

    state.messages = [];
    await state.commands.get('crossweave.renameSession')({ ...claude, extra_home: '/mnt/other' });
    assert.ok(state.messages.some(([kind, msg]) => kind === 'warn' && msg.includes('外部目录')));

    // With shell integration available, wait for the prompt before executing
    // instead of writing into the PTY early (which echoes the command twice).
    state.shellCallbacks = [];
    state.shellExecuted = [];
    vscode.window.onDidChangeTerminalShellIntegration = (cb) => {
      state.shellCallbacks.push(cb);
      return {
        dispose() {
          state.shellCallbacks = state.shellCallbacks.filter((item) => item !== cb);
        },
      };
    };
    await state.commands.get('crossweave.resumeSession')(claude);
    const shellTerminal = state.terminals[state.terminals.length - 1];
    assert.equal(shellTerminal.sent.length, 0);
    assert.equal(state.shellCallbacks.length, 1);
    state.shellCallbacks[0]({
      terminal: shellTerminal,
      shellIntegration: {
        executeCommand(text) {
          state.shellExecuted.push(text);
        },
      },
    });
    assert.deepEqual(state.shellExecuted, [`${fakeCw} resume claude claude-1`]);
    assert.equal(shellTerminal.sent.length, 0);
  } finally {
    for (const sub of context.subscriptions) {
      if (sub && typeof sub.dispose === 'function') sub.dispose();
    }
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

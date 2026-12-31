//! `cw ui` - an interactive session picker in the terminal.
//!
//! Native Rust port of `src/crossweave/ui.py` using `crossterm` so it works
//! uniformly across Linux, macOS, and Windows without Python or `curses`.

use std::collections::{HashMap, HashSet};
use std::env;
use std::io::{self, IsTerminal, Write};
use std::process::Command;

use crossterm::cursor::{Hide, MoveTo, Show};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::style::{Attribute, Color, Print, ResetColor, SetAttribute, SetForegroundColor};
use crossterm::terminal::{
    self, Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen,
};
use crossterm::{execute, queue};

use crate::cache::write_list_cache;
use crate::common::{plural_word, same_path, StorePaths, TOOLS};
use crate::delete::cmd_delete;
use crate::model::{list_cache_entry, LightRecord, ResolvedRow};
#[cfg(feature = "vault")]
use crate::note::cmd_note;
use crate::rename::cmd_rename;
use crate::render::{char_width, clip, clip_tail, display_width, pad, TURNS_WIDTH};
use crate::show::cmd_show;
use crate::stores;
use crate::vault_index::{
    load_vault_indexes, topic_note_for, topic_note_is_stale, TopicNoteEntry,
};
use crate::zcode::{zcode_cli_on_path, zcode_tui_known_missing};

#[cfg(feature = "vault")]
pub const KEYS_HELP: &str = "↑↓ move  →← unfold  / filter  Tab tool  . dir  Enter resume  \
v view  h handoff  n note  r rename  d delete  q quit";
#[cfg(not(feature = "vault"))]
pub const KEYS_HELP: &str = "↑↓ move  →← unfold  / filter  Tab tool  . dir  Enter resume  \
v view  h handoff  r rename  d delete  q quit";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowKind {
    Row,
    Head,
    Member,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickerAction {
    Quit,
    Resume,
    Note,
    Delete,
    Rename,
    Show,
    Handoff(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UiKey {
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
    Enter,
    Esc,
    Backspace,
    Tab,
    CtrlC,
    Char(char),
    Other,
}

impl From<KeyEvent> for UiKey {
    fn from(ev: KeyEvent) -> Self {
        if ev.modifiers.contains(KeyModifiers::CONTROL)
            && matches!(ev.code, KeyCode::Char('c') | KeyCode::Char('C'))
        {
            return UiKey::CtrlC;
        }
        match ev.code {
            KeyCode::Up => UiKey::Up,
            KeyCode::Down => UiKey::Down,
            KeyCode::Left => UiKey::Left,
            KeyCode::Right => UiKey::Right,
            KeyCode::PageUp => UiKey::PageUp,
            KeyCode::PageDown => UiKey::PageDown,
            KeyCode::Home => UiKey::Home,
            KeyCode::End => UiKey::End,
            KeyCode::Enter => UiKey::Enter,
            KeyCode::Esc => UiKey::Esc,
            KeyCode::Backspace => UiKey::Backspace,
            KeyCode::Tab => UiKey::Tab,
            KeyCode::Char(c) => {
                if ev.modifiers.contains(KeyModifiers::CONTROL)
                    || ev.modifiers.contains(KeyModifiers::ALT)
                {
                    UiKey::Other
                } else {
                    UiKey::Char(c)
                }
            }
            _ => UiKey::Other,
        }
    }
}

fn tool_color(tool: &str) -> Color {
    match tool {
        "claude" | "pi" => Color::Yellow,
        "codex" => Color::Green,
        "kimi" | "agy" => Color::Cyan,
        "step" | "mcode" => Color::Magenta,
        "zcode" => Color::Blue,
        "opencode" => Color::White,
        "kiro" => Color::Red,
        _ => Color::Reset,
    }
}

/// Gather `(ResolvedRow, LightRecord)` for every session the default listing
/// would show, newest first: dropping empty Claude `/clear` sessions and
/// tool-started sessions.
pub fn gather(paths: &StorePaths) -> Vec<(ResolvedRow, LightRecord)> {
    let mut light = stores::gather_light_records(paths, None, false);
    light.sort_by(|a, b| b.ts.total_cmp(&a.ts));
    let mut out = Vec::with_capacity(light.len());
    for r in light {
        if r.tool == "claude"
            && r.path
                .as_deref()
                .is_some_and(stores::claude::is_empty)
        {
            continue;
        }
        let row = stores::resolve_row(paths, &r);
        if stores::is_tool_started_row(paths, &row, Some(&r)) {
            continue;
        }
        out.push((row, r));
    }
    out
}

/// Every filter word appears in the row's title, cwd, tool, or id (case-folded),
/// the row matches `tool` when set, and `here` when set.
pub fn matches(
    row: &ResolvedRow,
    words: &[String],
    tool: Option<&str>,
    here: Option<&str>,
) -> bool {
    if let Some(t) = tool {
        if row.tool != t {
            return false;
        }
    }
    if let Some(h) = here {
        if !same_path(Some(&row.cwd), Some(h)) {
            return false;
        }
    }
    if words.is_empty() {
        return true;
    }
    let hay = format!("{} {} {} {}", row.tool, row.full_id, row.cwd, row.title).to_lowercase();
    words.iter().all(|w| hay.contains(w.as_str()))
}

/// Split text into display-width lines, at most `max_lines` of them, marking
/// truncation on the last line with `…`.
pub fn wrap(text: &str, width: usize, max_lines: usize) -> Vec<String> {
    if max_lines < 1 || width < 2 {
        return Vec::new();
    }
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut cut = false;

    for ch in normalized.chars() {
        let cw = char_width(ch);
        if display_width(&cur) + cw > width {
            lines.push(cur);
            cur = String::new();
            if lines.len() == max_lines {
                cut = true;
                break;
            }
        }
        cur.push(ch);
    }
    if !cut && !cur.is_empty() {
        lines.push(cur);
    }
    if cut {
        if let Some(last) = lines.last_mut() {
            while !last.is_empty() && display_width(last) + 1 > width {
                last.pop();
            }
            last.push('…');
        }
    }
    lines
}

pub struct Picker {
    pub items: Vec<(ResolvedRow, LightRecord)>,
    pub cwd: String,
    pub query: String,
    pub typing: bool,
    pub handoff_to: Option<Vec<String>>,
    pub tool: Option<String>,
    pub here_only: bool,
    pub expanded: HashSet<String>,
    pub cursor: usize,
    pub top: usize,

    pub details: HashMap<String, (Option<usize>, Option<String>)>,
    pub turns: HashMap<String, Option<usize>>,

    pub noted: HashMap<String, f64>,
    pub topic_noted: Vec<TopicNoteEntry>,
    pub wiked: HashMap<String, Vec<String>>,

    pub tools: Vec<String>,
    pub topic_of: HashMap<String, String>,

    pub shown: Vec<usize>,
    pub kind: Vec<RowKind>,
    pub members: HashMap<String, Vec<usize>>,
    pub key_of: HashMap<String, String>,
    pub topic_count: HashMap<String, usize>,
}

impl Picker {
    pub fn new(paths: &StorePaths, items: Vec<(ResolvedRow, LightRecord)>, cwd: String) -> Self {
        let vault_idx = load_vault_indexes(paths.vault_dir.as_deref(), true);
        let tools = Self::collect_tools(&items);
        let mut picker = Self {
            items,
            cwd,
            query: String::new(),
            typing: false,
            handoff_to: None,
            tool: None,
            here_only: false,
            expanded: HashSet::new(),
            cursor: 0,
            top: 0,
            details: HashMap::new(),
            turns: HashMap::new(),
            noted: vault_idx.noted,
            topic_noted: vault_idx.topic_noted,
            wiked: vault_idx.wiki,
            tools,
            topic_of: HashMap::new(),
            shown: Vec::new(),
            kind: Vec::new(),
            members: HashMap::new(),
            key_of: HashMap::new(),
            topic_count: HashMap::new(),
        };
        picker.link(paths);
        picker.refilter();
        picker
    }

    fn collect_tools(items: &[(ResolvedRow, LightRecord)]) -> Vec<String> {
        TOOLS
            .iter()
            .filter(|&&t| items.iter().any(|(r, _)| r.tool == t))
            .map(|&t| t.to_string())
            .collect()
    }

    pub fn link(&mut self, paths: &StorePaths) {
        let recs: Vec<&LightRecord> = self.items.iter().map(|(_, rec)| rec).collect();
        let groups = stores::link_groups(paths, &recs);
        self.link_with_groups(&groups);
    }

    pub fn link_with_groups(&mut self, groups: &HashMap<(String, String), usize>) {
        // Items are newest first, so the last one seen in each group is the oldest.
        let mut oldest: HashMap<usize, String> = HashMap::new();
        for (row, _) in &self.items {
            if let Some(&gid) = groups.get(&(row.tool.clone(), row.full_id.clone())) {
                oldest.insert(gid, row.full_id.clone());
            }
        }
        self.topic_of.clear();
        for (row, _) in &self.items {
            if let Some(&gid) = groups.get(&(row.tool.clone(), row.full_id.clone())) {
                if let Some(old_id) = oldest.get(&gid) {
                    self.topic_of.insert(row.full_id.clone(), old_id.clone());
                    continue;
                }
            }
            self.topic_of
                .insert(row.full_id.clone(), row.full_id.clone());
        }
    }

    pub fn reload(&mut self, paths: &StorePaths, items: Vec<(ResolvedRow, LightRecord)>) {
        let keep_id = self.selected().map(|(r, _)| r.full_id.clone());
        self.items = items;
        self.details.clear();
        self.turns.clear();
        let vault_idx = load_vault_indexes(paths.vault_dir.as_deref(), true);
        self.noted = vault_idx.noted;
        self.topic_noted = vault_idx.topic_noted;
        self.wiked = vault_idx.wiki;
        self.tools = Self::collect_tools(&self.items);
        self.link(paths);
        if let Some(ref active) = self.tool {
            if !self.tools.contains(active) {
                self.tool = None;
            }
        }
        self.refilter();
        if let Some(target_id) = keep_id {
            for (n, &idx) in self.shown.iter().enumerate() {
                if self.items[idx].0.full_id == target_id {
                    self.cursor = n;
                    break;
                }
            }
        }
    }

    pub fn refilter(&mut self) {
        let words: Vec<String> = self
            .query
            .to_lowercase()
            .split_whitespace()
            .map(ToString::to_string)
            .collect();
        let here = self.here_only.then_some(self.cwd.as_str());
        let tool = self.tool.as_deref();

        let matched: Vec<usize> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(idx, (row, _))| matches(row, &words, tool, here).then_some(idx))
            .collect();

        let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
        for &idx in &matched {
            let sid = &self.items[idx].0.full_id;
            let key = self
                .topic_of
                .get(sid)
                .cloned()
                .unwrap_or_else(|| sid.clone());
            groups.entry(key).or_default().push(idx);
        }

        self.shown.clear();
        self.kind.clear();
        self.members.clear();
        self.key_of.clear();
        self.topic_count.clear();

        for &idx in &matched {
            let sid = &self.items[idx].0.full_id;
            let key = self
                .topic_of
                .get(sid)
                .cloned()
                .unwrap_or_else(|| sid.clone());
            let Some(group) = groups.get(&key) else {
                self.shown.push(idx);
                self.kind.push(RowKind::Row);
                continue;
            };
            if group.len() < 2 {
                self.shown.push(idx);
                self.kind.push(RowKind::Row);
                continue;
            }
            if group[0] != idx {
                continue;
            }
            self.shown.push(idx);
            self.kind.push(RowKind::Head);
            self.members.insert(sid.clone(), group.clone());
            self.key_of.insert(sid.clone(), key.clone());
            self.topic_count.insert(sid.clone(), group.len());
            if self.expanded.contains(&key) {
                for &member_idx in &group[1..] {
                    self.shown.push(member_idx);
                    self.kind.push(RowKind::Member);
                }
            }
        }

        self.cursor = self.cursor.min(self.shown.len().saturating_sub(1));
    }

    pub fn write_cache(&self, paths: &StorePaths) {
        let mut entries = Vec::with_capacity(self.shown.len());
        for (n, &idx) in self.shown.iter().enumerate() {
            let (row, rec) = &self.items[idx];
            let member_rows: Option<Vec<ResolvedRow>> = if self.kind[n] == RowKind::Head {
                self.members.get(&row.full_id).map(|idxs| {
                    idxs.iter()
                        .map(|&m_idx| self.items[m_idx].0.clone())
                        .collect()
                })
            } else {
                None
            };
            entries.push(list_cache_entry(
                row,
                member_rows.as_deref(),
                rec.extra_home.as_deref(),
            ));
        }
        write_list_cache(&paths.list_cache_file, &entries);
    }

    pub fn head_index(&self, mut n: usize) -> usize {
        while n > 0 && self.kind[n] == RowKind::Member {
            n -= 1;
        }
        n
    }

    pub fn toggle(&mut self, unfold: Option<bool>) {
        if self.shown.is_empty() {
            return;
        }
        let n = self.head_index(self.cursor);
        if self.kind[n] != RowKind::Head {
            return;
        }
        let sid = self.items[self.shown[n]].0.full_id.clone();
        let Some(key) = self.key_of.get(&sid).cloned() else {
            return;
        };
        let want_unfold = unfold.unwrap_or_else(|| !self.expanded.contains(&key));
        if want_unfold {
            self.expanded.insert(key);
        } else {
            self.expanded.remove(&key);
            self.cursor = n;
        }
        self.refilter();
    }

    pub fn topic_note(&self, sid: &str) -> Option<&'static str> {
        let idxs = self.members.get(sid)?;
        let ids: Vec<&str> = idxs
            .iter()
            .map(|&i| self.items[i].0.full_id.as_str())
            .collect();
        let got = topic_note_for(&self.topic_noted, &ids)?;
        let recs: Vec<&LightRecord> = idxs.iter().map(|&i| &self.items[i].1).collect();
        if topic_note_is_stale(&recs, got) {
            Some("✎+")
        } else {
            Some("✎")
        }
    }

    pub fn turns_of(&mut self, paths: &StorePaths, idx: usize) -> Option<usize> {
        let sid = self.items[idx].1.id.clone();
        if let Some(&cached) = self.turns.get(&sid) {
            return cached;
        }
        let val = stores::session_turns(paths, &self.items[idx].1);
        self.turns.insert(sid, val);
        val
    }

    pub fn topic_turns(&mut self, paths: &StorePaths, sid: &str) -> Option<usize> {
        let idxs = self.members.get(sid)?.clone();
        let mut total = 0usize;
        let mut any = false;
        for idx in idxs {
            if let Some(c) = self.turns_of(paths, idx) {
                if c > 0 {
                    total += c;
                    any = true;
                }
            }
        }
        any.then_some(total)
    }

    pub fn detail(&mut self, paths: &StorePaths, idx: usize) -> (Option<usize>, Option<String>) {
        let sid = self.items[idx].1.id.clone();
        if let Some(cached) = self.details.get(&sid) {
            return cached.clone();
        }
        let last = stores::session_last_message(paths, &self.items[idx].1);
        let turns = self.turns_of(paths, idx);
        let entry = (turns, last);
        self.details.insert(sid, entry.clone());
        entry
    }

    pub fn selected(&self) -> Option<&(ResolvedRow, LightRecord)> {
        self.shown.get(self.cursor).map(|&idx| &self.items[idx])
    }

    pub fn selected_item_index(&self) -> Option<usize> {
        self.shown.get(self.cursor).copied()
    }

    pub fn move_cursor(&mut self, delta: isize) {
        if self.shown.is_empty() {
            return;
        }
        let max_idx = (self.shown.len() - 1) as isize;
        let next = (self.cursor as isize + delta).clamp(0, max_idx);
        self.cursor = next as usize;
    }

    pub fn key(&mut self, ev: UiKey, page: usize) -> Option<PickerAction> {
        if ev == UiKey::CtrlC {
            return Some(PickerAction::Quit);
        }
        if let Some(targets) = self.handoff_to.take() {
            if let UiKey::Char(c) = ev {
                if let Some(d) = c.to_digit(10) {
                    let n = d as usize;
                    if n >= 1 && n <= targets.len() {
                        return Some(PickerAction::Handoff(targets[n - 1].clone()));
                    }
                }
            }
            return None;
        }
        if self.typing {
            match ev {
                UiKey::Enter => {
                    self.typing = false;
                    return (!self.shown.is_empty()).then_some(PickerAction::Resume);
                }
                UiKey::Esc => {
                    self.typing = false;
                    self.query.clear();
                }
                UiKey::Backspace => {
                    self.query.pop();
                }
                UiKey::Up => {
                    self.move_cursor(-1);
                    return None;
                }
                UiKey::Down => {
                    self.move_cursor(1);
                    return None;
                }
                UiKey::Char(c) if !c.is_control() => {
                    self.query.push(c);
                }
                _ => return None,
            }
            self.cursor = 0;
            self.refilter();
            return None;
        }

        match ev {
            UiKey::Char('q') => return Some(PickerAction::Quit),
            UiKey::Esc => {
                if !self.query.is_empty() {
                    self.query.clear();
                    self.refilter();
                    return None;
                }
                return Some(PickerAction::Quit);
            }
            UiKey::Enter => return (!self.shown.is_empty()).then_some(PickerAction::Resume),
            #[cfg(feature = "vault")]
            UiKey::Char('n') => return (!self.shown.is_empty()).then_some(PickerAction::Note),
            UiKey::Char('d') => return (!self.shown.is_empty()).then_some(PickerAction::Delete),
            UiKey::Char('r') => return (!self.shown.is_empty()).then_some(PickerAction::Rename),
            UiKey::Char('v') => return (!self.shown.is_empty()).then_some(PickerAction::Show),
            UiKey::Char('h') => {
                if let Some((row, _)) = self.selected() {
                    let source = row.tool.as_str();
                    self.handoff_to = Some(
                        TOOLS
                            .iter()
                            .filter(|&&t| t != source)
                            .map(|&t| t.to_string())
                            .collect(),
                    );
                }
            }
            UiKey::Char('/') => {
                self.typing = true;
            }
            UiKey::Right => self.toggle(Some(true)),
            UiKey::Char(' ') => self.toggle(None),
            UiKey::Left => self.toggle(Some(false)),
            UiKey::Up | UiKey::Char('k') => self.move_cursor(-1),
            UiKey::Down | UiKey::Char('j') => self.move_cursor(1),
            UiKey::PageUp => self.move_cursor(-(page as isize)),
            UiKey::PageDown => self.move_cursor(page as isize),
            UiKey::Home | UiKey::Char('g') => self.cursor = 0,
            UiKey::End | UiKey::Char('G') => {
                self.cursor = self.shown.len().saturating_sub(1);
            }
            UiKey::Tab => {
                let mut cycle: Vec<Option<String>> = Vec::with_capacity(self.tools.len() + 1);
                cycle.push(None);
                for t in &self.tools {
                    cycle.push(Some(t.clone()));
                }
                let pos = cycle
                    .iter()
                    .position(|x| x == &self.tool)
                    .unwrap_or(0);
                self.tool = cycle[(pos + 1) % cycle.len()].clone();
                self.cursor = 0;
                self.refilter();
            }
            UiKey::Char('.') => {
                self.here_only = !self.here_only;
                self.cursor = 0;
                self.refilter();
            }
            _ => {}
        }
        None
    }

    pub fn draw<W: Write>(&mut self, out: &mut W, paths: &StorePaths, w: u16, h: u16) -> io::Result<()> {
        let w_usize = w as usize;
        let h_usize = h as usize;
        if w_usize < 2 || h_usize < 2 {
            return Ok(());
        }
        let max_cols = w_usize - 1;
        let preview_h: usize = if h_usize >= 16 { 6 } else { 0 };
        let list_h = h_usize.saturating_sub(2 + preview_h).max(1);

        if self.cursor < self.top {
            self.top = self.cursor;
        } else if self.cursor >= self.top + list_h {
            self.top = self.cursor - list_h + 1;
        }

        queue!(out, Clear(ClearType::All))?;

        // Header line
        let mut scope = self
            .tool
            .clone()
            .unwrap_or_else(|| "all tools".to_string());
        if self.here_only {
            scope.push_str(", this dir");
        }
        let mut head = format!(" cw ui  {}/{}  [{scope}]", self.shown.len(), self.items.len());
        if self.typing || !self.query.is_empty() {
            head.push_str("  /");
            head.push_str(&self.query);
            if self.typing {
                head.push('_');
            }
        }
        queue!(
            out,
            MoveTo(0, 0),
            SetAttribute(Attribute::Bold),
            Print(clip(&head, max_cols)),
            SetAttribute(Attribute::Reset)
        )?;

        let w_tool = self
            .tools
            .iter()
            .map(|t| display_width(t))
            .max()
            .unwrap_or(6);
        let w_when = 9usize;
        let w_cwd = (w_usize / 4).clamp(8, 28);

        for i in 0..list_h {
            let n = self.top + i;
            if n >= self.shown.len() {
                break;
            }
            let item_idx = self.shown[n];
            let kind = self.kind[n];
            let tool = self.items[item_idx].0.tool.clone();
            let sid = self.items[item_idx].0.full_id.clone();
            let when = self.items[item_idx].0.when.clone();
            let cwd = self.items[item_idx].0.cwd.clone();
            let raw_title = self.items[item_idx].0.title.clone();

            let title = match kind {
                RowKind::Head => stores::without_inherited_mark(&raw_title).to_string(),
                RowKind::Member => {
                    let last_member =
                        n + 1 >= self.shown.len() || self.kind[n + 1] != RowKind::Member;
                    format!("{}{}", if last_member { "└ " } else { "├ " }, raw_title)
                }
                RowKind::Row => raw_title,
            };

            let turns = self.turns_of(paths, item_idx);
            let shown_turns = turns.map_or_else(|| "?".to_string(), |t| t.to_string());
            let mark = if same_path(Some(&cwd), Some(&self.cwd)) {
                "▸"
            } else {
                " "
            };
            let selected = n == self.cursor;
            let y = (1 + i) as u16;

            queue!(out, MoveTo(0, y))?;
            if selected {
                queue!(out, SetAttribute(Attribute::Reverse))?;
            }

            let mut x = 0usize;
            x += put_clipped(out, mark, max_cols.saturating_sub(x))?;

            let tool_cell = format!("{} ", pad(&tool, w_tool));
            queue!(out, SetForegroundColor(tool_color(&tool)))?;
            x += put_clipped(out, &tool_cell, max_cols.saturating_sub(x))?;
            queue!(out, ResetColor)?;
            if selected {
                queue!(out, SetAttribute(Attribute::Reverse))?;
            }

            let when_cell = format!("{} ", pad(&when, w_when));
            queue!(out, SetAttribute(Attribute::Dim))?;
            x += put_clipped(out, &when_cell, max_cols.saturating_sub(x))?;
            queue!(out, SetAttribute(Attribute::NormalIntensity))?;

            let cwd_cell = format!("{} ", pad(&clip_tail(&cwd, w_cwd), w_cwd));
            x += put_clipped(out, &cwd_cell, max_cols.saturating_sub(x))?;

            let mut rest = max_cols.saturating_sub(x);
            let turns_w = TURNS_WIDTH + 1;
            if rest > turns_w {
                let turns_cell = format!("{shown_turns:>TURNS_WIDTH$} ");
                queue!(out, SetAttribute(Attribute::Dim))?;
                x += put_clipped(out, &turns_cell, rest)?;
                queue!(out, SetAttribute(Attribute::NormalIntensity))?;
                rest = max_cols.saturating_sub(x);
            }

            if rest > 2 {
                let group_ids: Vec<String> = self
                    .members
                    .get(&sid)
                    .map(|idxs| {
                        idxs.iter()
                            .map(|&m_idx| self.items[m_idx].0.full_id.clone())
                            .collect()
                    })
                    .unwrap_or_else(|| vec![sid.clone()]);

                let fold = if let Some(&cnt) = self.topic_count.get(&sid) {
                    let is_exp = self
                        .key_of
                        .get(&sid)
                        .is_some_and(|k| self.expanded.contains(k));
                    format!("⧉ {cnt}{}", if is_exp { "▾" } else { "" })
                } else {
                    String::new()
                };

                let pen = self
                    .topic_note(&sid)
                    .map(str::to_string)
                    .or_else(|| {
                        group_ids
                            .iter()
                            .any(|g| self.noted.contains_key(g))
                            .then(|| "✎".to_string())
                    })
                    .unwrap_or_default();
                let wiki_mark = if group_ids.iter().any(|g| self.wiked.contains_key(g)) {
                    "⌗"
                } else {
                    ""
                };
                let marks = format!("{pen}{wiki_mark}{fold}");
                if !marks.is_empty() {
                    let marks_w = display_width(&marks);
                    let title_w = rest.saturating_sub(1 + marks_w);
                    let clipped_title = clip(&title, title_w);
                    x += put_clipped(out, &clipped_title, max_cols.saturating_sub(x))?;
                    let suffix = format!(" {marks}");
                    x += put_clipped(out, &suffix, max_cols.saturating_sub(x))?;
                } else {
                    let clipped_title = clip(&title, rest);
                    x += put_clipped(out, &clipped_title, max_cols.saturating_sub(x))?;
                }
            }

            if selected && x < max_cols {
                queue!(out, Print(" ".repeat(max_cols - x)))?;
            }
            if selected {
                queue!(out, SetAttribute(Attribute::Reset))?;
            }
        }

        // Preview pane
        if preview_h > 0 {
            let y0 = (h_usize - 1 - preview_h) as u16;
            queue!(
                out,
                MoveTo(0, y0),
                SetAttribute(Attribute::Dim),
                Print("─".repeat(max_cols)),
                SetAttribute(Attribute::Reset)
            )?;
            if let Some(item_idx) = self.selected_item_index() {
                let tool = self.items[item_idx].0.tool.clone();
                let sid = self.items[item_idx].0.full_id.clone();
                let when = self.items[item_idx].0.when.clone();
                let cwd = self.items[item_idx].0.cwd.clone();
                let (turns, last) = self.detail(paths, item_idx);

                let mut facts = format!(" {tool}  {sid}  {when}");
                if let Some(t) = turns {
                    if t > 0 {
                        facts.push_str(&format!(
                            "  {t} {}",
                            plural_word(t, "turn", "turns")
                        ));
                    }
                }
                if let Some(topic_pen) = self.topic_note(&sid) {
                    facts.push_str("  ✎ topic noted");
                    if topic_pen == "✎+" {
                        facts.push_str(" (behind its sessions)");
                    }
                } else if self.noted.contains_key(&sid) {
                    facts.push_str("  ✎ noted");
                }
                if let Some(pages) = self.wiked.get(&sid) {
                    facts.push_str("  ⌗ wiki: ");
                    facts.push_str(&pages.join(", "));
                }
                if let Some(&cnt) = self.topic_count.get(&sid) {
                    let total = self.topic_turns(paths, &sid);
                    facts.push_str(&format!(
                        "  ⧉ {cnt} {} on this topic",
                        plural_word(cnt, "session", "sessions")
                    ));
                    if let Some(tot) = total {
                        if tot > 0 {
                            facts.push_str(&format!(
                                ", {tot} {}",
                                plural_word(tot, "turn", "turns")
                            ));
                        }
                    }
                    if let Some(oldest_when) = self
                        .members
                        .get(&sid)
                        .and_then(|g| g.last())
                        .map(|&m_idx| self.items[m_idx].0.when.as_str())
                    {
                        facts.push_str(&format!(" since {oldest_when}"));
                    }
                    let is_exp = self
                        .key_of
                        .get(&sid)
                        .is_some_and(|k| self.expanded.contains(k));
                    facts.push_str(if is_exp { "  (← fold)" } else { "  (→ unfold)" });
                }

                queue!(
                    out,
                    MoveTo(0, y0 + 1),
                    SetAttribute(Attribute::Bold),
                    Print(clip(&facts, max_cols)),
                    SetAttribute(Attribute::Reset),
                    MoveTo(0, y0 + 2),
                    SetAttribute(Attribute::Dim),
                    Print(clip(&format!(" {cwd}"), max_cols)),
                    SetAttribute(Attribute::Reset)
                )?;

                let preview_text = match last {
                    Some(msg) if !msg.is_empty() => format!("↳ {msg}"),
                    _ => "↳ (no message text)".to_string(),
                };
                let lines = wrap(&preview_text, w_usize.saturating_sub(2), preview_h - 3);
                for (k, text) in lines.into_iter().enumerate() {
                    queue!(out, MoveTo(1, y0 + 3 + k as u16), Print(text))?;
                }
            }
        }

        // Footer bar
        let footer_y = (h_usize - 1) as u16;
        if let Some(ref targets) = self.handoff_to {
            let choices = targets
                .iter()
                .enumerate()
                .map(|(idx, t)| format!("{} {t}", idx + 1))
                .collect::<Vec<_>>()
                .join("  ");
            let ask = format!(" hand off to:  {choices}   (other key: cancel)");
            queue!(
                out,
                MoveTo(0, footer_y),
                SetAttribute(Attribute::Bold),
                Print(clip(&ask, max_cols)),
                SetAttribute(Attribute::Reset)
            )?;
        } else {
            queue!(
                out,
                MoveTo(0, footer_y),
                SetAttribute(Attribute::Dim),
                Print(clip(&format!(" {KEYS_HELP}"), max_cols)),
                SetAttribute(Attribute::Reset)
            )?;
        }

        out.flush()
    }
}

fn put_clipped<W: Write>(out: &mut W, text: &str, max_width: usize) -> io::Result<usize> {
    if max_width == 0 || text.is_empty() {
        return Ok(0);
    }
    let w = display_width(text);
    if w <= max_width {
        queue!(out, Print(text))?;
        return Ok(w);
    }
    let mut fit = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        let cw = char_width(ch);
        if used + cw > max_width {
            break;
        }
        fit.push(ch);
        used += cw;
    }
    if !fit.is_empty() {
        queue!(out, Print(&fit))?;
    }
    Ok(used)
}

struct TerminalGuard;

impl TerminalGuard {
    fn enter() -> io::Result<Self> {
        terminal::enable_raw_mode()?;
        let mut stdout = io::stdout();
        if let Err(err) = execute!(stdout, EnterAlternateScreen, Hide) {
            let _ = terminal::disable_raw_mode();
            return Err(err);
        }
        Ok(Self)
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let mut stdout = io::stdout();
        let _ = execute!(stdout, Show, LeaveAlternateScreen);
        let _ = terminal::disable_raw_mode();
    }
}

fn run_tui(paths: &StorePaths, picker: &mut Picker) -> io::Result<Option<PickerAction>> {
    let _guard = TerminalGuard::enter()?;
    let mut stdout = io::stdout();
    loop {
        let (w, h) = terminal::size()?;
        picker.draw(&mut stdout, paths, w, h)?;
        let ev = event::read()?;
        match ev {
            Event::Key(key_ev) => {
                if !matches!(key_ev.kind, KeyEventKind::Press | KeyEventKind::Repeat) {
                    continue;
                }
                let page = (h as usize).saturating_sub(9).max(1);
                if let Some(action) = picker.key(UiKey::from(key_ev), page) {
                    if action == PickerAction::Quit {
                        return Ok(None);
                    }
                    return Ok(Some(action));
                }
            }
            Event::Resize(_, _) => {}
            _ => {}
        }
    }
}

fn run_cw_command(args: &[&str]) -> i32 {
    let exe = match env::current_exe() {
        Ok(p) => p,
        Err(err) => {
            eprintln!("cw ui: failed to locate current executable: {err}");
            return 1;
        }
    };
    match Command::new(exe).args(args).status() {
        Ok(status) => status.code().unwrap_or(1),
        Err(err) => {
            eprintln!("cw ui: failed to run command: {err}");
            1
        }
    }
}

fn run_action(paths: &StorePaths, action: &PickerAction, row: &str, tool: &str, sid: &str) {
    println!("\n[{tool}] {sid}");
    match action {
        PickerAction::Note => {
            #[cfg(feature = "vault")]
            cmd_note(paths, &[row.to_string()]);
            #[cfg(not(feature = "vault"))]
            {
                let _ = (paths, row);
                eprintln!("cw ui: built without the vault extension");
            }
        }
        PickerAction::Delete => {
            cmd_delete(paths, &[row.to_string()]);
        }
        PickerAction::Rename => {
            print!("New title (empty: let the judge propose one): ");
            let _ = io::stdout().flush();
            let mut input = String::new();
            match io::stdin().read_line(&mut input) {
                Ok(0) | Err(_) => {
                    println!("\nNot renamed.");
                    return;
                }
                Ok(_) => {}
            }
            let title = input.trim();
            if title.is_empty() {
                cmd_rename(paths, &[row.to_string()]);
            } else {
                cmd_rename(paths, &[row.to_string(), title.to_string()]);
            }
        }
        _ => {}
    }
}

fn pause() -> bool {
    print!("\nEnter: back to the list   q: quit ");
    let _ = io::stdout().flush();
    let mut input = String::new();
    match io::stdin().read_line(&mut input) {
        Ok(0) | Err(_) => {
            println!();
            false
        }
        Ok(_) => !input.trim().eq_ignore_ascii_case("q"),
    }
}

pub fn cmd_ui(paths: &StorePaths, args: &[String]) -> i32 {
    if let Some(first) = args.first().map(String::as_str) {
        if first == "-h" || first == "--help" {
            println!(
                "Usage: cw ui\n\nPick a session from every tool's store and resume it.\n{KEYS_HELP}"
            );
            return 0;
        }
        eprintln!("cw ui: unexpected argument '{first}'");
        return 1;
    }

    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        eprintln!("cw ui: needs an interactive terminal -- `cw sessions` is the plain listing");
        return 1;
    }

    eprint!("cw ui: reading session stores…");
    let _ = io::stderr().flush();
    let items = gather(paths);
    eprint!("\r\x1b[K");
    let _ = io::stderr().flush();

    if items.is_empty() {
        println!("No sessions found.");
        return 0;
    }

    let cwd = env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut picker = Picker::new(paths, items, cwd);

    loop {
        let action = match run_tui(paths, &mut picker) {
            Ok(Some(act)) => act,
            Ok(None) => return 0,
            Err(err) => {
                eprintln!("cw ui: terminal error: {err}");
                return 1;
            }
        };

        let Some((row, _)) = picker.selected() else {
            continue;
        };
        let tool = row.tool.clone();
        let sid = row.full_id.clone();

        match action {
            PickerAction::Show => {
                if cmd_show(paths, &[tool, sid]) != 0 && !pause() {
                    return 0;
                }
                continue;
            }
            PickerAction::Resume => {
                let command = if tool == "zcode"
                    && zcode_cli_on_path()
                    && zcode_tui_known_missing(&paths.zcode_tui_memo)
                {
                    "chat"
                } else {
                    "resume"
                };
                let rc = run_cw_command(&[command, &tool, &sid]);
                if command == "chat" && rc == 0 {
                    picker.reload(paths, gather(paths));
                    continue;
                }
            }
            PickerAction::Handoff(ref target) => {
                picker.write_cache(paths);
                let row_num = (picker.cursor + 1).to_string();
                run_cw_command(&[&row_num, target]);
            }
            ref other => {
                picker.write_cache(paths);
                let row_num = (picker.cursor + 1).to_string();
                run_action(paths, other, &row_num, &tool, &sid);
            }
        }

        if !pause() {
            return 0;
        }
        if action == PickerAction::Note {
            let vault_idx = load_vault_indexes(paths.vault_dir.as_deref(), true);
            picker.noted = vault_idx.noted;
            picker.topic_noted = vault_idx.topic_noted;
        } else {
            eprint!("cw ui: reading session stores…");
            let _ = io::stderr().flush();
            let fresh = gather(paths);
            eprint!("\r\x1b[K");
            let _ = io::stderr().flush();
            picker.reload(paths, fresh);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_item(tool: &str, sid: &str, cwd: &str, title: &str) -> (ResolvedRow, LightRecord) {
        let row = ResolvedRow {
            tool: tool.to_string(),
            full_id: sid.to_string(),
            when: "1h ago".to_string(),
            short_id: ResolvedRow::short_id_for(sid),
            cwd: cwd.to_string(),
            title: title.to_string(),
        };
        let mut rec = LightRecord::new(tool, sid, 1000.0);
        rec.cwd = Some(cwd.to_string());
        rec.title = Some(title.to_string());
        (row, rec)
    }

    fn sample_items() -> Vec<(ResolvedRow, LightRecord)> {
        vec![
            make_item("claude", "aaa-1", "/w/crossweave", "Obsidian browser connection"),
            make_item("codex", "bbb-2", "/w/other", "fix the NFC lock"),
            make_item("kimi", "ccc-3", "/w/crossweave", "在共享盘上打开 vault"),
        ]
    }

    fn make_picker(
        items: Vec<(ResolvedRow, LightRecord)>,
        links: &[(&str, &str, usize)],
    ) -> Picker {
        let tools = Picker::collect_tools(&items);
        let mut groups: HashMap<(String, String), usize> = HashMap::new();
        for (idx, (row, _)) in items.iter().enumerate() {
            groups.insert((row.tool.clone(), row.full_id.clone()), idx + 100);
        }
        for &(tool, sid, gid) in links {
            groups.insert((tool.to_string(), sid.to_string()), gid);
        }
        let mut p = Picker {
            items,
            cwd: "/w/crossweave".to_string(),
            query: String::new(),
            typing: false,
            handoff_to: None,
            tool: None,
            here_only: false,
            expanded: HashSet::new(),
            cursor: 0,
            top: 0,
            details: HashMap::new(),
            turns: HashMap::new(),
            noted: HashMap::new(),
            topic_noted: Vec::new(),
            wiked: HashMap::new(),
            tools,
            topic_of: HashMap::new(),
            shown: Vec::new(),
            kind: Vec::new(),
            members: HashMap::new(),
            key_of: HashMap::new(),
            topic_count: HashMap::new(),
        };
        p.link_with_groups(&groups);
        p.refilter();
        p
    }

    fn shown_ids(p: &Picker) -> Vec<&str> {
        p.shown
            .iter()
            .map(|&idx| p.items[idx].0.full_id.as_str())
            .collect()
    }

    #[test]
    fn every_word_has_to_appear_case_folded() {
        let items = sample_items();
        assert!(matches(
            &items[0].0,
            &["obsidian".into(), "browser".into()],
            None,
            None
        ));
        assert!(!matches(
            &items[0].0,
            &["obsidian".into(), "nfc".into()],
            None,
            None
        ));
        assert!(matches(&items[1].0, &["other".into()], None, None));
        assert!(matches(&items[1].0, &["codex".into()], None, None));
        assert!(matches(&items[2].0, &["共享盘".into()], None, None));
    }

    #[test]
    fn tool_and_directory_narrow_the_list() {
        let items = sample_items();
        assert!(!matches(&items[0].0, &[], Some("codex"), None));
        assert!(matches(&items[2].0, &[], None, Some("/w/crossweave")));
        assert!(!matches(&items[1].0, &[], None, Some("/w/crossweave")));
    }

    #[test]
    fn typing_filters_and_enter_resumes_the_highlighted_row() {
        let mut p = make_picker(sample_items(), &[]);
        assert_eq!(p.key(UiKey::Char('/'), 10), None);
        assert!(p.typing);
        for ch in "nfc".chars() {
            p.key(UiKey::Char(ch), 10);
        }
        assert_eq!(shown_ids(&p), vec!["bbb-2"]);
        assert_eq!(p.key(UiKey::Enter, 10), Some(PickerAction::Resume));
        assert_eq!(p.selected().unwrap().0.full_id, "bbb-2");
    }

    #[test]
    fn escape_clears_the_filter_and_a_second_one_quits() {
        let mut p = make_picker(sample_items(), &[]);
        for ch in "/nfc".chars() {
            p.key(UiKey::Char(ch), 10);
        }
        assert_eq!(p.key(UiKey::Esc, 10), None);
        assert!(p.query.is_empty());
        assert_eq!(p.shown.len(), 3);
        assert!(!p.typing);
        assert_eq!(p.key(UiKey::Esc, 10), Some(PickerAction::Quit));
    }

    #[test]
    fn tab_cycles_tools_present_and_back_to_all() {
        let mut p = make_picker(sample_items(), &[]);
        let mut seen = Vec::new();
        for _ in 0..4 {
            p.key(UiKey::Tab, 10);
            seen.push(p.tool.clone());
        }
        assert_eq!(
            seen,
            vec![
                Some("claude".to_string()),
                Some("codex".to_string()),
                Some("kimi".to_string()),
                None,
            ]
        );
    }

    #[test]
    fn dot_keeps_only_this_directory() {
        let mut p = make_picker(sample_items(), &[]);
        p.key(UiKey::Char('.'), 10);
        assert_eq!(shown_ids(&p), vec!["aaa-1", "ccc-3"]);
    }

    #[test]
    fn cursor_stays_inside_the_list() {
        let mut p = make_picker(sample_items(), &[]);
        p.key(UiKey::Up, 10);
        assert_eq!(p.cursor, 0);
        p.key(UiKey::PageDown, 10);
        assert_eq!(p.cursor, 2);
        p.key(UiKey::Char('j'), 10);
        assert_eq!(p.cursor, 2);
    }

    #[test]
    fn enter_on_an_empty_list_does_nothing() {
        let mut p = make_picker(sample_items(), &[]);
        for ch in "/zzz".chars() {
            p.key(UiKey::Char(ch), 10);
        }
        assert!(p.shown.is_empty());
        assert_eq!(p.key(UiKey::Enter, 10), None);
    }

    #[test]
    fn wrap_fits_wide_text_and_marks_a_cut() {
        let wide = "共享盘".repeat(20);
        let lines = wrap(&wide, 10, 2);
        assert_eq!(lines.len(), 2);
        assert!(lines.iter().all(|l| display_width(l) <= 10));
        assert!(lines.last().unwrap().ends_with('…'));
        assert_eq!(wrap("short", 10, 2), vec!["short"]);
    }

    #[test]
    fn action_keys_name_the_command_for_the_highlighted_row() {
        let mut p = make_picker(sample_items(), &[]);
        #[cfg(feature = "vault")]
        assert_eq!(p.key(UiKey::Char('n'), 10), Some(PickerAction::Note));
        assert_eq!(p.key(UiKey::Char('d'), 10), Some(PickerAction::Delete));
        assert_eq!(p.key(UiKey::Char('r'), 10), Some(PickerAction::Rename));
        assert_eq!(p.key(UiKey::Char('v'), 10), Some(PickerAction::Show));
    }

    #[test]
    fn action_keys_are_letters_while_typing_a_filter() {
        let mut p = make_picker(sample_items(), &[]);
        p.key(UiKey::Char('/'), 10);
        for ch in "hndrv".chars() {
            assert_eq!(p.key(UiKey::Char(ch), 10), None);
        }
        assert_eq!(p.query, "hndrv");
    }

    #[test]
    fn handoff_asks_for_a_target_other_than_the_source() {
        let mut p = make_picker(sample_items(), &[]);
        assert_eq!(p.key(UiKey::Char('h'), 10), None);
        let targets = p.handoff_to.as_ref().unwrap();
        assert!(!targets.contains(&"claude".to_string()));
        assert!(!targets.contains(&"workbuddy".to_string()));
        let first = targets[0].clone();
        assert_eq!(
            p.key(UiKey::Char('1'), 10),
            Some(PickerAction::Handoff(first))
        );
        assert!(p.handoff_to.is_none());
    }

    #[test]
    fn any_other_key_cancels_the_handoff_question() {
        let mut p = make_picker(sample_items(), &[]);
        p.key(UiKey::Char('h'), 10);
        assert_eq!(p.key(UiKey::Char('x'), 10), None);
        assert!(p.handoff_to.is_none());
        assert_eq!(p.key(UiKey::Char('9'), 10), None);
    }

    #[test]
    fn topic_folds_and_unfolds_with_arrows_and_space() {
        let items = vec![
            sample_items()[0].clone(),
            make_item("kimi", "dev-3", "/w/api", "(handoff) DevGetter 上架"),
            sample_items()[1].clone(),
            make_item("claude", "dev-2", "/w/api", "(handoff) DevGetter 上架"),
            make_item("claude", "dev-1", "/w/api", "DevGetter 上架"),
        ];
        let mut p = make_picker(
            items,
            &[("kimi", "dev-3", 1), ("claude", "dev-2", 1), ("claude", "dev-1", 1)],
        );
        assert_eq!(shown_ids(&p), vec!["aaa-1", "dev-3", "bbb-2"]);
        assert_eq!(p.topic_count.get("dev-3"), Some(&3));

        p.cursor = 1;
        p.key(UiKey::Right, 10);
        assert_eq!(
            shown_ids(&p),
            vec!["aaa-1", "dev-3", "dev-2", "dev-1", "bbb-2"]
        );
        assert_eq!(
            p.kind,
            vec![
                RowKind::Row,
                RowKind::Head,
                RowKind::Member,
                RowKind::Member,
                RowKind::Row,
            ]
        );

        p.cursor = 3;
        assert_eq!(p.key(UiKey::Enter, 10), Some(PickerAction::Resume));
        assert_eq!(p.selected().unwrap().0.full_id, "dev-1");

        p.key(UiKey::Left, 10);
        assert_eq!(shown_ids(&p), vec!["aaa-1", "dev-3", "bbb-2"]);
        assert_eq!(p.cursor, 1);

        // Space toggles; plain row ignores right arrow
        p.key(UiKey::Char(' '), 10);
        assert_eq!(p.shown.len(), 5);
        p.key(UiKey::Char(' '), 10);
        assert_eq!(p.shown.len(), 3);
        p.cursor = 0;
        p.key(UiKey::Right, 10);
        assert_eq!(p.shown.len(), 3);
    }

    #[test]
    fn draw_renders_to_buffer_without_panicking() {
        let mut p = make_picker(sample_items(), &[]);
        let paths = StorePaths::from_env();
        let mut buf: Vec<u8> = Vec::new();
        p.draw(&mut buf, &paths, 100, 24).unwrap();
        let rendered = String::from_utf8_lossy(&buf);
        assert!(rendered.contains("cw ui"));
        assert!(rendered.contains("Obsidian browser connection"));
        assert!(rendered.contains("fix the NFC lock"));
    }
}

use std::collections::HashMap;
use std::env;
use std::io::Write;

use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::color::{ColorConfig, BOLD, DIM, YELLOW};
use crate::common::{plural_word, same_path, StorePaths};
use crate::model::{LightRecord, ResolvedRow};
use crate::stores::{link_groups, session_last_message, session_turns, without_inherited_mark};
use crate::vault_index::{
    is_stale, load_vault_indexes, topic_note_for, topic_note_is_stale, VaultIndexes,
};

pub const WHY_MAX_WIDTH: usize = 50;
pub const WHY_MIN_WIDTH: usize = 12;
pub const TITLE_MIN_WIDTH: usize = 12;
pub const TITLE_WITH_WHY_MAX_WIDTH: usize = 44;
pub const TURNS_WIDTH: usize = 5;
pub const CWD_MIN_WIDTH: usize = 8;
pub const MARK_WIDTH: usize = 2;
pub const TOPIC_SUMMARY_MAX: usize = 5;

pub fn terminal_columns() -> usize {
    #[cfg(unix)]
    unsafe {
        let mut ws: libc::winsize = std::mem::zeroed();
        if libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &mut ws) == 0 && ws.ws_col > 0 {
            return ws.ws_col as usize;
        }
    }
    if let Ok(raw) = env::var("COLUMNS") {
        if let Ok(cols) = raw.trim().parse::<usize>() {
            if cols > 0 {
                return cols;
            }
        }
    }
    100
}

pub fn char_width(ch: char) -> usize {
    ch.width().unwrap_or(0)
}

pub fn display_width(text: &str) -> usize {
    text.width()
}

pub fn pad(text: &str, width: usize) -> String {
    let w = display_width(text);
    if w >= width {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len() + (width - w));
    out.push_str(text);
    for _ in 0..(width - w) {
        out.push(' ');
    }
    out
}

pub fn clip(text: &str, width: usize) -> String {
    if display_width(text) <= width {
        return text.to_string();
    }
    let ellipsis = "…";
    let e_width = display_width(ellipsis);
    if width <= e_width {
        return ellipsis.chars().take(width).collect();
    }
    let budget = width - e_width;
    let mut out = String::new();
    let mut used = 0usize;
    for ch in text.chars() {
        let w = char_width(ch);
        if used + w > budget {
            break;
        }
        out.push(ch);
        used += w;
    }
    out.push_str(ellipsis);
    out
}

pub fn clip_tail(text: &str, width: usize) -> String {
    if display_width(text) <= width {
        return text.to_string();
    }
    let ellipsis = "…";
    let e_width = display_width(ellipsis);
    if width <= e_width {
        return ellipsis.chars().take(width).collect();
    }
    let budget = width - e_width;
    let mut keep = Vec::new();
    let mut used = 0usize;
    for ch in text.chars().rev() {
        let w = char_width(ch);
        if used + w > budget {
            break;
        }
        keep.push(ch);
        used += w;
    }
    keep.reverse();
    let mut out = String::from(ellipsis);
    out.extend(keep);
    out
}

pub fn same_saying(a: &str, b: &str) -> bool {
    a == b || b.starts_with(a) || a.starts_with(b)
}

/// Format a string identically to Python's `repr(s)` for single-line summary headers and messages.
pub fn py_repr(s: &str) -> String {
    let use_double = s.contains('\'') && !s.contains('"');
    let quote = if use_double { '"' } else { '\'' };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if c.is_control() => {
                let code = c as u32;
                if code <= 0xff {
                    out.push_str(&format!("\\x{code:02x}"));
                } else if code <= 0xffff {
                    out.push_str(&format!("\\u{code:04x}"));
                } else {
                    out.push_str(&format!("\\U{code:08x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

pub struct RenderOptions<'a> {
    pub paths: &'a StorePaths,
    pub sources: Option<&'a HashMap<String, LightRecord>>,
    pub folded: Option<&'a HashMap<String, Vec<ResolvedRow>>>,
    pub start: usize,
    pub notes: Option<&'a HashMap<(String, String), String>>,
    pub full_notes: bool,
    pub notes_label: &'a str,
    pub color: ColorConfig,
}

pub fn render_rows<W: Write>(
    out: &mut W,
    rows: &[ResolvedRow],
    opts: &RenderOptions<'_>,
) -> std::io::Result<()> {
    if rows.is_empty() {
        writeln!(out, "No sessions found.")?;
        return Ok(());
    }

    let color = opts.color;
    let cols = terminal_columns();
    let inline_why = opts.notes.is_some_and(|n| !n.is_empty()) && !opts.full_notes;
    let here = env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();

    let marks: Vec<bool> = rows
        .iter()
        .map(|r| !here.is_empty() && same_path(Some(&r.cwd), Some(&here)))
        .collect();
    let marker = "▸";

    let w_num = (opts.start + rows.len() - 1).to_string().len();
    let w_tool = rows
        .iter()
        .map(|r| display_width(&r.tool))
        .max()
        .unwrap_or(0)
        .max(4);
    let w_when = rows
        .iter()
        .map(|r| display_width(&r.when))
        .max()
        .unwrap_or(0)
        .max(4);
    let w_id = rows
        .iter()
        .map(|r| display_width(&r.short_id))
        .max()
        .unwrap_or(0)
        .max(2);
    let mut w_cwd = rows
        .iter()
        .map(|r| display_width(&r.cwd))
        .max()
        .unwrap_or(0)
        .max(3)
        .min(if inline_why { 24 } else { 40 });

    let mut show_turns = opts.sources.is_some() && !inline_why;
    let show_last = show_turns;

    let folded_map = opts.folded;
    let vault_idx: VaultIndexes = if opts.sources.is_some() {
        load_vault_indexes(
            opts.paths.vault_dir.as_deref(),
            folded_map.is_some_and(|m| !m.is_empty()),
        )
    } else {
        VaultIndexes::default()
    };

    let noted_mark = "✎";
    let wiki_mark = "⌗";
    let topic_mark = "⧉";
    let last_prefix = "└";

    // Topics (listing only, non-folded rows that share parent/handoff/fork links)
    let mut topics: HashMap<usize, Vec<&ResolvedRow>> = HashMap::new();
    let mut topic_size: HashMap<String, usize> = HashMap::new();
    if let Some(sources) = opts.sources {
        let in_rows: Vec<&LightRecord> = rows
            .iter()
            .filter_map(|r| sources.get(&r.full_id))
            .collect();
        let group = link_groups(opts.paths, &in_rows);
        let mut by_group: HashMap<usize, Vec<&ResolvedRow>> = HashMap::new();
        for r in rows {
            if let Some(&g) = group.get(&(r.tool.clone(), r.full_id.clone())) {
                by_group.entry(g).or_default().push(r);
            }
        }
        for (g, members) in by_group {
            if members.len() >= 2 {
                let len = members.len();
                for m in &members {
                    topic_size.insert(m.full_id.clone(), len);
                }
                topics.insert(g, members);
            }
        }
    }

    if show_turns {
        let overhead = MARK_WIDTH + w_num + w_tool + w_when + w_id + 10;
        let room = cols as isize - overhead as isize - (TURNS_WIDTH + 2) as isize;
        let avail_cwd = (room - TITLE_MIN_WIDTH as isize).max(CWD_MIN_WIDTH as isize) as usize;
        w_cwd = w_cwd.min(avail_cwd);
        if (cols as isize - overhead as isize - (TURNS_WIDTH + 2) as isize - w_cwd as isize)
            < TITLE_MIN_WIDTH as isize
        {
            show_turns = false;
            let room_no_turns = cols as isize - overhead as isize - TITLE_MIN_WIDTH as isize;
            w_cwd = w_cwd.min(room_no_turns.max(CWD_MIN_WIDTH as isize) as usize);
        }
    }

    let mut w_title = 0usize;
    let mut w_why = 0usize;
    if inline_why {
        let fixed = MARK_WIDTH + w_num + w_tool + w_when + w_id + w_cwd + 10;
        let spare = (cols as isize - fixed as isize).max(0) as usize;
        if spare >= TITLE_MIN_WIDTH + WHY_MIN_WIDTH + 2 {
            w_title =
                (((spare as f64) * 0.45) as usize).clamp(TITLE_MIN_WIDTH, TITLE_WITH_WHY_MAX_WIDTH);
            w_why = spare
                .saturating_sub(w_title)
                .saturating_sub(2)
                .clamp(WHY_MIN_WIDTH, WHY_MAX_WIDTH);
        } else {
            w_why = (spare / 2).max(1);
            w_title = spare.saturating_sub(w_why).saturating_sub(2).max(1);
        }
    }

    let mut header = format!(
        "{:>mark_w$}{:>num_w$}  {:<tool_w$}  {:<when_w$}  {:<id_w$}  {:<cwd_w$}  ",
        "",
        "#",
        "TOOL",
        "WHEN",
        "ID",
        "CWD",
        mark_w = MARK_WIDTH,
        num_w = w_num,
        tool_w = w_tool,
        when_w = w_when,
        id_w = w_id,
        cwd_w = w_cwd,
    );
    if show_turns {
        header.push_str(&format!("{:>TURNS_WIDTH$}  ", "TURNS"));
    }
    header.push_str("TITLE");
    if inline_why {
        let pad_len = w_title.saturating_sub(2 + opts.notes_label.len());
        header.push_str(&" ".repeat(pad_len));
        header.push_str("  ");
        header.push_str(opts.notes_label);
    }
    writeln!(out, "{}", color.paint(&header, &[BOLD]))?;

    if !topics.is_empty() {
        let positions: HashMap<&str, usize> = rows
            .iter()
            .enumerate()
            .map(|(idx, r)| (r.full_id.as_str(), opts.start + idx))
            .collect();
        let mut ranked: Vec<(usize, Vec<&ResolvedRow>)> = topics.into_iter().collect();
        ranked.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));

        let sources = opts.sources.expect("topics only populated with sources");
        for (_, members) in ranked.iter().take(TOPIC_SUMMARY_MAX) {
            let turns: usize = members
                .iter()
                .filter_map(|m| sources.get(&m.full_id))
                .filter_map(|rec| session_turns(opts.paths, rec))
                .sum();
            let name = without_inherited_mark(&members[0].title);
            let newest_pos = positions
                .get(members[0].full_id.as_str())
                .copied()
                .unwrap_or(0);
            let line = format!(
                "{topic_mark} {} {} continue {} -- {turns} {}, newest row #{newest_pos}",
                members.len(),
                plural_word(members.len(), "session", "sessions"),
                py_repr(name),
                plural_word(turns, "turn", "turns")
            );
            writeln!(out, "{}", color.paint(&clip(&line, cols), &[DIM]))?;
        }
        let hidden = ranked.len().saturating_sub(TOPIC_SUMMARY_MAX);
        if hidden > 0 {
            let line = format!("{topic_mark} ... and {hidden} more topics");
            writeln!(out, "{}", color.paint(&clip(&line, cols), &[DIM]))?;
        }
    }

    let indent = " ".repeat(w_num + 2);
    let last_room = cols
        .saturating_sub(indent.len() + display_width(last_prefix) + 1)
        .max(10);

    for (idx, row) in rows.iter().enumerate() {
        let n = opts.start + idx;
        let mine = marks[idx];
        let cwd_disp = clip_tail(&row.cwd, w_cwd);
        let mut line = if mine {
            format!("{} ", color.paint(marker, &[BOLD]))
        } else {
            " ".repeat(MARK_WIDTH)
        };
        line.push_str(&format!("{n:>w_num$}  "));
        line.push_str(&color.paint(&pad(&row.tool, w_tool), &[color.tool_color(&row.tool)]));
        line.push_str("  ");
        line.push_str(&color.paint(&pad(&row.when, w_when), &[DIM]));
        line.push_str("  ");
        line.push_str(&color.paint(&pad(&row.short_id, w_id), &[DIM]));
        line.push_str("  ");
        if mine {
            line.push_str(&color.paint(&pad(&cwd_disp, w_cwd), &[BOLD]));
        } else {
            line.push_str(&pad(&cwd_disp, w_cwd));
        }
        line.push_str("  ");

        if show_turns {
            let turns = opts
                .sources
                .and_then(|s| s.get(&row.full_id))
                .and_then(|rec| session_turns(opts.paths, rec));
            let shown = match turns {
                Some(t) => t.to_string(),
                None => "?".to_string(),
            };
            line.push_str(&color.paint(&format!("{shown:>TURNS_WIDTH$}"), &[DIM]));
            line.push_str("  ");
        }

        let members = folded_map.and_then(|m| m.get(&row.full_id));
        let mut title = if members.is_some() {
            without_inherited_mark(&row.title).to_string()
        } else {
            row.title.clone()
        };

        let noted_id = if vault_idx.noted.contains_key(&row.full_id) {
            row.full_id.as_str()
        } else if let Some(mems) = members {
            mems.iter()
                .find(|m| vault_idx.noted.contains_key(&m.full_id))
                .map(|m| m.full_id.as_str())
                .unwrap_or(row.full_id.as_str())
        } else {
            row.full_id.as_str()
        };

        let topic_got = members.and_then(|mems| {
            let ids: Vec<&str> = mems.iter().map(|m| m.full_id.as_str()).collect();
            topic_note_for(&vault_idx.topic_noted, &ids)
        });

        if let Some(tg) = topic_got {
            let src_recs: Vec<&LightRecord> = members
                .into_iter()
                .flatten()
                .filter_map(|m| opts.sources.and_then(|s| s.get(&m.full_id)))
                .collect();
            let stale = topic_note_is_stale(&src_recs, tg);
            let badge = if stale {
                format!("{noted_mark}+")
            } else {
                noted_mark.to_string()
            };
            let code = if stale { YELLOW } else { DIM };
            title.push(' ');
            title.push_str(&color.paint(&badge, &[code]));
        } else if let Some(&noted_at) = vault_idx.noted.get(noted_id) {
            let src = opts.sources.and_then(|s| s.get(noted_id));
            let stale = is_stale(src, noted_at);
            let badge = if stale {
                format!("{noted_mark}+")
            } else {
                noted_mark.to_string()
            };
            let code = if stale { YELLOW } else { DIM };
            title.push(' ');
            title.push_str(&color.paint(&badge, &[code]));
        }

        if vault_idx.wiki.contains_key(&row.full_id) {
            title.push(' ');
            title.push_str(&color.paint(wiki_mark, &[DIM]));
        }

        if let Some(mems) = members {
            let total: usize = mems
                .iter()
                .filter_map(|m| opts.sources.and_then(|s| s.get(&m.full_id)))
                .filter_map(|rec| session_turns(opts.paths, rec))
                .sum();
            let oldest_when = mems.last().map(|m| m.when.as_str()).unwrap_or("");
            let span = if !oldest_when.is_empty() {
                format!(" · since {oldest_when}")
            } else {
                String::new()
            };
            let suffix = format!(
                "{topic_mark} {} · {total} {}{span}",
                mems.len(),
                plural_word(total, "turn", "turns")
            );
            title.push(' ');
            title.push_str(&color.paint(&suffix, &[DIM]));
        } else if let Some(&tsize) = topic_size.get(&row.full_id) {
            let suffix = format!("{topic_mark} {tsize}");
            title.push(' ');
            title.push_str(&color.paint(&suffix, &[DIM]));
        }

        if inline_why {
            let why_text = opts
                .notes
                .and_then(|n| n.get(&(row.tool.clone(), row.full_id.clone())))
                .map(String::as_str)
                .unwrap_or("");
            let clipped_title = pad(&clip(&title, w_title), w_title);
            let clipped_why = clip(why_text, w_why);
            line.push_str(&clipped_title);
            line.push_str("  ");
            line.push_str(&clipped_why);
        } else {
            line.push_str(&title);
        }
        writeln!(out, "{}", line.trim_end())?;

        if show_last {
            if let Some(rec) = opts.sources.and_then(|s| s.get(&row.full_id)) {
                if let Some(last) = session_last_message(opts.paths, rec) {
                    if !same_saying(&last, &title) {
                        let preview_line =
                            format!("{indent}{last_prefix} {}", clip(&last, last_room));
                        writeln!(out, "{}", color.paint(&preview_line, &[DIM]))?;
                    }
                }
            }
        }

        if opts.full_notes {
            if let Some(why) = opts
                .notes
                .and_then(|n| n.get(&(row.tool.clone(), row.full_id.clone())))
            {
                writeln!(out, "{indent}why: {why}")?;
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn width_and_clip_cjk() {
        assert_eq!(display_width("中文abc"), 7);
        assert_eq!(clip("中文测试字符串", 7), "中文测…");
        assert_eq!(
            clip_tail("/home/hunt/work/crossweave", 14),
            "…rk/crossweave"
        );
        assert!(same_saying("fix bug", "fix bug in parser"));
    }

    #[test]
    fn py_repr_quotes() {
        assert_eq!(py_repr("hello"), "'hello'");
        assert_eq!(py_repr("it's"), "\"it's\"");
        assert_eq!(py_repr("a'b\"c"), "'a\\'b\"c'");
    }
}

use super::{generated_body, now_epoch_secs, write_atomic};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use std::{collections::BTreeSet, error::Error, fs, path::Path, sync::LazyLock};

const DB: &str = ".cw-history.sqlite3";
type Result<T> = std::result::Result<T, Box<dyn Error>>;

fn snapshot(text: &str) -> String {
    static LINK: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\[\[([^\]|\n]+)\|N[0-9]+\]\]").unwrap());
    LINK.replace_all(&generated_body(text), "[[$1]]")
        .into_owned()
}

// Serialize CrossWeave writers only during publication, never during the judge call.
pub(super) fn publish(
    vault: &Path,
    project: &str,
    path: &Path,
    original: Option<&str>,
    text: &str,
) -> Result<()> {
    let mut db = Connection::open(vault.join(DB))?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS versions (
        id INTEGER PRIMARY KEY, project TEXT NOT NULL, saved REAL NOT NULL, body TEXT NOT NULL
    );
    CREATE INDEX IF NOT EXISTS by_project ON versions(project, id);",
    )?;
    let mut last: Option<String> = tx
        .query_row(
            "SELECT body FROM versions WHERE project=?1 ORDER BY id DESC LIMIT 1",
            [project],
            |row| row.get(0),
        )
        .optional()?;
    let saved = now_epoch_secs();
    for page in original.into_iter().chain([text]) {
        let body = snapshot(page);
        if !body.is_empty() && last.as_ref() != Some(&body) {
            tx.execute(
                "INSERT INTO versions(project,saved,body) VALUES (?1,?2,?3)",
                params![project, saved, body],
            )?;
            last = Some(body);
        }
    }
    let unchanged = match fs::read_to_string(path) {
        Ok(current) => original == Some(&current),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => original.is_none(),
        Err(e) => return Err(e.into()),
    };
    if !unchanged {
        return Err("page changed during generation, retry".into());
    }
    write_atomic(path, text)?;
    tx.commit()
        .map_err(|e| format!("page written but history commit failed: {e}"))?;
    super::knowledge::refresh(vault);
    Ok(())
}

fn facts(body: &str) -> BTreeSet<(&str, &str)> {
    let mut section = "";
    let mut items = BTreeSet::new();
    for line in body.lines().map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(title) = line.strip_prefix("## ") {
            section = title;
        } else {
            items.insert((section, line.strip_prefix("- ").unwrap_or(line)));
        }
    }
    items
}

pub(super) fn diff(vault: &Path, project: &str, since: Option<f64>) -> Result<bool> {
    let path = vault.join(DB);
    if !path.try_exists()? {
        return Ok(false);
    }
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut query =
        db.prepare("SELECT id,saved,body FROM versions WHERE project=?1 ORDER BY id DESC LIMIT 1")?;
    let mut rows = query.query([project])?;
    let Some(latest) = rows.next()? else {
        return Ok(false);
    };
    let id: i64 = latest.get(0)?;
    let saved: f64 = latest.get(1)?;
    if since.is_some_and(|start| saved < start) {
        return Ok(false);
    }
    let new: String = latest.get(2)?;
    // Fall back to the oldest available snapshot when tracking started inside the window.
    let base = db
        .query_row(
            "SELECT id,body FROM versions WHERE id=COALESCE(
            (SELECT max(id) FROM versions WHERE project=?1 AND id<?2 AND (?3 IS NULL OR saved<?3)),
            (SELECT min(id) FROM versions WHERE project=?1 AND id<?2))",
            params![project, id, since],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
        )
        .optional()?;
    let Some((old_id, old)) = base else {
        return Ok(false);
    };
    let before = facts(&old);
    let after = facts(&new);
    if before == after {
        return Ok(false);
    }
    println!("{project} (#{old_id} → #{id})");
    print_changes(&before, &after);
    Ok(true)
}

pub(super) fn print_changes<S: AsRef<str> + Ord>(
    before: &BTreeSet<(S, S)>,
    after: &BTreeSet<(S, S)>,
) {
    for (heading, item) in before.difference(after) {
        println!("- [{}] {}", heading.as_ref(), item.as_ref());
    }
    for (heading, item) in after.difference(before) {
        println!("+ [{}] {}", heading.as_ref(), item.as_ref());
    }
}

pub(super) fn list(vault: &Path, project: &str, since: Option<f64>) -> Result<bool> {
    let path = vault.join(DB);
    if !path.try_exists()? {
        return Ok(false);
    }
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut query = db.prepare(
        "SELECT id,saved,substr(body,1,240) FROM versions
        WHERE project=?1 AND (?2 IS NULL OR saved>=?2) ORDER BY id DESC",
    )?;
    let mut rows = query.query(params![project, since])?;
    let mut found = false;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let date = super::local_cal_from_epoch(row.get(1)?)
            .map(|cal| cw_core::common::format_local_space_hms(&cal))
            .unwrap_or_default();
        let body: String = row.get(2)?;
        let preview = body
            .lines()
            .find(|s| !s.trim().is_empty() && !s.starts_with('#'))
            .unwrap_or("");
        println!("{project} #{id}  {date}  {preview}");
        found = true;
    }
    Ok(found)
}

// Historical snapshots keep stable note names but no display numbers or manual text.
fn restore_page(
    folder: &Path,
    project: &str,
    version: i64,
    body: &str,
    current: &str,
) -> Result<String> {
    use super::{project_notes, project_topic_notes, render_project, OWN_MARKER};
    use std::collections::{HashMap, HashSet};
    let (head, tail) = current
        .split_once(OWN_MARKER)
        .ok_or("missing manual section marker")?;
    if !head.starts_with("---\n")
        || !head.contains("\nkind: cw-project\n")
        || tail.contains(OWN_MARKER)
    {
        return Err("invalid project page".into());
    }
    let notes: HashMap<_, _> = project_notes(folder)
        .into_iter()
        .chain(project_topic_notes(folder))
        .map(|(stem, meta, _)| (stem, meta))
        .collect();
    let links = regex::Regex::new(r"\[\[([^\[\]|\n]+)\]\]")?;
    let mut cited = Vec::new();
    // Keep the current processing watermark so upkeep won't immediately replay
    // notes already handled before the rollback.
    let mut read = head
        .lines()
        .find_map(|line| line.strip_prefix("read: "))
        .map(serde_json::from_str::<Vec<String>>)
        .transpose()?
        .unwrap_or_default();
    read.retain(|stem| notes.contains_key(stem));
    let mut numbers = HashMap::new();
    for cap in links.captures_iter(body) {
        let stem = &cap[1];
        if numbers.contains_key(stem) {
            continue;
        }
        let meta = notes
            .get(stem)
            .ok_or_else(|| format!("cannot resolve note [[{stem}]]"))?;
        let n = cited.len() + 1;
        numbers.insert(stem.to_owned(), n);
        if !read.iter().any(|s| s == stem) {
            read.push(stem.to_owned());
        }
        cited.push((n, stem.to_owned(), meta.clone()));
    }
    if !super::extract_bracket_citations(body, 'N').is_empty() {
        return Err("unresolved numeric citations in snapshot".into());
    }
    let numbered = links.replace_all(body, |caps: &regex::Captures<'_>| {
        format!("[N{}]", numbers[&caps[1]])
    });
    super::project_merge::validate(None, &numbered, cited.len(), &HashSet::new())?;
    let linked = links.replace_all(body, |caps: &regex::Captures<'_>| {
        format!("[[{}|N{}]]", &caps[1], numbers[&caps[1]])
    });
    let page = render_project(
        project,
        &linked,
        &cited,
        Some(""),
        &format!("rollback #{version}"),
        &read,
    );
    let (generated, _) = page
        .split_once(OWN_MARKER)
        .ok_or("missing generated boundary")?;
    let restored = format!("{generated}{OWN_MARKER}{tail}");
    if snapshot(&restored) != body {
        return Err("snapshot cannot be restored exactly".into());
    }
    Ok(restored)
}

pub(super) fn rollback(
    vault: &Path,
    project: &str,
    version: i64,
    yes: bool,
    dry_run: bool,
) -> Result<bool> {
    let db = Connection::open_with_flags(vault.join(DB), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let target: String = db
        .query_row(
            "SELECT body FROM versions WHERE project=?1 AND id=?2",
            params![project, version],
            |row| row.get(0),
        )
        .optional()?
        .ok_or_else(|| format!("version #{version} not found for {project}"))?;
    let path = super::project_page_path(vault, project);
    let original = fs::read_to_string(&path)?;
    let current = snapshot(&original);
    if current == target {
        println!("{project} already matches #{version}");
        return Ok(true);
    }
    if current.is_empty() {
        return Err("cannot back up empty project knowledge".into());
    }
    println!("{project} → #{version}");
    print_changes(&facts(&current), &facts(&target));
    let folder = vault.join(project);
    let text = restore_page(&folder, project, version, &target, &original)?;
    if dry_run {
        return Ok(true);
    }
    if !yes && !super::confirm_prompt("Restore generated knowledge and retain manual notes? [y/N] ")
    {
        return Err("rollback cancelled (use -y to confirm)".into());
    }
    publish(vault, project, &path, Some(&original), &text)?;
    let _ = super::write_note_index(&folder);
    super::append_log(
        vault,
        "project",
        project,
        &format!("restored version #{version}"),
    );
    println!("Restored {project} from #{version}");
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_ignores_numbering_metadata_and_manual_notes() {
        let page = |n| {
            format!(
                "---\nbuilt: {n}\n---\n# board\n## State\n- Done [[笔记|N{n}]]\n{}\nprivate {n}",
                super::super::OWN_MARKER
            )
        };
        assert_eq!(snapshot(&page(1)), "## State\n- Done [[笔记]]");
        assert_eq!(snapshot(&page(1)), snapshot(&page(2)));
    }
}

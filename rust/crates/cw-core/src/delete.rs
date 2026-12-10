use std::env;
use std::fs;
use std::io::{self, BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use rusqlite::{params, types::ValueRef, Connection, OpenFlags};
use serde_json::{json, Map, Value};

use crate::cache::read_list_cache;
use crate::common::{find_uuid, StorePaths};
use crate::model::LightRecord;
use crate::stores::{agy, codex, find_record};

static DELETE_SEQ: AtomicU64 = AtomicU64::new(0);

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as usize;
        let b1 = chunk.get(1).copied().unwrap_or(0) as usize;
        let b2 = chunk.get(2).copied().unwrap_or(0) as usize;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[(n >> 18) & 0x3f] as char);
        out.push(TABLE[(n >> 12) & 0x3f] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) & 0x3f] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n & 0x3f] as char
        } else {
            '='
        });
    }
    out
}

fn sqlite_val_to_json(val: ValueRef<'_>, encode_blob_b64: bool) -> Value {
    match val {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => Value::from(i),
        ValueRef::Real(f) => Value::from(f),
        ValueRef::Text(s) => Value::String(String::from_utf8_lossy(s).into_owned()),
        ValueRef::Blob(b) => {
            if encode_blob_b64 {
                Value::String(base64_encode(b))
            } else {
                Value::String(String::from_utf8_lossy(b).into_owned())
            }
        }
    }
}

fn agy_dirs(paths: &StorePaths, extra_home: Option<&str>) -> [PathBuf; 3] {
    if let Some(eh) = extra_home {
        let base = Path::new(eh).join(".gemini");
        [
            base.join("antigravity"),
            base.join("antigravity-cli"),
            base.join("antigravity-acp"),
        ]
    } else {
        [
            paths.agy_dir.clone(),
            paths.agy_cli_dir.clone(),
            paths.agy_acp_dir.clone(),
        ]
    }
}

fn agy_dbs(paths: &StorePaths, extra_home: Option<&str>) -> Vec<PathBuf> {
    if let Some(eh) = extra_home {
        agy_dirs(paths, Some(eh))
            .into_iter()
            .map(|d| d.join("conversation_summaries.db"))
            .collect()
    } else {
        vec![
            paths.agy_dir.join("conversation_summaries.db"),
            paths.agy_cli_dir.join("conversation_summaries.db"),
        ]
    }
}

fn opencode_db(paths: &StorePaths, extra_home: Option<&str>) -> PathBuf {
    if let Some(eh) = extra_home {
        Path::new(eh)
            .join(".local")
            .join("share")
            .join("opencode")
            .join("opencode.db")
    } else {
        paths.opencode_db.clone()
    }
}

fn zcode_db(paths: &StorePaths, extra_home: Option<&str>) -> PathBuf {
    if let Some(eh) = extra_home {
        Path::new(eh)
            .join(".zcode")
            .join("cli")
            .join("db")
            .join("db.sqlite")
    } else {
        paths.zcode_db.clone()
    }
}

fn target_paths(paths: &StorePaths, record: &LightRecord) -> Vec<PathBuf> {
    let tool = record.tool.as_str();
    let extra_home = record.extra_home.as_deref();
    match tool {
        "codex" => {
            let codex_home = extra_home
                .map(|eh| Path::new(eh).join(".codex"))
                .unwrap_or_else(|| paths.codex_home.clone());
            codex::rollout_files(&codex_home)
                .into_iter()
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .and_then(find_uuid)
                        .is_some_and(|u| u == record.id)
                })
                .collect()
        }
        "kimi" => record.dir.clone().into_iter().collect(),
        "kiro" | "claude" | "step" | "pi" => record.path.clone().into_iter().collect(),
        "agy" => {
            let sid = &record.id;
            let mut out = Vec::new();
            for base in agy_dirs(paths, extra_home) {
                for cand in [
                    base.join("brain").join(sid),
                    base.join("annotations").join(format!("{sid}.pbtxt")),
                    base.join("conversations").join(format!("{sid}.meta")),
                    base.join("conversations").join(format!("{sid}.db")),
                    base.join("conversations").join(format!("{sid}.db-wal")),
                    base.join("conversations").join(format!("{sid}.db-shm")),
                ] {
                    if cand.exists() {
                        out.push(cand);
                    }
                }
            }
            out
        }
        _ => Vec::new(),
    }
}

fn open_ro(db: &Path) -> Option<Connection> {
    if !db.is_file() {
        return None;
    }
    Connection::open_with_flags(
        db,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()
}

fn open_rw(db: &Path) -> Result<Connection, String> {
    let con = Connection::open(db).map_err(|e| e.to_string())?;
    let _ = con.busy_timeout(Duration::from_secs(10));
    Ok(con)
}

fn agy_backup_row(paths: &StorePaths, sid: &str, extra_home: Option<&str>) -> Option<Value> {
    for db in agy_dbs(paths, extra_home) {
        let Some(con) = open_ro(&db) else {
            continue;
        };
        let Ok(mut stmt) =
            con.prepare("SELECT * FROM conversation_summaries WHERE conversation_id = ?")
        else {
            continue;
        };
        let cols: Vec<String> = stmt
            .column_names()
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        let Ok(mut rows) = stmt.query(params![sid]) else {
            continue;
        };
        if let Ok(Some(row)) = rows.next() {
            let mut obj = Map::new();
            for (idx, col) in cols.into_iter().enumerate() {
                if let Ok(vr) = row.get_ref(idx) {
                    obj.insert(col, sqlite_val_to_json(vr, true));
                }
            }
            return Some(Value::Object(obj));
        }
    }
    None
}

fn agy_delete_db(paths: &StorePaths, sid: &str, extra_home: Option<&str>) -> Result<(), String> {
    for db in agy_dbs(paths, extra_home) {
        if !db.is_file() {
            continue;
        }
        let mut con = open_rw(&db)?;
        let tx = con.transaction().map_err(|e| e.to_string())?;
        tx.execute(
            "DELETE FROM conversation_summaries WHERE conversation_id = ?",
            params![sid],
        )
        .map_err(|e| e.to_string())?;
        for table in ["conversations_fts", "conversation_parents"] {
            let _ = tx.execute(
                &format!("DELETE FROM {table} WHERE conversation_id = ?"),
                params![sid],
            );
        }
        tx.commit().map_err(|e| e.to_string())?;
    }
    if extra_home.is_none() {
        agy::clear_custom_title(paths, sid);
    }
    Ok(())
}

fn opencode_backup_rows(paths: &StorePaths, sid: &str, extra_home: Option<&str>) -> Option<Value> {
    let db = opencode_db(paths, extra_home);
    let con = open_ro(&db)?;
    let mut stmt = con.prepare("SELECT * FROM session_v2 WHERE id = ?").ok()?;
    let cols: Vec<String> = stmt
        .column_names()
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    let mut rows = stmt.query(params![sid]).ok()?;
    let row = rows.next().ok()??;
    let mut session_obj = Map::new();
    for (idx, col) in cols.into_iter().enumerate() {
        if let Ok(vr) = row.get_ref(idx) {
            session_obj.insert(col, sqlite_val_to_json(vr, false));
        }
    }

    let mut mstmt = con
        .prepare("SELECT * FROM session_message WHERE session_id = ? ORDER BY seq")
        .ok()?;
    let mcols: Vec<String> = mstmt
        .column_names()
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    let mut mrows = mstmt.query(params![sid]).ok()?;
    let mut messages = Vec::new();
    while let Ok(Some(mr)) = mrows.next() {
        let mut mobj = Map::new();
        for (idx, col) in mcols.iter().enumerate() {
            if let Ok(vr) = mr.get_ref(idx) {
                mobj.insert(col.clone(), sqlite_val_to_json(vr, false));
            }
        }
        messages.push(Value::Object(mobj));
    }

    Some(json!({
        "session": Value::Object(session_obj),
        "messages": messages,
    }))
}

fn opencode_delete_db(
    paths: &StorePaths,
    sid: &str,
    extra_home: Option<&str>,
) -> Result<(), String> {
    let db = opencode_db(paths, extra_home);
    if !db.is_file() {
        return Ok(());
    }
    let mut con = open_rw(&db)?;
    let tx = con.transaction().map_err(|e| e.to_string())?;
    tx.execute(
        "DELETE FROM session_message WHERE session_id = ?",
        params![sid],
    )
    .map_err(|e| e.to_string())?;
    tx.execute("DELETE FROM session_v2 WHERE id = ?", params![sid])
        .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(())
}

fn zcode_backup_rows(paths: &StorePaths, sid: &str, extra_home: Option<&str>) -> Option<Value> {
    let db = zcode_db(paths, extra_home);
    let con = open_ro(&db)?;
    let mut stmt = con.prepare("SELECT * FROM session WHERE id = ?").ok()?;
    let cols: Vec<String> = stmt
        .column_names()
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    let mut rows = stmt.query(params![sid]).ok()?;
    let row = rows.next().ok()??;
    let mut session_obj = Map::new();
    for (idx, col) in cols.into_iter().enumerate() {
        if let Ok(vr) = row.get_ref(idx) {
            session_obj.insert(col, sqlite_val_to_json(vr, false));
        }
    }

    let mut mstmt = con
        .prepare("SELECT * FROM message WHERE session_id = ? ORDER BY sequence")
        .ok()?;
    let mcols: Vec<String> = mstmt
        .column_names()
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    let mut mrows = mstmt.query(params![sid]).ok()?;
    let mut messages = Vec::new();
    while let Ok(Some(mr)) = mrows.next() {
        let mut mobj = Map::new();
        for (idx, col) in mcols.iter().enumerate() {
            if let Ok(vr) = mr.get_ref(idx) {
                mobj.insert(col.clone(), sqlite_val_to_json(vr, false));
            }
        }
        messages.push(Value::Object(mobj));
    }

    let mut pstmt = con
        .prepare(
            "SELECT * FROM part WHERE message_id IN (SELECT id FROM message WHERE session_id = ?) ORDER BY sequence",
        )
        .ok()?;
    let pcols: Vec<String> = pstmt
        .column_names()
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    let mut prows = pstmt.query(params![sid]).ok()?;
    let mut parts = Vec::new();
    while let Ok(Some(pr)) = prows.next() {
        let mut pobj = Map::new();
        for (idx, col) in pcols.iter().enumerate() {
            if let Ok(vr) = pr.get_ref(idx) {
                pobj.insert(col.clone(), sqlite_val_to_json(vr, false));
            }
        }
        parts.push(Value::Object(pobj));
    }

    Some(json!({
        "session": Value::Object(session_obj),
        "messages": messages,
        "parts": parts,
    }))
}

fn zcode_delete_db(paths: &StorePaths, sid: &str, extra_home: Option<&str>) -> Result<(), String> {
    let db = zcode_db(paths, extra_home);
    if !db.is_file() {
        return Ok(());
    }
    let mut con = open_rw(&db)?;
    let tx = con.transaction().map_err(|e| e.to_string())?;
    tx.execute(
        "DELETE FROM part WHERE message_id IN (SELECT id FROM message WHERE session_id = ?)",
        params![sid],
    )
    .map_err(|e| e.to_string())?;
    tx.execute("DELETE FROM message WHERE session_id = ?", params![sid])
        .map_err(|e| e.to_string())?;
    tx.execute("DELETE FROM session WHERE id = ?", params![sid])
        .map_err(|e| e.to_string())?;
    tx.commit().map_err(|e| e.to_string())?;
    Ok(())
}

fn copy_dir_all(src: &Path, dst: &Path) -> io::Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let sp = entry.path();
        let dp = dst.join(entry.file_name());
        let meta = fs::symlink_metadata(&sp)?;
        if meta.is_dir() {
            copy_dir_all(&sp, &dp)?;
        } else {
            fs::copy(&sp, &dp)?;
        }
    }
    Ok(())
}

fn move_path(src: &Path, dst: &Path) -> io::Result<()> {
    if let Err(err) = fs::rename(src, dst) {
        if err.kind() == io::ErrorKind::CrossesDevices || err.raw_os_error() == Some(18) {
            let meta = fs::symlink_metadata(src)?;
            if meta.is_dir() {
                copy_dir_all(src, dst)?;
                fs::remove_dir_all(src)?;
            } else {
                fs::copy(src, dst)?;
                fs::remove_file(src)?;
            }
            return Ok(());
        }
        return Err(err);
    }
    Ok(())
}

fn create_backup_dir(root: &Path, tool: &str) -> io::Result<PathBuf> {
    fs::create_dir_all(root)?;
    for _ in 0..64 {
        let seq = DELETE_SEQ.fetch_add(1, Ordering::Relaxed);
        let candidate = root.join(format!("{tool}-{}_{}", std::process::id(), seq));
        match fs::create_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not create unique backup directory",
    ))
}

fn abs_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else if let Ok(cwd) = env::current_dir() {
        cwd.join(path)
    } else {
        path.to_path_buf()
    }
}

pub fn delete_record(paths: &StorePaths, record: &LightRecord) -> Result<PathBuf, String> {
    let tool = record.tool.as_str();
    let sid = &record.id;
    let extra_home = record.extra_home.as_deref();
    let files = target_paths(paths, record);

    if files.is_empty() && !matches!(tool, "agy" | "opencode" | "zcode") {
        return Err(format!("{tool} deletion is not supported"));
    }

    let backup = create_backup_dir(&paths.deleted_dir, tool).map_err(|e| e.to_string())?;
    let mut manifest = json!({
        "tool": tool,
        "id": sid,
        "files": [],
    });
    if let Some(eh) = extra_home {
        manifest["extra_home"] = Value::String(eh.to_string());
    }
    match tool {
        "agy" => {
            if let Some(row) = agy_backup_row(paths, sid, extra_home) {
                manifest["db_row"] = row;
            }
        }
        "opencode" => {
            if let Some(rows) = opencode_backup_rows(paths, sid, extra_home) {
                manifest["db_rows"] = rows;
            }
        }
        "zcode" => {
            if let Some(rows) = zcode_backup_rows(paths, sid, extra_home) {
                manifest["db_rows"] = rows;
            }
        }
        _ => {}
    }

    let mut file_items: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(files.len());
    let mut file_json = Vec::with_capacity(files.len());
    for (i, path) in files.iter().enumerate() {
        let orig = abs_path(path);
        let target = backup.join(i.to_string());
        file_json.push(json!({
            "original": orig.to_string_lossy(),
            "backup": target.to_string_lossy(),
        }));
        file_items.push((orig, target));
    }
    manifest["files"] = Value::Array(file_json);

    let manifest_bytes = serde_json::to_vec_pretty(&manifest).map_err(|e| e.to_string())?;
    fs::write(backup.join("manifest.json"), manifest_bytes).map_err(|e| e.to_string())?;

    let mut moved: Vec<(PathBuf, PathBuf)> = Vec::new();
    let op_res: Result<(), String> = (|| {
        for (orig, target) in &file_items {
            move_path(orig, target).map_err(|e| e.to_string())?;
            moved.push((orig.clone(), target.clone()));
        }
        match tool {
            "agy" => agy_delete_db(paths, sid, extra_home)?,
            "opencode" => opencode_delete_db(paths, sid, extra_home)?,
            "zcode" => zcode_delete_db(paths, sid, extra_home)?,
            _ => {}
        }
        Ok(())
    })();

    if let Err(err) = op_res {
        for (orig, target) in moved.into_iter().rev() {
            if let Err(restore_err) = move_path(&target, &orig) {
                eprintln!("cw delete: restore failed: {restore_err}");
            }
        }
        return Err(err);
    }

    Ok(backup)
}

pub fn cmd_delete(paths: &StorePaths, argv: &[String]) -> i32 {
    if argv == ["-h"] || argv == ["--help"] {
        println!(
            "Usage: cw delete <N> [-y]  (or cw <N> delete [-y])\n\
             Remove local session files, keeping a backup. -y skips confirmation."
        );
        return 0;
    }

    let mut yes = false;
    let mut positional = Vec::new();
    for a in argv {
        if a == "-y" || a == "--yes" {
            yes = true;
        } else {
            positional.push(a.as_str());
        }
    }

    if positional.len() != 1
        || positional[0].is_empty()
        || !positional[0].bytes().all(|b| b.is_ascii_digit())
    {
        eprintln!("Usage: cw delete <N> [-y]");
        return 2;
    }

    let cache = read_list_cache(&paths.list_cache_file);
    let n: usize = match positional[0].parse() {
        Ok(v) if v >= 1 && v <= cache.len() => v,
        _ => {
            eprintln!("cw delete: row unavailable -- run `cw` to refresh the list");
            return 1;
        }
    };

    let entry = &cache[n - 1];
    if let Some(ref machine) = entry.machine {
        eprintln!("cw delete: row lives on {machine} -- delete it there");
        return 1;
    }

    let lookup_paths = paths.with_extra_home(entry.extra_home.as_deref());
    let Some(record) = find_record(&lookup_paths, &entry.tool, &entry.id) else {
        eprintln!("cw delete: session no longer exists -- run `cw` to refresh");
        return 1;
    };

    if entry.tool == "mcode" {
        // Why a mcode row is never deleted: the store is the runtime own
        // state, and cw only reads it.
        eprintln!(
            "cw delete: mcode sessions belong to the MiniMax Code runtime and cw only reads that store -- delete the session from the app or the CLI instead"
        );
        return 1;
    }

    let extra_home = record.extra_home.as_deref();
    let files = target_paths(&lookup_paths, &record);
    if files.is_empty() && !matches!(entry.tool.as_str(), "agy" | "opencode" | "zcode") {
        eprintln!("cw delete: {} deletion is not supported", entry.tool);
        return 1;
    }

    let where_str = match extra_home {
        Some(eh) => format!(" (in {eh})"),
        None => String::new(),
    };
    println!("Delete [{}] {}{}?", entry.tool, entry.id, where_str);

    if !yes {
        if !io::stdin().is_terminal() {
            eprintln!("cw delete: not a terminal -- pass -y to delete");
            return 1;
        }
        print!("Remove session files and keep a backup? [y/N] ");
        let _ = io::stdout().flush();
        let mut answer = String::new();
        match io::stdin().lock().read_line(&mut answer) {
            Ok(0) => {
                println!("\nNothing deleted.");
                return 0;
            }
            Err(_) => {
                println!("\nNothing deleted.");
                return 0;
            }
            Ok(_) => {}
        }
        let ans = answer.trim().to_ascii_lowercase();
        if ans != "y" && ans != "yes" {
            println!("Nothing deleted.");
            return 0;
        }
    }

    match delete_record(&lookup_paths, &record) {
        Ok(backup) => {
            println!("Deleted session files. Backup: {}", backup.display());
            0
        }
        Err(err) => {
            eprintln!("cw delete: {err}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::write_list_cache;
    use crate::model::ListCacheEntry;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn delete_moves_file_and_writes_manifest() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("cw_del_test_{nanos}"));
        let paths = StorePaths::for_home(&tmp);
        let proj = paths.claude_projects.join("proj");
        fs::create_dir_all(&proj).unwrap();
        let sid = "11111111-1111-4111-8111-111111111111";
        let f = proj.join(format!("{sid}.jsonl"));
        fs::write(
            &f,
            "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"hi\"}}\n",
        )
        .unwrap();

        write_list_cache(
            &paths.list_cache_file,
            &[ListCacheEntry {
                tool: "claude".into(),
                id: sid.into(),
                when: Some("now".into()),
                cwd: None,
                title: None,
                extra_home: None,
                topic_members: None,
                machine: None,
                ssh: None,
            }],
        );

        assert_eq!(cmd_delete(&paths, &["1".into(), "-y".into()]), 0);
        assert!(!f.exists());

        let _ = fs::remove_dir_all(&tmp);
    }
}

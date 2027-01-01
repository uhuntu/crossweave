//! One local worker per vault. SQLite transactions never span a judge call.
//! Persist fact keys, not the user's prompts. Re-read live evidence before retrying.
use super::{classify, collect, commit, hash, load, Cache, Fact, Result, DIR, JUDGES};
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::path::Path;
use std::time::Duration;

const DB: &str = "queue.sqlite3";
const BATCH: usize = 32;

fn open(vault: &Path) -> Result<Connection> {
    let root = vault.join(DIR);
    fs::create_dir_all(&root)?;
    let db = Connection::open(root.join(DB))?;
    db.busy_timeout(Duration::from_secs(5))?;
    db.execute_batch(
        "PRAGMA foreign_keys = ON;
        CREATE TABLE IF NOT EXISTS jobs (
            id INTEGER PRIMARY KEY, fingerprint TEXT NOT NULL, project TEXT, judge TEXT,
            full INTEGER NOT NULL, retries INTEGER NOT NULL, state TEXT NOT NULL,
            attempts INTEGER NOT NULL DEFAULT 0, error TEXT,
            updated TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
        );
        CREATE UNIQUE INDEX IF NOT EXISTS pending ON jobs(fingerprint) WHERE state != 'done';
        CREATE TABLE IF NOT EXISTS batches (
            job INTEGER NOT NULL REFERENCES jobs(id), seq INTEGER NOT NULL,
            keys_json TEXT NOT NULL, result TEXT,
            PRIMARY KEY(job,seq)
        );",
    )?;
    Ok(db)
}

fn worker(vault: &Path) -> Result<File> {
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(vault.join(DIR).join(".worker.lock"))?;
    file.try_lock()?;
    Ok(file)
}

fn submit(
    db: &mut Connection,
    project: Option<&str>,
    judge: Option<&str>,
    full: bool,
    retries: u8,
    facts: &[Fact],
    cached: &Cache,
) -> Result<i64> {
    let mut seen = HashSet::new();
    let pending: Vec<_> = facts
        .iter()
        .filter(|f| seen.insert(f.key.as_str()) && (full || !cached.contains_key(&f.key)))
        .map(|f| f.key.as_str())
        .collect();
    let mut keys: Vec<_> = seen.into_iter().collect();
    keys.sort_unstable();
    let fingerprint = hash(&serde_json::to_string(&(project, judge, full, keys))?);
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(id) = tx
        .query_row(
            "SELECT id FROM jobs WHERE fingerprint=?1 AND state!='done'",
            [&fingerprint],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
    {
        tx.execute(
            "UPDATE jobs SET state='queued', retries=?1, updated=CURRENT_TIMESTAMP
             WHERE id=?2 AND state='failed'",
            params![retries, id],
        )?;
        tx.commit()?;
        return Ok(id);
    }
    tx.execute("INSERT INTO jobs(fingerprint,project,judge,full,retries,state) VALUES(?1,?2,?3,?4,?5,'queued')",
        params![fingerprint,project,judge,full,retries])?;
    let id = tx.last_insert_rowid();
    for (seq, chunk) in pending.chunks(BATCH).enumerate() {
        tx.execute(
            "INSERT INTO batches(job,seq,keys_json) VALUES(?1,?2,?3)",
            params![id, seq, serde_json::to_string(chunk)?],
        )?;
    }
    tx.commit()?;
    Ok(id)
}

fn process(vault: &Path, db: &mut Connection, id: i64) -> Result<()> {
    let (project, judge, full, retries): (Option<String>, Option<String>, bool, u8) = db
        .query_row(
            "SELECT project,judge,full,retries FROM jobs WHERE id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )?;
    if judge.as_deref().is_some_and(|s| !JUDGES.contains(&s)) || retries > 3 {
        return Err("invalid saved judge or retry count".into());
    }
    if let Some(name) = &project {
        if name.contains('/')
            || !super::is_project_folder(vault, name)
            || !super::project_page_path(vault, name).is_file()
        {
            return Err(format!("project overview unavailable: {name}").into());
        }
    }
    let facts = collect(vault, project.as_deref())?;
    let live: HashMap<_, _> = facts.iter().map(|f| (f.key.as_str(), f)).collect();
    let cached = load(&vault.join(DIR))?;
    let mut additions = Cache::new();
    // Release the SELECT before calling the model so other processes can enqueue or inspect.
    let batches = db
        .prepare("SELECT seq,keys_json,result FROM batches WHERE job=?1 ORDER BY seq")?
        .query_map([id], |r| {
            Ok((
                r.get::<_, usize>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut skipped = 0;
    for (seq, keys, result) in batches {
        let keys: Vec<String> = serde_json::from_str(&keys)?;
        let mut batch = Vec::new();
        for key in &keys {
            match live.get(key.as_str()) {
                None => skipped += 1,
                Some(f) if full || !cached.contains_key(key) => batch.push(*f),
                _ => {}
            }
        }
        let labels: Cache = if let Some(json) = result {
            serde_json::from_str(&json)?
        } else {
            let mut attempt = 0;
            let labels = if batch.is_empty() {
                Cache::new()
            } else {
                loop {
                    match classify(&batch, judge.as_deref()) {
                        Ok(labels) => break labels,
                        Err(e) if attempt < retries => {
                            attempt += 1;
                            eprintln!(
                                "cw memory: job #{id} batch {}: {e}, retry {attempt}/{retries}",
                                seq + 1
                            );
                            std::thread::sleep(Duration::from_secs(1 << (attempt - 1)));
                        }
                        Err(e) => return Err(format!("batch {}: {e}", seq + 1).into()),
                    }
                }
            };
            let tx = db.transaction()?;
            tx.execute(
                "UPDATE batches SET result=?1 WHERE job=?2 AND seq=?3",
                params![serde_json::to_string(&labels)?, id, seq],
            )?;
            tx.execute(
                "UPDATE jobs SET updated=CURRENT_TIMESTAMP WHERE id=?1",
                [id],
            )?;
            tx.commit()?;
            labels
        };
        for (key, label) in labels {
            if live.contains_key(key.as_str()) && (full || !cached.contains_key(&key)) {
                additions.insert(key, label);
            }
        }
    }
    let count = additions.len();
    commit(vault, additions)?;
    if skipped > 0 {
        eprintln!("cw memory: skipped {skipped} obsolete facts, ingest again for new facts");
    }
    println!("job #{id}: {} cited facts, {count} classified", facts.len());
    Ok(())
}

fn execute(vault: &Path, db: &mut Connection, id: i64) -> Result<()> {
    let claimed = db.execute(
        "UPDATE jobs SET state='running', attempts=attempts+1, error=NULL,
         updated=CURRENT_TIMESTAMP WHERE id=?1 AND state='queued'",
        [id],
    )?;
    if claimed == 0 {
        return Err(format!("job #{id} is not queued").into());
    }
    if let Err(e) = process(vault, db, id) {
        db.execute(
            "UPDATE jobs SET state='failed', error=?1, updated=CURRENT_TIMESTAMP WHERE id=?2",
            params![e.to_string(), id],
        )?;
        return Err(format!("job #{id}: {e}. Retry with cw memory queue retry {id}").into());
    }
    let tx = db.transaction()?;
    tx.execute(
        "UPDATE jobs SET state='done', updated=CURRENT_TIMESTAMP WHERE id=?1",
        [id],
    )?;
    tx.execute(
        "UPDATE batches SET result='',keys_json='[]' WHERE job=?1",
        [id],
    )?;
    tx.commit()?;
    Ok(())
}

fn recover(db: &Connection) -> Result<()> {
    // Acquiring the worker lock proves that a prior 'running' owner has exited.
    db.execute(
        "UPDATE jobs SET state='queued',updated=CURRENT_TIMESTAMP WHERE state='running'",
        [],
    )?;
    Ok(())
}

pub(super) fn ingest(
    vault: &Path,
    project: Option<&str>,
    judge: Option<&str>,
    full: bool,
    enqueue: bool,
    retries: u8,
) -> Result<()> {
    let mut db = open(vault)?;
    let facts = collect(vault, project)?;
    let cached = load(&vault.join(DIR))?;
    let id = submit(&mut db, project, judge, full, retries, &facts, &cached)?;
    if enqueue {
        println!("job #{id} scheduled");
        return Ok(());
    }
    let _lock = worker(vault).map_err(|e| {
        format!("job #{id} scheduled, worker unavailable ({e}). Use cw memory queue run")
    })?;
    recover(&db)?;
    execute(vault, &mut db, id)
}

fn status(db: &Connection, vault: &Path) -> Result<()> {
    let mut stmt = db.prepare(
        "SELECT j.id,j.project,j.state,j.attempts,j.error,j.updated,
        COUNT(b.seq),COUNT(b.result) FROM jobs j LEFT JOIN batches b ON j.id=b.job
        GROUP BY j.id ORDER BY j.id DESC",
    )?;
    let mut rows = stmt.query([])?;
    let mut any = false;
    while let Some(row) = rows.next()? {
        any = true;
        let id: i64 = row.get(0)?;
        let project = row
            .get::<_, Option<String>>(1)?
            .unwrap_or_else(|| "*".into());
        let state: String = row.get(2)?;
        let state = if state == "running" && worker(vault).is_ok() {
            "interrupted"
        } else {
            &state
        };
        let attempts: i64 = row.get(3)?;
        let error: Option<String> = row.get(4)?;
        let updated: String = row.get(5)?;
        let total: i64 = row.get(6)?;
        let done: i64 = row.get(7)?;
        let reason = error.map(|e| format!(" · {e}")).unwrap_or_default();
        println!("#{id} {state} {project} {done}/{total} batches · attempts {attempts} · {updated} UTC{reason}");
    }
    if !any {
        println!("No memory jobs.");
    }
    Ok(())
}

pub(super) fn command(vault: &Path, action: &str, retry: Option<i64>) -> Result<()> {
    if action == "status" && !vault.join(DIR).join(DB).try_exists()? {
        println!("No memory jobs.");
        return Ok(());
    }
    let mut db = open(vault)?;
    if action == "status" {
        return status(&db, vault);
    }
    let _lock = worker(vault).map_err(|e| format!("cannot start queue worker: {e}"))?;
    recover(&db)?;
    if let Some(id) = retry {
        let queued = db.execute(
            "UPDATE jobs SET state='queued',updated=CURRENT_TIMESTAMP WHERE id=?1 AND state='failed'", [id],
        )?;
        if queued == 0 {
            return Err(format!("no failed job #{id}").into());
        }
        return execute(vault, &mut db, id);
    }
    let ids = db
        .prepare("SELECT id FROM jobs WHERE state='queued' ORDER BY id")?
        .query_map([], |r| r.get::<_, i64>(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let mut failed = 0;
    if ids.is_empty() {
        println!("No queued jobs.");
    }
    for id in ids {
        if let Err(e) = execute(vault, &mut db, id) {
            eprintln!("cw memory: {e}");
            failed += 1;
        }
    }
    if failed > 0 {
        return Err(format!("{failed} job(s) failed").into());
    }
    Ok(())
}

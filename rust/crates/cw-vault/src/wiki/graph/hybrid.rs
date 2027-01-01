//! Local FTS5, optional cosine similarity and reciprocal rank fusion.
mod embedding;
use super::{CatalogEntry, Graph};
use cw_core::common::{han_phrase, han_runs};
use rusqlite::{params, Connection};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::Path;

pub(super) type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
struct Document {
    id: usize,
    title: String,
    body: String,
    input: String,
    vector_key: String,
    key: String,
}

fn digest(s: &str) -> String {
    Sha256::digest(s.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn documents(entries: &[CatalogEntry], graph: &Graph) -> Vec<Document> {
    graph
        .nodes
        .iter()
        .map(|(&id, node)| {
            let entry = &entries[id];
            let title = entry.title.clone();
            let body = node.body.clone();
            let facts = body
                .lines()
                .filter(|line| line.starts_with("- "))
                .map(|line| line.split("[[").next().unwrap_or("").trim())
                .collect::<Vec<_>>()
                .join("\n");
            let input = format!("{}: {title}\n{facts}", entry.kind)
                .chars()
                .take(4000)
                .collect::<String>();
            Document {
                id,
                vector_key: digest(&input),
                key: digest(&format!("{title}\0{body}")),
                title,
                body,
                input,
            }
        })
        .collect()
}

fn sync(vault: &Path, docs: &[Document]) -> Result<Connection> {
    let mut db = Connection::open(vault.join("_memory/retrieval.sqlite3"))?;
    let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    tx.execute_batch("CREATE VIRTUAL TABLE IF NOT EXISTS pages USING fts5(key UNINDEXED,title,body,han);
        CREATE TABLE IF NOT EXISTS vectors(provider TEXT,digest TEXT,vector TEXT,PRIMARY KEY(provider,digest));")?;
    let existing = tx
        .prepare("SELECT key FROM pages")?
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<rusqlite::Result<HashSet<_>>>()?;
    let mut active = HashSet::new();
    for doc in docs {
        if active.insert(&doc.key) && !existing.contains(&doc.key) {
            let han = han_runs([doc.title.as_str(), doc.body.as_str()]);
            tx.execute(
                "INSERT INTO pages(key,title,body,han) VALUES(?1,?2,?3,?4)",
                params![doc.key, doc.title, doc.body, han],
            )?;
        }
    }
    for key in existing {
        if !active.contains(&key) {
            tx.execute("DELETE FROM pages WHERE key=?1", [key])?;
        }
    }
    tx.commit()?;
    Ok(db)
}

fn lexical(db: &Connection, docs: &[Document], query: &str) -> Result<Vec<usize>> {
    let mut terms = Vec::new();
    for word in query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|s| !s.is_empty())
        .take(24)
    {
        if let Some(han) = han_phrase(word) {
            terms.push(han);
        }
        terms.push(format!("\"{word}\""));
    }
    if terms.is_empty() {
        return Ok(vec![]);
    }
    let mut stmt = db.prepare(
        "SELECT key FROM pages WHERE pages MATCH ?1 ORDER BY bm25(pages,0,6,1,1),key LIMIT 32",
    )?;
    let mut ids = HashMap::<_, Vec<_>>::new();
    for doc in docs {
        ids.entry(doc.key.as_str()).or_default().push(doc.id);
    }
    let mut result = vec![];
    for key in stmt.query_map([terms.join(" OR ")], |r| r.get::<_, String>(0))? {
        if let Some(matches) = ids.get(key?.as_str()) {
            result.extend(matches);
        }
    }
    Ok(result)
}

pub(in crate::wiki) fn embed(vault: &Path, full: bool) -> Result<()> {
    let entries = super::knowledge::catalog(vault);
    let graph = Graph::load(&entries)?;
    let docs = documents(&entries, &graph);
    if docs.is_empty() {
        return Err("no active memory pages, run cw memory ingest first".into());
    }
    embedding::index(&mut sync(vault, &docs)?, &docs, full)
}

#[derive(Default)]
pub(super) struct Rank {
    pub score: f64,
    pub cosine: Option<f64>,
    pub keyword: bool,
}

pub(super) fn rank(
    vault: &Path,
    entries: &[CatalogEntry],
    graph: &Graph,
    query: &str,
    semantic: bool,
) -> HashMap<usize, Rank> {
    let mut ranks = HashMap::<usize, Rank>::new();
    if graph.nodes.is_empty() {
        return ranks;
    }
    let docs = documents(entries, graph);
    let db = match sync(vault, &docs) {
        Ok(db) => db,
        Err(e) => {
            eprintln!("cw memory: local index unavailable ({e}), using literal matches");
            return ranks;
        }
    };
    match lexical(&db, &docs, query) {
        Ok(ids) => {
            for (i, id) in ids.into_iter().enumerate() {
                let hit = ranks.entry(id).or_default();
                hit.score += 1.0 / (61 + i) as f64;
                hit.keyword = true;
            }
        }
        Err(e) => eprintln!("cw memory: full-text search unavailable ({e})"),
    }
    if semantic {
        match embedding::rank(&db, &docs, query) {
            Ok(ids) => {
                for (i, (id, cosine)) in ids.into_iter().enumerate() {
                    let hit = ranks.entry(id).or_default();
                    hit.score += 1.0 / (61 + i) as f64;
                    hit.cosine = Some(cosine);
                }
            }
            Err(e) => eprintln!("cw memory: {e}, using local retrieval"),
        }
    }
    ranks
}

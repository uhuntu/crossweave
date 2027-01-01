//! Opt-in OpenAI-compatible embeddings. Only the explicit indexing command sends pages.
use super::{Document, Result};
use cw_core::common::plural_word;
use rusqlite::{params, Connection};
use serde::Deserialize;
use std::env;
use std::io::Write;
use std::process::{Command, Stdio};

struct Provider {
    url: String,
    model: String,
    key: Option<String>,
    namespace: String,
}

#[derive(Deserialize)]
struct Response {
    data: Vec<Item>,
}
#[derive(Deserialize)]
struct Item {
    index: usize,
    embedding: Vec<f64>,
}

fn normalize(mut v: Vec<f64>) -> Result<Vec<f64>> {
    let norm = v.iter().map(|x| x * x).sum::<f64>().sqrt();
    if norm == 0.0 || !norm.is_finite() || v.len() > 65536 {
        return Err("invalid embedding vector".into());
    }
    for value in &mut v {
        *value /= norm;
    }
    Ok(v)
}

fn decode(raw: &[u8], count: usize) -> Result<Vec<Vec<f64>>> {
    let mut items = serde_json::from_slice::<Response>(raw)
        .map_err(|_| "invalid embeddings response")?
        .data;
    items.sort_by_key(|row| row.index);
    if items.len() != count
        || items
            .iter()
            .enumerate()
            .any(|(i, row)| row.index != i || row.embedding.len() != items[0].embedding.len())
    {
        return Err("incomplete or inconsistent embedding batch".into());
    }
    items
        .into_iter()
        .map(|row| normalize(row.embedding))
        .collect()
}

impl Provider {
    fn config() -> Result<Option<Self>> {
        let url = env::var("CW_EMBEDDING_URL").unwrap_or_default();
        let model = env::var("CW_EMBEDDING_MODEL").unwrap_or_default();
        if url.is_empty() && model.is_empty() {
            return Ok(None);
        }
        let key = env::var("CW_EMBEDDING_API_KEY")
            .ok()
            .filter(|s| !s.is_empty());
        let local = url.strip_prefix("http://").is_some_and(|s| {
            let host = s.split('/').next().unwrap_or_default();
            ["127.0.0.1", "localhost", "[::1]"].iter().any(|name| {
                host == *name
                    || host
                        .strip_prefix(name)
                        .and_then(|p| p.strip_prefix(':'))
                        .is_some_and(|p| p.parse::<u16>().is_ok())
            })
        });
        if !(url.starts_with("https://") || local)
            || model.trim().is_empty()
            || url.chars().any(|c| c.is_control() || c.is_whitespace())
            || key
                .as_ref()
                .is_some_and(|k| k.chars().any(char::is_control))
        {
            return Err("set CW_EMBEDDING_URL to an HTTPS or loopback HTTP endpoint and CW_EMBEDDING_MODEL to a model name".into());
        }
        let namespace = super::digest(&format!("{url}\0{model}"));
        Ok(Some(Self {
            url,
            model,
            key,
            namespace,
        }))
    }

    fn request(&self, inputs: &[&str]) -> Result<Vec<Vec<f64>>> {
        let payload = serde_json::json!({"model":self.model,"input":inputs}).to_string();
        // curl config via stdin keeps the key and inputs out of the process arguments.
        let mut config = String::new();
        if let Some(key) = &self.key {
            config.push_str(&format!(
                "header = {}\n",
                serde_json::to_string(&format!("Authorization: Bearer {key}"))?
            ));
        }
        config.push_str(&format!(
            "data-binary = {}\n",
            serde_json::to_string(&payload)?
        ));
        let mut child = Command::new("curl")
            .args([
                "--disable",
                "--silent",
                "--noproxy",
                "localhost,127.0.0.1,::1",
                "--fail",
                "--globoff",
                "--proto",
                "=http,https",
                "--connect-timeout",
                "3",
                "--max-time",
                if inputs.len() == 1 { "10" } else { "45" },
                "--max-filesize",
                "16777216",
                "--header",
                "Content-Type: application/json",
                "--config",
                "-",
                "--url",
                &self.url,
            ])
            .env_remove("CW_EMBEDDING_API_KEY")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| "cannot start curl for embeddings")?;
        let sent = child.stdin.take().unwrap().write_all(config.as_bytes());
        let output = child.wait_with_output()?;
        if !output.status.success() || sent.is_err() {
            return Err(format!("embedding request failed (curl {})", output.status).into());
        }
        decode(&output.stdout, inputs.len())
    }
}

fn cached(
    db: &Connection,
    provider: &Provider,
    docs: &[Document],
) -> Result<Vec<(usize, Vec<f64>)>> {
    let mut stmt = db.prepare("SELECT vector FROM vectors WHERE provider=?1 AND digest=?2")?;
    let mut vectors = Vec::new();
    for d in docs {
        let mut rows = stmt.query(params![provider.namespace, d.vector_key])?;
        if let Some(row) = rows.next()? {
            let json: String = row.get(0)?;
            vectors.push((d.id, normalize(serde_json::from_str(&json)?)?));
        }
    }
    Ok(vectors)
}

pub(super) fn index(db: &mut Connection, docs: &[Document], full: bool) -> Result<()> {
    let provider =
        Provider::config()?.ok_or("configure CW_EMBEDDING_URL and CW_EMBEDDING_MODEL first")?;
    let current = if full {
        Vec::new()
    } else {
        cached(db, &provider, docs)?
    };
    let mut dimension = current.first().map(|(_, v)| v.len());
    let saved: std::collections::HashSet<_> = current.iter().map(|(id, _)| *id).collect();
    let missing: Vec<_> = docs.iter().filter(|d| !saved.contains(&d.id)).collect();
    let mut updated = Vec::new();
    for batch in missing.chunks(16) {
        let inputs: Vec<_> = batch.iter().map(|d| d.input.as_str()).collect();
        for (doc, vector) in batch.iter().zip(provider.request(&inputs)?) {
            if *dimension.get_or_insert(vector.len()) != vector.len() {
                return Err(
                    "embedding dimension changed, rebuild with cw memory embed --full".into(),
                );
            }
            updated.push((&doc.vector_key, serde_json::to_string(&vector)?));
        }
    }
    let tx = db.transaction()?;
    for (key, json) in updated {
        tx.execute(
            "INSERT OR REPLACE INTO vectors(provider,digest,vector) VALUES(?1,?2,?3)",
            params![provider.namespace, key, json],
        )?;
    }
    tx.commit()?;
    println!(
        "{} {}, {} embedded, {} cached",
        docs.len(),
        plural_word(docs.len(), "page", "pages"),
        missing.len(),
        saved.len()
    );
    Ok(())
}

pub(super) fn rank(db: &Connection, docs: &[Document], query: &str) -> Result<Vec<(usize, f64)>> {
    let Some(provider) = Provider::config()? else {
        return Ok(vec![]);
    };
    let vectors = cached(db, &provider, docs)?;
    if vectors.is_empty() {
        return Ok(vec![]);
    }
    let q = provider.request(&[query])?.remove(0);
    let mut scored = Vec::new();
    for (id, v) in vectors {
        if q.len() != v.len() {
            return Err("embedding dimension mismatch, run cw memory embed --full".into());
        }
        let score = q.iter().zip(v).map(|(a, b)| a * b).sum::<f64>();
        if score >= 0.35 {
            scored.push((id, score));
        }
    }
    scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    scored.truncate(8);
    Ok(scored)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validates_and_orders_provider_results() {
        let vectors = decode(
            br#"{"data":[{"index":1,"embedding":[0,4]},{"index":0,"embedding":[2,0]}]}"#,
            2,
        )
        .unwrap();
        assert_eq!(vectors, vec![vec![1., 0.], vec![0., 1.]]);
        for bad in [
            r#"{"data":[]}"#,
            r#"{"data":[{"index":0,"embedding":[0]}]}"#,
            r#"{"data":[{"index":1,"embedding":[1]}]}"#,
        ] {
            assert!(decode(bad.as_bytes(), 1).is_err());
        }
    }
}

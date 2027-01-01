use std::collections::{HashMap, HashSet};
use std::env;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use regex::Regex;
use serde_json::{json, Value};

use cw_core::common::{StorePaths, TOOLS};
use cw_core::stores;
use cw_vault::exporter::{self, ExportError, WikiClient};
use cw_vault::llmwiki;

fn wiki_client() -> Result<WikiClient, ExportError> {
    let api_url = env::var(llmwiki::API_ENV)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| exporter::API_URL.to_string());
    let token = env::var(exporter::TOKEN_ENV).unwrap_or_default();
    WikiClient::new(&api_url, &token)
}

fn collect_md_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir() {
            collect_md_files(&p, out);
        } else if p.is_file() && p.extension().and_then(|e| e.to_str()) == Some("md") {
            out.push(p);
        }
    }
}

fn rel_posix(path: &Path, root: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    Some(parts.join("/"))
}

fn read_prefix_utf8(path: &Path, max_bytes: usize) -> io::Result<String> {
    let mut fh = fs::File::open(path)?;
    let mut buf = vec![0u8; max_bytes];
    let n = fh.read(&mut buf)?;
    buf.truncate(n);
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

pub fn wiki_status(paths: &StorePaths) -> Value {
    let Some(project) = llmwiki::wiki_dir(paths, None) else {
        return json!({
            "configured": false,
            "path": "",
            "name": "",
            "online": false,
            "pages": 0,
        });
    };
    let wiki_root = project.join("wiki");
    let mut md_files = Vec::new();
    collect_md_files(&wiki_root, &mut md_files);
    let mut pages = 0usize;
    for p in md_files {
        if let Some(rel) = rel_posix(&p, &wiki_root) {
            if !rel.split('/').any(|part| llmwiki::SKIP_DIRS.contains(&part)) {
                pages += 1;
            }
        }
    }
    let online = wiki_client()
        .ok()
        .and_then(|c| c.request("GET", "/health", None, 2).ok())
        .is_some();
    let name = project
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    json!({
        "configured": true,
        "path": project.to_string_lossy(),
        "name": name,
        "online": online,
        "pages": pages,
    })
}

pub fn list_wiki_pages(paths: &StorePaths) -> Vec<Value> {
    let Some(project) = llmwiki::wiki_dir(paths, None) else {
        return Vec::new();
    };
    let wiki_root = project.join("wiki");
    let mut md_files = Vec::new();
    collect_md_files(&wiki_root, &mut md_files);
    md_files.sort();

    let mut rows: Vec<(String, String, String, String, i64)> = Vec::new();
    for p in md_files {
        let Some(rel) = rel_posix(&p, &wiki_root) else {
            continue;
        };
        let parts: Vec<&str> = rel.split('/').collect();
        if parts.iter().any(|part| llmwiki::SKIP_DIRS.contains(part)) {
            continue;
        }
        let Ok(meta) = fs::metadata(&p) else {
            continue;
        };
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let Ok(head) = read_prefix_utf8(&p, 4096) else {
            continue;
        };
        let stem = p
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let title = llmwiki::page_title(&head, &stem);
        let category = if parts.len() > 1 {
            parts[0].to_string()
        } else {
            String::new()
        };
        rows.push((rel, stem, title, category, mtime));
    }

    rows.sort_by(|a, b| {
        let a_pin = usize::from(!(a.0 == "index.md" || a.0 == "overview.md"));
        let b_pin = usize::from(!(b.0 == "index.md" || b.0 == "overview.md"));
        a_pin
            .cmp(&b_pin)
            .then_with(|| b.4.cmp(&a.4))
            .then_with(|| a.0.cmp(&b.0))
    });

    rows.into_iter()
        .map(|(rel, stem, title, category, mtime)| {
            json!({
                "rel": rel,
                "stem": stem,
                "title": title,
                "category": category,
                "mtime": mtime,
            })
        })
        .collect()
}

pub fn read_wiki_page(paths: &StorePaths, rel: &str) -> Result<Value, String> {
    let Some(project) = llmwiki::wiki_dir(paths, None) else {
        return Err("未配置 CW_LLM_WIKI".to_string());
    };
    if rel.trim().is_empty() {
        return Err("页面路径为空".to_string());
    }
    let wiki_root = fs::canonicalize(project.join("wiki")).map_err(|_| "页面不存在".to_string())?;
    let target = fs::canonicalize(wiki_root.join(rel)).map_err(|_| "页面不存在".to_string())?;
    let rel_clean = rel_posix(&target, &wiki_root).ok_or_else(|| "非法页面路径".to_string())?;
    if !target.is_file() {
        return Err("页面不存在".to_string());
    }
    let raw = read_prefix_utf8(&target, llmwiki::READ_BYTES)
        .map_err(|_| "无法读取页面".to_string())?;
    let stem = target
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let (fm_title, body) = llmwiki::split_frontmatter(&raw);
    let title = fm_title.unwrap_or_else(|| llmwiki::page_title(&raw, &stem));

    let re = Regex::new(r"\[\[([^\]|]+)(?:\|([^\]]+))?\]\]").expect("valid wikilink regex");
    let mut links = Vec::new();
    let mut seen = HashSet::new();
    for cap in re.captures_iter(&body) {
        let t = cap.get(1).map(|m| m.as_str().trim()).unwrap_or("");
        if !t.is_empty() && seen.insert(t.to_string()) {
            let label = cap
                .get(2)
                .map(|m| m.as_str().trim())
                .filter(|s| !s.is_empty())
                .unwrap_or(t);
            links.push(json!({ "target": t, "label": label }));
        }
    }

    Ok(json!({
        "rel": rel_clean,
        "stem": stem,
        "title": title,
        "body": body,
        "markdown": raw,
        "path": target.to_string_lossy(),
        "links": links,
    }))
}

pub fn export_to_wiki(paths: &StorePaths, tool: &str, sid: &str) -> Result<Value, String> {
    let Some(project) = llmwiki::wiki_dir(paths, None) else {
        return Err("未配置 CW_LLM_WIKI 环境变量".to_string());
    };
    if !TOOLS.contains(&tool) {
        return Err("不支持的工具".to_string());
    }
    let Some(record) = stores::find_record(paths, tool, sid) else {
        return Err("会话不存在".to_string());
    };
    let (target, written) = exporter::snapshot(paths, &project, tool, sid, Some(&record))
        .map_err(|e| e.0)?;
    let mut rescanned = false;
    let mut note = String::new();
    match wiki_client().and_then(|c| c.rescan(&project, None)) {
        Ok(_) => rescanned = true,
        Err(e) => note = e.0,
    }
    Ok(json!({
        "ok": true,
        "path": target.to_string_lossy(),
        "written": written,
        "rescanned": rescanned,
        "note": note,
    }))
}

pub fn rescan_wiki(paths: &StorePaths) -> Result<Value, String> {
    let Some(project) = llmwiki::wiki_dir(paths, None) else {
        return Err("未配置 CW_LLM_WIKI 环境变量".to_string());
    };
    let client = wiki_client().map_err(|e| e.0)?;
    client.rescan(&project, None).map_err(|e| e.0)?;
    Ok(json!({ "ok": true }))
}

pub fn wiki_graph(paths: &StorePaths) -> Value {
    let Some(project) = llmwiki::wiki_dir(paths, None) else {
        return json!({ "nodes": [], "edges": [] });
    };
    let wiki_root = project.join("wiki");
    let mut md_files = Vec::new();
    collect_md_files(&wiki_root, &mut md_files);
    md_files.sort();

    let mut pages: Vec<(String, String, String, String, String)> = Vec::new();
    let mut by_key: HashMap<String, String> = HashMap::new();

    for p in md_files {
        let Some(rel) = rel_posix(&p, &wiki_root) else {
            continue;
        };
        let parts: Vec<&str> = rel.split('/').collect();
        if parts.iter().any(|part| llmwiki::SKIP_DIRS.contains(part)) {
            continue;
        }
        let Ok(raw) = read_prefix_utf8(&p, llmwiki::READ_BYTES) else {
            continue;
        };
        let stem = p
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (fm_title, body) = llmwiki::split_frontmatter(&raw);
        let title = fm_title.unwrap_or_else(|| llmwiki::page_title(&raw, &stem));
        let category = if parts.len() > 1 {
            parts[0].to_string()
        } else {
            String::new()
        };
        let rel_lower = rel.to_lowercase();
        let rel_no_md = rel_lower
            .strip_suffix(".md")
            .unwrap_or(&rel_lower)
            .to_string();
        for k in [rel_lower, rel_no_md, stem.to_lowercase(), title.to_lowercase()] {
            by_key.entry(k).or_insert_with(|| rel.clone());
        }
        pages.push((rel, stem, title, category, body));
    }

    let re = Regex::new(r"\[\[([^\]|]+)(?:\|([^\]]+))?\]\]").expect("valid wikilink regex");
    let mut edge_set: HashSet<(String, String)> = HashSet::new();
    let mut degree: HashMap<String, usize> = pages.iter().map(|p| (p.0.clone(), 0)).collect();

    for (rel, _, _, _, body) in &pages {
        for cap in re.captures_iter(body) {
            let mut raw_t = cap
                .get(1)
                .map(|m| m.as_str().trim().to_lowercase())
                .unwrap_or_default();
            if let Some(stripped) = raw_t.strip_suffix(".md") {
                raw_t = stripped.to_string();
            }
            let Some(dst) = by_key.get(&raw_t) else {
                continue;
            };
            if dst == rel {
                continue;
            }
            let pair = if rel < dst {
                (rel.clone(), dst.clone())
            } else {
                (dst.clone(), rel.clone())
            };
            if edge_set.insert(pair) {
                *degree.entry(rel.clone()).or_insert(0) += 1;
                *degree.entry(dst.clone()).or_insert(0) += 1;
            }
        }
    }

    let nodes: Vec<Value> = pages
        .into_iter()
        .map(|(rel, stem, title, cat, _)| {
            let deg = degree.get(&rel).copied().unwrap_or(0);
            json!({
                "id": rel,
                "stem": stem,
                "title": title,
                "category": cat,
                "degree": deg,
            })
        })
        .collect();
    let mut sorted_edges: Vec<(String, String)> = edge_set.into_iter().collect();
    sorted_edges.sort();
    let edges: Vec<Value> = sorted_edges
        .into_iter()
        .map(|(a, b)| json!({ "source": a, "target": b }))
        .collect();

    json!({ "nodes": nodes, "edges": edges })
}


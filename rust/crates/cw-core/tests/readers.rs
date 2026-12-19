//! Session readers against the Python implementation.
//!
//! `fixtures/readers.json` holds every input the Python test suite fed to its claude, kimi,
//! codex and kiro readers (titles, snippets, handoff messages, turn counts) and what they
//! returned, including the malformed-transcript cases (non-UTF-8 bytes, nulls, wrong types,
//! truncated lines). It was recorded once, before Python was removed, by wrapping those
//! functions while `pytest tests/ --basetemp=/tmp/cwt` ran. Each case is replayed here.

use std::fs;
use std::path::{Path, PathBuf};

use cw_core::common::StorePaths;
use cw_core::stores::{claude, codex, kimi, kiro};
use serde_json::{json, Value};

fn blob(v: &Value) -> Vec<u8> {
    if let Some(text) = v.get("text").and_then(Value::as_str) {
        return text.as_bytes().to_vec();
    }
    let hex = v["hex"].as_str().unwrap();
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

fn write(path: &Path, data: &[u8]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
}

/// Positional argument `i` or keyword `name` of the recorded Python call.
fn arg<'a>(case: &'a Value, i: usize, name: &str) -> Option<&'a Value> {
    case["args"].get(i).or_else(|| case["kwargs"].get(name))
}

fn limits(case: &Value) -> (usize, usize) {
    let n = |i, name, default| {
        arg(case, i, name).and_then(Value::as_u64).map_or(default, |v| v as usize)
    };
    (n(0, "max_messages", 12), n(1, "max_chars", 800))
}

fn pairs(messages: Vec<(String, String)>) -> Value {
    json!(messages.into_iter().map(|(r, t)| json!([r, t])).collect::<Vec<_>>())
}

/// Runs the Rust reader for one recorded call and returns its result as Python would print it.
fn replay(case: &Value, dir: &Path) -> Value {
    let file = || {
        let path = dir.join("session.jsonl");
        write(&path, &blob(&case["file"]));
        path
    };
    let tree = || {
        let sdir = dir.join("session");
        fs::create_dir_all(&sdir).unwrap();
        for (rel, data) in case["files"].as_object().unwrap() {
            write(&sdir.join(rel), &blob(data));
        }
        sdir
    };
    let paths = StorePaths::for_home(dir);
    match case["fn"].as_str().unwrap() {
        "claude_title_and_cwd" => {
            let fallback = arg(case, 0, "cwd_fallback").and_then(Value::as_str);
            let (title, cwd) = claude::title_and_cwd(&file(), fallback);
            json!([title, cwd])
        }
        "claude_snippet" => {
            let (m, c) = limits(case);
            json!(claude::snippet(&file(), m, c))
        }
        "claude_handoff_messages" => pairs(claude::handoff_messages(&file())),
        "kimi_title" => json!(kimi::title(&tree())),
        "kimi_snippet" => {
            let (m, c) = limits(case);
            json!(kimi::snippet(&tree(), m, c))
        }
        "kimi_handoff_messages" => pairs(kimi::handoff_messages(&tree())),
        "codex_rollout_title" => json!(codex::rollout_title(&file())),
        "codex_rollout_snippet" => {
            let (m, c) = limits(case);
            let sid = case["sid"].as_str().unwrap();
            json!(codex::rollout_snippet(&paths, sid, Some(&file()), m, c))
        }
        "codex_handoff_messages" => pairs(codex::handoff_messages(&file())),
        "kiro_title" => json!(kiro::title(&tree())),
        "kiro_snippet" => {
            let (m, c) = limits(case);
            json!(kiro::snippet(&tree(), m, c))
        }
        "kiro_turn_count" => json!(kiro::turn_count(&tree())),
        "kiro_last_message" => json!(kiro::last_message(&tree())),
        "kiro_handoff_messages" => pairs(kiro::handoff_messages(&tree())),
        other => panic!("no Rust reader for {other}"),
    }
}

#[test]
fn readers_match_python() {
    let doc: Value =
        serde_json::from_str(include_str!("fixtures/readers.json")).expect("readers.json");
    let cases = doc["cases"].as_array().unwrap();
    assert!(cases.len() > 250, "fixture lost cases");
    let root: PathBuf = std::env::temp_dir().join(format!("cw_readers_{}", std::process::id()));
    let mut failures = Vec::new();
    for (n, case) in cases.iter().enumerate() {
        let dir = root.join(n.to_string());
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let got = replay(case, &dir);
        if got != case["result"] {
            failures.push(format!(
                "#{n} {}: Rust {got}, Python {}",
                case["fn"].as_str().unwrap(),
                case["result"]
            ));
        }
    }
    let _ = fs::remove_dir_all(&root);
    assert!(failures.is_empty(), "{} differences:\n{}", failures.len(), failures.join("\n"));
}

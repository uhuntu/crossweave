use super::{is_project_folder, project_page_path, StorePaths};
use serde::Deserialize;
use std::{collections::BTreeMap, fs, io, path::Path};

const USAGE: &str = "Usage: cw memory review [PROJECT] [--vault DIR]\n       cw memory diff [PROJECT] [--since 7d] [--vault DIR]\n       cw memory history [PROJECT] [--since 7d] [--vault DIR]\n       cw memory rollback PROJECT VERSION [--dry-run | -y] [--vault DIR]";

#[derive(Deserialize)]
struct Review {
    reason: String,
    previous: Option<String>,
    candidate: String,
    notes: BTreeMap<String, usize>,
}

fn show(vault: &Path, project: &str, detail: bool) -> io::Result<bool> {
    let path = project_page_path(vault, project).with_extension("review.json");
    let raw = match fs::read(&path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    let review: Review = serde_json::from_slice(&raw)?;
    println!("{project} — {}", review.reason);
    if detail {
        println!("Last rejected proposal: {}", path.display());
        println!(
            "\nPrevious:\n{}",
            review
                .previous
                .as_deref()
                .unwrap_or("(no previous snapshot)")
        );
        println!("\nCandidate:\n{}", review.candidate);
        let mut notes: Vec<_> = review.notes.into_iter().collect();
        notes.sort_by_key(|(_, n)| *n);
        println!("\nSources:");
        for (stem, n) in notes {
            println!("[N{n}] {stem}");
        }
    }
    Ok(true)
}

pub fn cmd_memory(paths: &StorePaths, args: &[String]) -> i32 {
    if args
        .iter()
        .any(|arg| matches!(arg.as_str(), "-h" | "--help"))
    {
        println!("Usage: {}", super::knowledge::USAGE);
        println!("{USAGE}\nRollback restores generated facts only. Use a numeric ID from history.");
        return 0;
    }
    if matches!(
        args.first().map(String::as_str),
        Some("ingest" | "embed" | "queue" | "entities" | "concepts" | "search" | "graph")
    ) {
        return super::knowledge::cmd(paths, args);
    }
    let mut args = args.iter().map(String::as_str);
    let Some(mode @ ("review" | "diff" | "history" | "rollback")) = args.next() else {
        eprintln!("{USAGE}");
        return 2;
    };
    let mut yes = false;
    let mut dry_run = false;
    let mut version = None;
    let mut since = None;
    let mut project = None;
    let mut dir = None;
    while let Some(arg) = args.next() {
        match arg {
            "-y" | "--yes" if mode == "rollback" && !dry_run => yes = true,
            "--dry-run" if mode == "rollback" && !yes => dry_run = true,
            "--since" if matches!(mode, "diff" | "history") && since.is_none() => {
                let Some(seconds) = args
                    .next()
                    .filter(|s| s.is_ascii())
                    .and_then(crate::common::parse_since)
                    .filter(|n| *n > 0.0 && n.is_finite())
                else {
                    eprintln!("{USAGE}");
                    return 2;
                };
                since = Some(super::now_epoch_secs() - seconds);
            }
            "--vault" if dir.is_none() => {
                let Some(value) = args.next().filter(|s| !s.is_empty() && !s.starts_with('-'))
                else {
                    eprintln!("{USAGE}");
                    return 2;
                };
                dir = Some(value);
            }
            name if project.is_none() && !name.starts_with('-') && !name.contains('/') => {
                project = Some(name)
            }
            id if mode == "rollback" && project.is_some() && version.is_none() => {
                let Some(n) = id.parse::<i64>().ok().filter(|n| *n > 0) else {
                    eprintln!("{USAGE}");
                    return 2;
                };
                version = Some(n);
            }
            _ => {
                eprintln!("{USAGE}");
                return 2;
            }
        }
    }
    if mode == "rollback" && version.is_none() {
        eprintln!("{USAGE}");
        return 2;
    }
    let vault = match paths.resolve_vault_dir(dir, &format!("cw memory {mode}")) {
        Ok(path) => path,
        Err(e) => {
            eprintln!("{e}");
            return 1;
        }
    };
    let mut names = if let Some(name) = project {
        if !is_project_folder(&vault, name) {
            eprintln!("cw memory {mode}: unknown project {name}");
            return 1;
        }
        vec![name.to_owned()]
    } else {
        match fs::read_dir(&vault).and_then(|entries| {
            entries
                .map(|e| e.map(|v| v.file_name().to_string_lossy().into_owned()))
                .collect::<io::Result<Vec<_>>>()
        }) {
            Ok(names) => names,
            Err(e) => {
                eprintln!("cw memory {mode}: {}: {e}", vault.display());
                return 1;
            }
        }
    };
    names.sort();
    let mut found = false;
    let mut status = 0;
    for name in names.into_iter().filter(|n| is_project_folder(&vault, n)) {
        let result = if let Some(id) = version {
            super::history::rollback(&vault, &name, id, yes, dry_run)
        } else if mode == "history" {
            super::history::list(&vault, &name, since)
        } else if mode == "diff" {
            super::history::diff(&vault, &name, since)
        } else {
            show(&vault, &name, project.is_some()).map_err(Into::into)
        };
        match result {
            Ok(hit) => found |= hit,
            Err(e) => {
                eprintln!("cw memory {mode}: {name}: {e}");
                status = 1;
            }
        }
    }
    if !found && status == 0 {
        if mode == "history" {
            println!("No saved versions found.");
        } else if mode == "diff" {
            println!("No comparable knowledge changes found.");
        } else {
            println!("No rejected proposals found.");
        }
    }
    status
}

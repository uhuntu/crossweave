use super::{
    append_log, confirm_prompt, history, is_project_folder, meta_str_field, project_merge,
    project_page_path, render_project, StorePaths, OWN_MARKER,
};
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::LazyLock;
use std::{fs, io, path::Path};

const USAGE: &str = "Usage: cw memory review [PROJECT] [--approve] [-y] [--vault DIR]\n       cw memory diff [PROJECT] [--since 7d] [--vault DIR]\n       cw memory history [PROJECT] [--since 7d] [--vault DIR]\n       cw memory rollback PROJECT VERSION [--dry-run | -y] [--vault DIR]";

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

/// Citations come in two forms; a fact's meaning does not depend on which one
/// the judge used, so both are dropped before two texts are compared.
fn without_citations(text: &str) -> String {
    static LINKS: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\[\[[^\[\]|/\n]+\|N[0-9]+\]\]").unwrap());
    let text = LINKS.replace_all(text, " ");
    super::replace_bracket_citations(&text, 'N', |_, _| " ".to_string())
}

fn normalized(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| {
            without_citations(line)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn fact_set(body: &str) -> BTreeSet<(String, String)> {
    let mut section = String::new();
    let mut items = BTreeSet::new();
    for line in body.lines().map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(title) = line.strip_prefix("## ") {
            section = title.to_string();
            continue;
        }
        let item = line.strip_prefix("- ").unwrap_or(line);
        items.insert((
            section.clone(),
            without_citations(item)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
        ));
    }
    items
}

fn judge_of(page: &str) -> String {
    let (meta, _) = crate::ask::front_matter(page);
    let judge = meta_str_field(&meta, "judge");
    if judge.is_empty() {
        "step".to_string()
    } else {
        judge
    }
}

/// Resolve a proposal's citations, in either form. A fact whose notes are no
/// longer in the folder is dropped with them: that is what a deletion means.
fn clean_candidate(
    candidate: &str,
    stem_number: &HashMap<String, usize>,
    number_stem: &BTreeMap<usize, String>,
    notes: &HashMap<String, HashMap<String, Value>>,
) -> String {
    let links = regex::Regex::new(r"\[\[([^\[\]|/\n]+)\|N[0-9]+\]\]").unwrap();
    let mut out = String::new();
    for line in candidate.lines() {
        let trimmed = line.trim();
        if !["- ", "* ", "+ "].iter().any(|p| trimmed.starts_with(p)) {
            out.push_str(line);
            out.push('\n');
            continue;
        }
        // The notes this fact rests on, in either citation form.
        let mut stems: Vec<String> = links.captures_iter(trimmed).map(|c| c[1].to_owned()).collect();
        let mut unknown_number = false;
        for n in super::extract_bracket_citations(trimmed, 'N') {
            match number_stem.get(&n) {
                Some(stem) => stems.push(stem.clone()),
                None => unknown_number = true,
            }
        }
        if stems.is_empty() {
            // No citation at all: the validator says so.
            out.push_str(line);
            out.push('\n');
            continue;
        }
        if unknown_number
            || stems
                .iter()
                .any(|stem| !notes.contains_key(stem) || !stem_number.contains_key(stem))
        {
            // A note this fact rests on is gone: the fact goes with it.
            continue;
        }
        // Rewrite the citations into the short form the page is built from.
        let mut rewritten = links.replace_all(trimmed, |caps: &regex::Captures<'_>| {
            let stem = caps.get(1).map(|m| m.as_str()).unwrap_or_default();
            match stem_number.get(stem) {
                Some(n) => format!("[N{n}]"),
                None => caps[0].to_string(),
            }
        })
        .into_owned();
        rewritten = super::replace_bracket_citations(&rewritten, 'N', |n, raw| {
            match number_stem.get(&n).and_then(|stem| stem_number.get(stem)) {
                Some(k) => format!("[N{k}]"),
                None => raw.to_string(),
            }
        });
        out.push_str(&rewritten);
        out.push('\n');
    }
    out
}

/// Apply a recorded proposal to the project page: the manual section stays,
/// the change is saved in history, and the proposal file is cleared. This is
/// how a reviewed deletion takes effect without a full rebuild.
fn approve(vault: &Path, project: &str, yes: bool) -> io::Result<bool> {
    let page_path = project_page_path(vault, project);
    let review_path = page_path.with_extension("review.json");
    let raw = match fs::read(&review_path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("no recorded proposal -- run `cw wiki --project {project}` first"),
            ));
        }
        Err(e) => return Err(e),
    };
    let review: Review = serde_json::from_slice(&raw)?;
    let original = fs::read_to_string(&page_path)?;
    let folder = vault.join(project);

    // The proposal has to describe the page that is on disk now.
    if let Some(previous) = review.previous.as_deref() {
        if normalized(&super::generated_body(&original)) != normalized(previous) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "the page changed since the proposal was recorded -- run `cw wiki --project {project}` again"
                ),
            ));
        }
    }

    let notes: HashMap<String, HashMap<String, Value>> = super::project_notes(&folder)
        .into_iter()
        .chain(super::project_topic_notes(&folder))
        .map(|(stem, meta, _)| (stem, meta))
        .collect();
    let mut number_stem: BTreeMap<usize, String> = BTreeMap::new();
    let mut stem_number: HashMap<String, usize> = HashMap::new();
    for (stem, n) in &review.notes {
        number_stem.insert(*n, stem.clone());
        stem_number.insert(stem.clone(), *n);
    }
    let cleaned = clean_candidate(&review.candidate, &stem_number, &number_stem, &notes);
    if super::extract_bracket_citations(&cleaned, 'N').is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the recorded proposal cites no notes that are still there -- nothing to approve",
        ));
    }
    // The citations have to hold up; the lost facts are what the user approved.
    project_merge::validate(None, &cleaned, review.notes.len(), &HashSet::new())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    let used = super::extract_bracket_citations(&cleaned, 'N');
    let mut cited: Vec<(usize, String, HashMap<String, Value>)> = Vec::new();
    for (n, stem) in &number_stem {
        if used.contains(n) {
            if let Some(meta) = notes.get(stem) {
                cited.push((*n, stem.clone(), meta.clone()));
            }
        }
    }
    cited.sort_by_key(|(n, _, _)| *n);
    let stems: HashMap<usize, String> = cited.iter().map(|(n, s, _)| (*n, s.clone())).collect();
    let body = super::replace_bracket_citations(&cleaned, 'N', |n, raw| {
        match stems.get(&n) {
            Some(stem) => format!("[[{stem}|N{n}]]"),
            None => raw.to_string(),
        }
    });
    let read: Vec<String> = review
        .notes
        .keys()
        .filter(|stem| notes.contains_key(*stem))
        .cloned()
        .collect();
    let own = original
        .split_once(OWN_MARKER)
        .map(|(_, tail)| tail.trim_start_matches('\n'));
    let text = render_project(project, &body, &cited, own, &judge_of(&original), &read);

    println!("{project} -- approving the recorded proposal");
    println!("reason: {}", review.reason);
    history::print_changes(
        &fact_set(&super::generated_body(&original)),
        &fact_set(&cleaned),
    );
    if !yes && !confirm_prompt("Apply this proposal to the project page? [y/N] ") {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "approval cancelled",
        ));
    }
    history::publish(vault, project, &page_path, Some(&original), &text)
        .map_err(|e| io::Error::other(e.to_string()))?;
    let _ = super::write_note_index(&folder);
    append_log(vault, "project", project, "approved a recorded proposal");
    let _ = fs::remove_file(&review_path);
    println!("Approved. {project} now holds the reviewed knowledge.");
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
    let mut approving = false;
    let mut version = None;
    let mut since = None;
    let mut project = None;
    let mut dir = None;
    while let Some(arg) = args.next() {
        match arg {
            "-y" | "--yes" if (mode == "rollback" || mode == "review") && !dry_run => {
                yes = true
            }
            "--approve" if mode == "review" => approving = true,
            "--dry-run" if mode == "rollback" && !yes => dry_run = true,
            "--since" if matches!(mode, "diff" | "history") && since.is_none() => {
                let Some(seconds) = args
                    .next()
                    .filter(|s| s.is_ascii())
                    .and_then(cw_core::common::parse_since)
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
    if mode == "review" && approving && project.is_none() {
        eprintln!("cw memory review --approve: name the project to approve");
        return 2;
    }
    if mode == "review" && yes && !approving {
        eprintln!("cw memory review: -y needs --approve");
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
        } else if approving {
            approve(&vault, &name, yes).map_err(Into::into)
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
        } else if !approving {
            println!("No rejected proposals found.");
        }
    }
    status
}

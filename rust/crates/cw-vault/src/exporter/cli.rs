use std::collections::{HashMap, HashSet};
use std::env;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde_json::Value;

use cw_core::common::{confirm_prompt, parse_since, plural_word, StorePaths};
use crate::note;
use cw_core::search::DEFAULT_JUDGE;
use cw_core::stores::find_record;

use super::{
    export_unit, fresh_note, notes_state, pick_sessions, resolve_selection, resolved,
    retire_sessions, snapshot, source_root, topic_of, write_note, write_notes, ExportError,
    ExportUnit, WikiClient, API_URL, CONTENT_NOTES, CONTENT_TRANSCRIPT, TOKEN_ENV,
};

fn describe_unit(unit: &ExportUnit) -> String {
    if unit.members.len() == 1 {
        let r = &unit.members[0];
        format!("{:<8} {}  {}", r.tool, r.id, unit.title)
    } else {
        let tools = unit
            .members
            .iter()
            .map(|r| {
                let short =
                    r.id.strip_prefix("session_")
                        .or_else(|| r.id.strip_prefix("sess_"))
                        .or_else(|| r.id.strip_prefix("ses_"))
                        .unwrap_or(&r.id);
                let s8: String = short.chars().take(8).collect();
                format!("{} {s8}", r.tool)
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "{:<8} {} {}  {}  ({tools})",
            "topic",
            unit.members.len(),
            plural_word(unit.members.len(), "session", "sessions"),
            unit.title
        )
    }
}

pub struct ExportAllOpts {
    pub since: Option<String>,
    pub older_than: Option<String>,
    pub cwd: Option<String>,
    pub content: String,
    pub judge: Option<String>,
    pub dry_run: bool,
    pub yes: bool,
    pub llm_wiki: PathBuf,
    pub project_id: Option<String>,
}

pub fn export_all(
    paths: &StorePaths,
    opts: &ExportAllOpts,
    client: Option<&WikiClient>,
) -> Result<i32, ExportError> {
    let since = match opts.since.as_deref() {
        Some(raw) => Some(
            parse_since(raw)
                .ok_or_else(|| ExportError::new("--since takes a span like 30m, 12h, 7d or 2w"))?,
        ),
        None => None,
    };
    let quiet = match opts.older_than.as_deref() {
        Some(raw) => {
            let q = parse_since(raw).ok_or_else(|| {
                ExportError::new("--older-than takes a span like 30m, 12h, 7d or 2w")
            })?;
            if let Some(s) = since {
                if q >= s {
                    return Err(ExportError::new(format!(
                        "--older-than {raw} leaves nothing of --since {}",
                        opts.since.as_deref().unwrap_or("")
                    )));
                }
            }
            Some(q)
        }
        None => None,
    };

    source_root(&paths.home, &opts.llm_wiki)?;
    let cwd_path = opts.cwd.as_deref().map(Path::new);
    let (picked, skipped, empty) = pick_sessions(paths, since, cwd_path, quiet);

    let mut window = opts
        .since
        .as_deref()
        .filter(|_| since.is_some())
        .map(|s| format!(" from the last {s}"))
        .unwrap_or_default();
    if let (Some(_), Some(ot)) = (quiet, opts.older_than.as_deref()) {
        window.push_str(&format!(" quiet for {ot}"));
    }
    let scope = opts
        .cwd
        .as_deref()
        .map(|c| format!(" under {c}"))
        .unwrap_or_default();
    let sessions_in: usize = picked.iter().map(|u| u.members.len()).sum();
    let topics = picked.iter().filter(|u| u.members.len() > 1).count();
    let merged = if topics == 1 {
        ", 1 of them is a topic merging several sessions".to_string()
    } else if topics > 1 {
        format!(", {topics} of them topics merging several sessions")
    } else {
        String::new()
    };
    let recent_msg = match (quiet, opts.older_than.as_deref()) {
        (Some(_), Some(ot)) => format!("{} active within {ot}, ", skipped.recent),
        _ => String::new(),
    };
    eprintln!(
        "cw export: {} {} from {sessions_in} {}{window}{scope}{merged} \
         (skipping {} live, {recent_msg}{} under {} turns, {} tool-started, {} with no text)",
        picked.len(),
        plural_word(picked.len(), "source", "sources"),
        plural_word(sessions_in, "session", "sessions"),
        skipped.live,
        skipped.short,
        note::MIN_TURNS,
        skipped.tool,
        skipped.empty
    );

    let mut notes: HashMap<usize, (HashMap<String, Value>, String)> = HashMap::new();
    let mut need_indices: Vec<usize> = Vec::new();
    let mut vault: Option<PathBuf> = None;

    if opts.content == CONTENT_NOTES && !picked.is_empty() {
        let v = paths.resolve_vault_dir(None, "cw export").map_err(|_| {
            ExportError::new("no vault for the notes; set CW_VAULT, or pass --content transcript")
        })?;
        let state = notes_state(&v);
        for (idx, unit) in picked.iter().enumerate() {
            if let Some(got) = fresh_note(unit, &state) {
                notes.insert(idx, got);
            } else {
                need_indices.push(idx);
            }
        }
        if !need_indices.is_empty() {
            eprintln!(
                "cw export: {} of them need a note written first (one judge call each, {})",
                need_indices.len(),
                opts.judge.as_deref().unwrap_or("default judge")
            );
        }
        vault = Some(v);
    }

    if opts.dry_run {
        let need_set: HashSet<usize> = need_indices.iter().copied().collect();
        for (idx, unit) in picked.iter().enumerate() {
            let suffix = if need_set.contains(&idx) {
                "  (+note)"
            } else {
                ""
            };
            println!("{}{suffix}", describe_unit(unit));
        }
        return Ok(0);
    }

    if picked.is_empty() && empty.is_empty() {
        return Ok(0);
    }

    let calls = if need_indices.is_empty() {
        String::new()
    } else {
        format!(" after {} judge calls for notes", need_indices.len())
    };
    if !opts.yes {
        let q = format!(
            "Export up to {} {} into {}{calls}? Each new or changed one is an LLM Wiki ingest. [y/N] ",
            picked.len(),
            plural_word(picked.len(), "source", "sources"),
            opts.llm_wiki.display()
        );
        if !confirm_prompt(&q) {
            eprintln!("cw export: nothing exported (pass -y to skip this question)");
            return Ok(1);
        }
    }

    let mut exported_count = 0usize;
    let mut unchanged_count = 0usize;
    let mut failed_count = 0usize;
    let mut retired_count = 0usize;

    if !need_indices.is_empty() {
        let v = vault.as_ref().unwrap();
        let need_units: Vec<ExportUnit> = need_indices.iter().map(|&i| picked[i].clone()).collect();
        let judge_name = opts.judge.as_deref().unwrap_or(DEFAULT_JUDGE);
        let (written_notes, failed_notes) = write_notes(
            paths,
            &need_units,
            v,
            judge_name,
            opts.judge.is_some(),
            "cw export",
        );
        for (local_i, got) in written_notes {
            notes.insert(need_indices[local_i], got);
        }
        failed_count += failed_notes.len();
    }

    for (idx, unit) in picked.iter().enumerate() {
        if opts.content == CONTENT_NOTES && !notes.contains_key(&idx) {
            continue;
        }
        match export_unit(paths, &opts.llm_wiki, unit, notes.get(&idx)) {
            Ok((target, written, retired)) => {
                for path in &retired {
                    println!("retired: {}", path.display());
                    let _ = std::io::stdout().flush();
                }
                retired_count += retired.len();
                if written {
                    exported_count += 1;
                    println!("exported: {}", target.display());
                    let _ = std::io::stdout().flush();
                } else {
                    unchanged_count += 1;
                }
            }
            Err(exc) => {
                failed_count += 1;
                let r = unit.members.last().unwrap();
                eprintln!("cw export: {} {}: {exc}", r.tool, r.id);
            }
        }
    }

    match retire_sessions(paths, &opts.llm_wiki, &empty) {
        Ok(hollow) => {
            for path in &hollow {
                println!("retired: {}", path.display());
                let _ = std::io::stdout().flush();
            }
            retired_count += hollow.len();
        }
        Err(exc) => {
            eprintln!("cw export: sources of sessions with no text left in place: {exc}");
        }
    }

    let retired_msg = if retired_count > 0 {
        format!(", {retired_count} superseded sources retired")
    } else {
        String::new()
    };
    eprintln!(
        "cw export: {exported_count} exported, {unchanged_count} unchanged, {failed_count} failed{retired_msg}"
    );

    if let Some(c) = client {
        if let Err(exc) = c.rescan(&opts.llm_wiki, opts.project_id.as_deref()) {
            eprintln!("cw export: {exc}");
            eprintln!(
                "The snapshots are saved. Run the same command again once the API answers: unchanged sources are left alone and the rescan is sent."
            );
            return Ok(1);
        }
        println!(
            "LLM Wiki source rescan accepted; check the app for ingest progress. Generated wiki pages are not verified by this command."
        );
    }

    Ok(if failed_count > 0 { 1 } else { 0 })
}

const EXPORT_USAGE: &str = "\
usage: cw export [-h] [--all] [--since SPAN] [--older-than SPAN] [--cwd [DIR]]
                 [--content {notes,transcript}] [--judge JUDGE] [--dry-run]
                 [-y] --llm-wiki DIR [--rescan] [--api-url API_URL]
                 [--project-id PROJECT_ID]
                 [selection ...]";

const EXPORT_HELP: &str = "\
Export a versioned conversation to LLM Wiki

positional arguments:
  selection             row number or <tool> <session-id-or-prefix>

options:
  -h, --help            show this help message and exit
  --all                 every local session (skipping live and short ones);
                        unchanged ones are left alone
  --since SPAN          with --all: only sessions active in the last
                        30m/12h/7d/2w
  --older-than SPAN     with --all: only topics quiet for at least SPAN, so a
                        session about to be continued does not go in alone
                        first
  --cwd [DIR]           with --all: only sessions started in DIR or below
                        (default: current directory)
  --content {notes,transcript}
                        what a source holds: the session's or topic's cw note
                        (default; one is written first when missing or
                        behind), or the raw transcript
  --judge JUDGE         with --content notes: the tool that writes missing
                        notes
  --dry-run             with --all: list what would be exported
  -y, --yes             with --all: do not ask before exporting
  --llm-wiki DIR        existing LLM Wiki project folder
  --rescan              request local LLM Wiki source rescan after export
  --api-url API_URL
  --project-id PROJECT_ID
                        optional API project ID, verified against the folder";

fn export_arg_error(msg: &str) -> i32 {
    eprintln!("{EXPORT_USAGE}");
    eprintln!("cw export: error: {msg}");
    2
}

pub fn cmd_export(paths: &StorePaths, args: &[String]) -> i32 {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{EXPORT_USAGE}\n\n{EXPORT_HELP}");
        return 0;
    }

    let mut selection: Vec<String> = Vec::new();
    let mut all_flag = false;
    let mut since: Option<String> = None;
    let mut older_than: Option<String> = None;
    let mut cwd_opt: Option<String> = None;
    let mut content = CONTENT_NOTES.to_string();
    let mut judge: Option<String> = None;
    let mut dry_run = false;
    let mut yes = false;
    let mut llm_wiki: Option<String> = None;
    let mut rescan = false;
    let mut api_url = API_URL.to_string();
    let mut project_id: Option<String> = None;

    let mut i = 0usize;
    while i < args.len() {
        let a = &args[i];
        match a.as_str() {
            "--all" => {
                all_flag = true;
                i += 1;
            }
            "--dry-run" => {
                dry_run = true;
                i += 1;
            }
            "-y" | "--yes" => {
                yes = true;
                i += 1;
            }
            "--rescan" => {
                rescan = true;
                i += 1;
            }
            "--since" => {
                let Some(val) = args.get(i + 1) else {
                    return export_arg_error("argument --since: expected one argument");
                };
                since = Some(val.clone());
                i += 2;
            }
            "--older-than" => {
                let Some(val) = args.get(i + 1) else {
                    return export_arg_error("argument --older-than: expected one argument");
                };
                older_than = Some(val.clone());
                i += 2;
            }
            "--cwd" => {
                if let Some(next) = args.get(i + 1) {
                    if !next.starts_with('-') {
                        cwd_opt = Some(next.clone());
                        i += 2;
                        continue;
                    }
                }
                cwd_opt = Some(
                    env::current_dir()
                        .unwrap_or_else(|_| PathBuf::from("."))
                        .to_string_lossy()
                        .into_owned(),
                );
                i += 1;
            }
            "--content" => {
                let Some(val) = args.get(i + 1) else {
                    return export_arg_error("argument --content: expected one argument");
                };
                if val != CONTENT_NOTES && val != CONTENT_TRANSCRIPT {
                    return export_arg_error(&format!(
                        "argument --content: invalid choice: '{val}' (choose from 'notes', 'transcript')"
                    ));
                }
                content = val.clone();
                i += 2;
            }
            "--judge" => {
                let Some(val) = args.get(i + 1) else {
                    return export_arg_error("argument --judge: expected one argument");
                };
                judge = Some(val.clone());
                i += 2;
            }
            "--llm-wiki" => {
                let Some(val) = args.get(i + 1) else {
                    return export_arg_error("argument --llm-wiki: expected one argument");
                };
                llm_wiki = Some(val.clone());
                i += 2;
            }
            "--api-url" => {
                let Some(val) = args.get(i + 1) else {
                    return export_arg_error("argument --api-url: expected one argument");
                };
                api_url = val.clone();
                i += 2;
            }
            "--project-id" => {
                let Some(val) = args.get(i + 1) else {
                    return export_arg_error("argument --project-id: expected one argument");
                };
                project_id = Some(val.clone());
                i += 2;
            }
            _ if a.starts_with('-') => {
                return export_arg_error(&format!("unrecognized arguments: {a}"));
            }
            _ => {
                selection.push(a.clone());
                i += 1;
            }
        }
    }

    let Some(wiki_raw) = llm_wiki else {
        return export_arg_error("the following arguments are required: --llm-wiki");
    };
    if project_id.is_some() && !rescan {
        return export_arg_error("--project-id requires --rescan");
    }
    if all_flag && !selection.is_empty() {
        return export_arg_error(
            "--all picks the sessions itself; drop the row/session, or drop --all",
        );
    }
    if !all_flag {
        if selection.is_empty() {
            return export_arg_error(
                "select a row number or <tool> <session-id-or-prefix>, or pass --all",
            );
        }
        let mut bad = Vec::new();
        if since.is_some() {
            bad.push("--since");
        }
        if older_than.is_some() {
            bad.push("--older-than");
        }
        if cwd_opt.is_some() {
            bad.push("--cwd");
        }
        if dry_run {
            bad.push("--dry-run");
        }
        if yes {
            bad.push("-y");
        }
        if !bad.is_empty() {
            return export_arg_error(&format!("{} only applies with --all", bad.join(", ")));
        }
    }

    let token = env::var(TOKEN_ENV).unwrap_or_default();

    if all_flag {
        let client = if rescan && !dry_run {
            match WikiClient::new(&api_url, &token) {
                Ok(c) => Some(c),
                Err(exc) => {
                    eprintln!("cw export: {exc}");
                    return 1;
                }
            }
        } else {
            None
        };
        let opts = ExportAllOpts {
            since,
            older_than,
            cwd: cwd_opt,
            content,
            judge,
            dry_run,
            yes,
            llm_wiki: PathBuf::from(wiki_raw),
            project_id,
        };
        return match export_all(paths, &opts, client.as_ref()) {
            Ok(rc) => rc,
            Err(exc) => {
                eprintln!("cw export: {exc}");
                1
            }
        };
    }

    let wiki_path = PathBuf::from(&wiki_raw);
    let mut target: Option<PathBuf> = None;
    let res = (|| -> Result<(), ExportError> {
        let (tool, sid) = resolve_selection(paths, &selection)?;
        let client = if rescan {
            Some(WikiClient::new(&api_url, &token)?)
        } else {
            None
        };
        let mut unit = topic_of(paths, &tool, &sid);
        if let Some(ref u) = unit {
            if u.members.len() > 1 {
                eprintln!(
                    "cw export: {tool} {sid} continues or is continued by {} other sessions; exporting the topic \"{}\" as one source",
                    u.members.len() - 1,
                    u.title
                );
            }
        }
        let mut got: Option<(HashMap<String, Value>, String)> = None;
        if content == CONTENT_NOTES {
            source_root(&paths.home, &wiki_path)?;
            if unit.is_none() {
                let rec = find_record(paths, &tool, &sid)
                    .ok_or_else(|| ExportError::new("session no longer exists"))?;
                let (title, _) = resolved(paths, &rec);
                unit = Some(ExportUnit {
                    members: vec![rec],
                    title: if title.is_empty() { sid.clone() } else { title },
                    cwds: vec![],
                    turns: vec![],
                });
            }
            let v = paths.resolve_vault_dir(None, "cw export").map_err(|_| {
                ExportError::new(
                    "no vault for the notes; set CW_VAULT, or pass --content transcript",
                )
            })?;
            let u = unit.as_ref().unwrap();
            let state = notes_state(&v);
            got = fresh_note(u, &state);
            if got.is_none() {
                eprintln!("cw export: writing the note first (one judge call)");
                let (written_got, path) = write_note(
                    paths,
                    u,
                    &v,
                    judge.as_deref().unwrap_or(DEFAULT_JUDGE),
                    judge.is_some(),
                )?;
                note::index_folders_of(std::slice::from_ref(&path));
                eprintln!("noted: {}", path.display());
                got = Some(written_got);
            }
        }

        let (t, created, retired) =
            if got.is_some() || unit.as_ref().is_some_and(|u| u.members.len() > 1) {
                export_unit(paths, &wiki_path, unit.as_ref().unwrap(), got.as_ref())?
            } else {
                let (t, c) = snapshot(paths, &wiki_path, &tool, &sid, None)?;
                (t, c, Vec::new())
            };
        target = Some(t.clone());
        for p in retired {
            println!("retired: {}", p.display());
        }
        println!(
            "{}: {}",
            if created { "exported" } else { "unchanged" },
            t.display()
        );
        if let Some(c) = client {
            c.rescan(&wiki_path, project_id.as_deref())?;
            println!(
                "LLM Wiki source rescan accepted; check the app for ingest progress. Generated wiki pages are not verified by this command."
            );
        }
        Ok(())
    })();

    if let Err(exc) = res {
        eprintln!("cw export: {exc}");
        if target.is_some() {
            eprintln!(
                "The local snapshot is saved. Import it in LLM Wiki, or retry --rescan with a compatible API and its matching token."
            );
        }
        return 1;
    }
    0
}


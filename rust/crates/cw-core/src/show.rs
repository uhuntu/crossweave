use std::env;
use std::io::{IsTerminal, Write};
use std::process::{Command, Stdio};

use crate::cache::{listing_age_warning, read_list_cache};
use crate::common::{plural_word, StorePaths, TOOLS};
use crate::render::py_repr;
use crate::stores::{resolve_tool, session_handoff_details};

pub fn cmd_show(paths: &StorePaths, args: &[String]) -> i32 {
    let (tool, sid, extra_home): (String, String, Option<String>) =
        if args.len() == 1 && !args[0].is_empty() && args[0].bytes().all(|b| b.is_ascii_digit()) {
            let cache = read_list_cache(&paths.list_cache_file);
            let n = args[0].parse::<usize>().unwrap_or(0);
            if cache.is_empty() || n < 1 || n > cache.len() {
                eprintln!("cw show: row unavailable -- run `cw sessions` first");
                return 1;
            }
            listing_age_warning(&paths.list_cache_file);
            let record = &cache[n - 1];
            if let Some(ref machine) = record.machine {
                eprintln!("cw show: session lives on {machine} -- view it there");
                return 1;
            }
            (
                record.tool.clone(),
                record.id.clone(),
                record.extra_home.clone(),
            )
        } else if args.len() == 2 && TOOLS.contains(&args[0].as_str()) {
            let tool = &args[0];
            let prefix = &args[1];
            let hits = resolve_tool(paths, tool, prefix);
            if hits.len() != 1 {
                eprintln!(
                    "cw show: {} {} match {}; use a unique session ID",
                    hits.len(),
                    plural_word(hits.len(), "session", "sessions"),
                    py_repr(prefix)
                );
                return 1;
            }
            (tool.clone(), hits[0].clone(), None)
        } else {
            eprintln!("Usage: cw show <N> | cw show <tool> <session-id-or-prefix>");
            return 1;
        };

    if !TOOLS.contains(&tool.as_str()) {
        eprintln!("cw show: {tool} is no longer supported -- refresh the session list");
        return 1;
    }

    let eff_paths = paths.with_extra_home(extra_home.as_deref());
    let Some((_, mut transcript)) = session_handoff_details(&eff_paths, &tool, &sid) else {
        eprintln!("cw show: session transcript unavailable");
        return 1;
    };

    let from_hdr = format!("# Crossweave handoff from {tool}");
    let show_hdr = format!("# {tool} conversation");
    if let Some(pos) = transcript.find(&from_hdr) {
        transcript.replace_range(pos..pos + from_hdr.len(), &show_hdr);
    }

    if std::io::stdout().is_terminal() {
        page_text(&transcript);
    } else {
        let mut stdout = std::io::stdout().lock();
        let _ = stdout.write_all(transcript.as_bytes());
    }
    0
}

fn page_text(text: &str) {
    let pager_cmd = env::var("PAGER")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let candidates: Vec<Vec<String>> = if let Some(p) = pager_cmd {
        let parts: Vec<String> = p.split_whitespace().map(ToString::to_string).collect();
        vec![parts]
    } else if cfg!(windows) {
        vec![vec!["more".to_string()]]
    } else {
        vec![
            vec!["less".to_string(), "-R".to_string()],
            vec!["more".to_string()],
        ]
    };

    for cmd in candidates {
        if cmd.is_empty() {
            continue;
        }
        if let Ok(mut child) = Command::new(&cmd[0])
            .args(&cmd[1..])
            .stdin(Stdio::piped())
            .spawn()
        {
            if let Some(mut stdin) = child.stdin.take() {
                let _ = stdin.write_all(text.as_bytes());
            }
            let _ = child.wait();
            return;
        }
    }

    let mut stdout = std::io::stdout().lock();
    let _ = stdout.write_all(text.as_bytes());
}

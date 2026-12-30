use std::collections::HashMap;
#[cfg(feature = "machines")]
use std::collections::HashSet;
use std::env;
use std::io::Write;
use std::path::Path;

use crate::cache::write_list_cache;
use crate::color::ColorConfig;
use crate::common::{relative_time, same_path, StorePaths, TOOLS};
#[cfg(feature = "machines")]
use crate::machines::{
    pull_remote_indexes, read_remote_indexes, remembered_indexes, remote_sessions, write_own_index,
};
use crate::model::{list_cache_entry, LightRecord, ListCacheEntry, RemoteSession, ResolvedRow};
use crate::render::{py_repr, render_rows, RenderOptions};
use crate::stores::{
    claude, gather_light_records, is_tool_started_row, link_groups, resolve_row_at,
};

pub const DEFAULT_LIST_LIMIT: &str = "15";

#[derive(Debug, Clone)]
pub struct ListArgs {
    pub limit: Option<usize>,
    pub tool_filter: Option<String>,
    pub home_filter: Option<String>,
    pub cwd_filter: bool,
    pub show_all: bool,
    pub with_machines: bool,
    pub machine_targets: Vec<String>,
    pub json: bool,
}

impl Default for ListArgs {
    fn default() -> Self {
        Self {
            limit: Some(20),
            tool_filter: None,
            home_filter: None,
            cwd_filter: false,
            show_all: false,
            with_machines: false,
            machine_targets: Vec::new(),
            json: false,
        }
    }
}

pub fn default_list_limit() -> String {
    let raw = env::var("CW_LIMIT").unwrap_or_default();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return DEFAULT_LIST_LIMIT.to_string();
    }
    if trimmed.eq_ignore_ascii_case("all") {
        return "all".to_string();
    }
    if !trimmed.is_empty()
        && trimmed.bytes().all(|b| b.is_ascii_digit())
        && trimmed.parse::<usize>().is_ok_and(|n| n > 0)
    {
        return trimmed.to_ascii_lowercase();
    }
    eprintln!(
        "cw: ignoring CW_LIMIT={} (expected a positive number or 'all')",
        py_repr(trimmed)
    );
    DEFAULT_LIST_LIMIT.to_string()
}

pub fn parse_list_args(args: &[String]) -> Result<ListArgs, String> {
    let mut out = ListArgs::default();
    let mut i = 0usize;
    while i < args.len() {
        let a = &args[i];
        match a.as_str() {
            "--limit" => {
                let Some(raw) = args.get(i + 1) else {
                    return Err(format!("cw sessions: {a} requires a value"));
                };
                if raw == "all" {
                    out.limit = None;
                } else {
                    let parsed = raw.parse::<usize>().map_err(|_| {
                        format!("cw sessions: --limit expects a number or 'all', got '{raw}'")
                    })?;
                    out.limit = Some(parsed);
                }
                i += 2;
            }
            "--tool" => {
                let Some(val) = args.get(i + 1) else {
                    return Err(format!("cw sessions: {a} requires a value"));
                };
                if !TOOLS.contains(&val.as_str()) {
                    return Err(format!(
                        "cw sessions: --tool must be one of {}",
                        TOOLS.join(", ")
                    ));
                }
                out.tool_filter = Some(val.clone());
                i += 2;
            }
            "--home" => {
                let Some(val) = args.get(i + 1) else {
                    return Err(format!("cw sessions: {a} requires a value"));
                };
                out.home_filter = Some(val.clone());
                i += 2;
            }
            "--cwd" => {
                out.cwd_filter = true;
                i += 1;
            }
            "--all" => {
                out.show_all = true;
                i += 1;
            }
            "--json" => {
                out.json = true;
                i += 1;
            }
            "--machines" => {
                if !cfg!(feature = "machines") {
                    return Err(
                        "cw sessions: --machines requires a build with the 'machines' feature"
                            .to_string(),
                    );
                }
                out.with_machines = true;
                i += 1;
                while i < args.len() && !args[i].starts_with('-') {
                    out.machine_targets.push(args[i].clone());
                    i += 1;
                }
            }
            _ => return Err(format!("cw sessions: unknown option '{a}'")),
        }
    }
    Ok(out)
}

pub fn matches_home(record: &LightRecord, home_filter: &str, primary_home: &Path) -> bool {
    let eh = record.extra_home.as_deref();
    let low = home_filter.to_ascii_lowercase();
    if matches!(low.as_str(), "local" | "primary" | "~") {
        return eh.is_none();
    }
    let expanded = crate::common::expand_user_path(home_filter, primary_home);
    if expanded.is_dir() {
        let target = std::fs::canonicalize(&expanded).unwrap_or(expanded);
        let primary_real =
            std::fs::canonicalize(primary_home).unwrap_or_else(|_| primary_home.to_path_buf());
        if target == primary_real {
            return eh.is_none();
        }
        let Some(eh_str) = eh else {
            return false;
        };
        let eh_real =
            std::fs::canonicalize(eh_str).unwrap_or_else(|_| Path::new(eh_str).to_path_buf());
        return eh_real == target || eh_real.starts_with(&target);
    }
    let Some(eh_str) = eh else {
        return false;
    };
    eh_str.to_ascii_lowercase().contains(&low)
}

pub fn run_list<W: Write>(
    out: &mut W,
    paths: &StorePaths,
    parsed: &ListArgs,
    color: ColorConfig,
    now: f64,
) -> std::io::Result<()> {
    let eff_paths = paths.with_extra_home(parsed.home_filter.as_deref());
    #[cfg(feature = "machines")]
    let publish = eff_paths.machines_dir.is_dir();
    #[cfg(not(feature = "machines"))]
    let publish = false;
    let mut light = gather_light_records(
        &eff_paths,
        if publish {
            None
        } else {
            parsed.tool_filter.as_deref()
        },
        parsed.show_all,
    );
    #[cfg(feature = "machines")]
    if publish {
        write_own_index(&eff_paths, &light);
    }

    if let Some(ref tf) = parsed.tool_filter {
        light.retain(|r| &r.tool == tf);
    }
    if let Some(ref hf) = parsed.home_filter {
        light.retain(|r| matches_home(r, hf, &eff_paths.home));
    }

    light.sort_by(|a, b| b.ts.partial_cmp(&a.ts).unwrap_or(std::cmp::Ordering::Equal));

    if parsed.cwd_filter {
        let cwd = env::current_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        light.retain(|r| same_path(r.cwd.as_deref(), Some(&cwd)));
    }

    let fold = parsed.limit.is_some();
    let light_refs: Vec<&LightRecord> = light.iter().collect();
    let group: HashMap<(String, String), usize> = if fold {
        link_groups(&eff_paths, &light_refs)
    } else {
        HashMap::new()
    };

    let mut rows: Vec<ResolvedRow> = Vec::new();
    let mut sources: HashMap<String, LightRecord> = HashMap::new();
    let mut head_of: HashMap<usize, ResolvedRow> = HashMap::new();

    for r in &light {
        if !parsed.show_all && r.tool == "claude" {
            if let Some(ref p) = r.path {
                if claude::is_empty(p) {
                    continue;
                }
            }
        }
        let g = group.get(&(r.tool.clone(), r.id.clone())).copied();
        if let Some(gid) = g {
            if head_of.contains_key(&gid) {
                continue;
            }
        }
        let row = resolve_row_at(&eff_paths, r, now);
        if !parsed.show_all && is_tool_started_row(&eff_paths, &row, Some(r)) {
            continue;
        }
        sources.insert(row.full_id.clone(), r.clone());
        if let Some(gid) = g {
            head_of.insert(gid, row.clone());
        }
        rows.push(row);
        if let Some(lim) = parsed.limit {
            if rows.len() >= lim {
                break;
            }
        }
    }

    let mut members_of: HashMap<usize, Vec<&LightRecord>> = HashMap::new();
    for r in &light {
        if let Some(&gid) = group.get(&(r.tool.clone(), r.id.clone())) {
            if head_of.contains_key(&gid) {
                members_of.entry(gid).or_default().push(r);
            }
        }
    }

    let mut folded: HashMap<String, Vec<ResolvedRow>> = HashMap::new();
    for (gid, head) in &head_of {
        let mut members = vec![head.clone()];
        if let Some(recs) = members_of.get(gid) {
            for r in recs {
                if r.id == head.full_id {
                    continue;
                }
                if !parsed.show_all && r.tool == "claude" {
                    if let Some(ref p) = r.path {
                        if claude::is_empty(p) {
                            continue;
                        }
                    }
                }
                members.push(ResolvedRow {
                    tool: r.tool.clone(),
                    full_id: r.id.clone(),
                    when: relative_time(r.ts, now),
                    short_id: ResolvedRow::short_id_for(&r.id),
                    cwd: r.cwd.clone().unwrap_or_else(|| "?".to_string()),
                    title: String::new(),
                });
                sources.entry(r.id.clone()).or_insert_with(|| (*r).clone());
            }
        }
        if members.len() > 1 {
            folded.insert(head.full_id.clone(), members);
        }
    }

    let mut remotes: Vec<RemoteSession> = Vec::new();
    #[cfg(feature = "machines")]
    {
        if parsed.with_machines {
            let mut indexes = read_remote_indexes(&eff_paths, now);
            if !parsed.machine_targets.is_empty() {
                let empty = HashSet::new();
                indexes.extend(pull_remote_indexes(
                    &eff_paths,
                    &parsed.machine_targets,
                    15,
                    "cw sessions",
                    &empty,
                ));
            } else {
                let skip: HashSet<String> = indexes.iter().map(|i| i.machine.clone()).collect();
                indexes.extend(remembered_indexes(&eff_paths, "cw sessions", &skip));
            }
            if !indexes.is_empty() {
                let local_keys: HashSet<(String, String)> = light
                    .iter()
                    .map(|r| (r.tool.clone(), r.id.clone()))
                    .collect();
                remotes = remote_sessions(&indexes, &local_keys);
            }
        }
    }

    let mut hidden_remote = 0usize;
    if let Some(lim) = parsed.limit {
        if remotes.len() > lim {
            hidden_remote = remotes.len() - lim;
            remotes.truncate(lim);
        }
    }

    let mut cache_entries: Vec<ListCacheEntry> = rows
        .iter()
        .map(|r| {
            let mems = folded.get(&r.full_id).map(Vec::as_slice);
            let eh = sources
                .get(&r.full_id)
                .and_then(|s| s.extra_home.as_deref());
            list_cache_entry(r, mems, eh)
        })
        .collect();
    for s in &remotes {
        cache_entries.push(ListCacheEntry {
            tool: s.tool.clone(),
            id: s.id.clone(),
            cwd: None,
            title: None,
            when: None,
            extra_home: None,
            topic_members: None,
            machine: Some(s.machine.clone()),
            ssh: s.ssh.clone(),
        });
    }

    if parsed.json {
        if rows.is_empty() && remotes.is_empty() {
            writeln!(out, "[]")?;
            return Ok(());
        }
        let body = serde_json::to_string(&cache_entries).map_err(std::io::Error::other)?;
        writeln!(out, "{body}")?;
        return Ok(());
    }

    if rows.is_empty() && remotes.is_empty() {
        let empty_opts = RenderOptions {
            paths: &eff_paths,
            sources: Some(&sources),
            folded: None,
            start: 1,
            notes: None,
            full_notes: false,
            notes_label: "WHY",
            color,
        };
        render_rows(out, &rows, &empty_opts)?;
        if parsed.cwd_filter {
            writeln!(
                out,
                "no sessions in this directory yet -- `cw sessions` lists every directory"
            )?;
        }
        return Ok(());
    }

    write_list_cache(&eff_paths.list_cache_file, &cache_entries);

    if !rows.is_empty() {
        let opts = RenderOptions {
            paths: &eff_paths,
            sources: Some(&sources),
            folded: Some(&folded),
            start: 1,
            notes: None,
            full_notes: false,
            notes_label: "WHY",
            color,
        };
        render_rows(out, &rows, &opts)?;
    }

    if !remotes.is_empty() {
        if !rows.is_empty() {
            writeln!(out)?;
        }
        writeln!(out, "on other machines:")?;
        let remote_rows: Vec<ResolvedRow> = remotes
            .iter()
            .map(|s| ResolvedRow {
                tool: s.tool.clone(),
                full_id: s.id.clone(),
                when: relative_time(s.ts, now),
                short_id: ResolvedRow::short_id_for(&s.id),
                cwd: s.cwd.clone(),
                title: s.title.clone(),
            })
            .collect();
        let remote_notes: HashMap<(String, String), String> = remotes
            .iter()
            .map(|s| ((s.tool.clone(), s.id.clone()), s.machine.clone()))
            .collect();
        let r_opts = RenderOptions {
            paths: &eff_paths,
            sources: None,
            folded: None,
            start: rows.len() + 1,
            notes: Some(&remote_notes),
            full_notes: false,
            notes_label: "MACHINE",
            color,
        };
        render_rows(out, &remote_rows, &r_opts)?;
        if hidden_remote > 0 {
            let noun = if hidden_remote == 1 {
                "session"
            } else {
                "sessions"
            };
            writeln!(
                out,
                "... and {hidden_remote} more remote {noun} not shown -- `cw sessions --machines --limit all` lists every one."
            )?;
        }
    }

    Ok(())
}

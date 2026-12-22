//! Unified trait and registry for every supported session store.
//!
//! Adding a new tool means implementing [`ToolStore`] (every method is required,
//! so the compiler catches missing capabilities such as handoff detection or
//! title resolution) and registering it in [`ALL_STORES`].

use std::path::PathBuf;

use crate::common::StorePaths;
use crate::model::LightRecord;

use super::{
    agy, claude, codex, count_turns_in_file, handoff_source_from_path, kimi, kiro,
    last_message_from_file, mcode, opencode, parse_handoff_seed, preview_text, step, zcode,
};

pub type HandoffDetails = (Option<String>, Vec<(String, String)>);

pub trait ToolStore: Sync {
    fn name(&self) -> &'static str;
    fn light_records(&self, paths: &StorePaths, show_all: bool) -> Vec<LightRecord>;
    fn resolve(&self, paths: &StorePaths, prefix: &str) -> Vec<String>;
    fn session_cwd(&self, paths: &StorePaths, sid: &str) -> Option<String>;
    fn find_record(&self, paths: &StorePaths, sid: &str) -> Option<LightRecord>;
    fn snippet(&self, paths: &StorePaths, r: &LightRecord) -> String;
    fn handoff_source(&self, paths: &StorePaths, r: &LightRecord) -> Option<(String, String)>;
    fn title_and_cwd(&self, paths: &StorePaths, r: &LightRecord) -> (String, Option<String>);
    fn has_user_title(&self, paths: &StorePaths, r: &LightRecord) -> bool;
    fn has_stored_topic_title(&self, r: &LightRecord) -> bool;
    fn session_turns(&self, paths: &StorePaths, r: &LightRecord) -> Option<usize>;
    fn session_last_message(&self, paths: &StorePaths, r: &LightRecord) -> Option<String>;
    fn session_messages(&self, paths: &StorePaths, r: &LightRecord) -> Vec<(String, String)>;
    fn handoff_details(&self, paths: &StorePaths, sid: &str) -> Option<HandoffDetails>;
}

fn direct_preview(last: Option<String>) -> Option<String> {
    let text = last?;
    let p = preview_text(&text);
    (!p.is_empty()).then_some(p)
}

fn stored_title_or_placeholder(r: &LightRecord) -> String {
    r.title
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("(no title)")
        .to_string()
}

struct ClaudeStore;
struct CodexStore;
struct KimiStore;
struct StepStore;
struct PiStore;
struct OpencodeStore;
struct ZcodeStore;
struct AgyStore;
struct KiroStore;
struct McodeStore;

impl ToolStore for ClaudeStore {
    fn name(&self) -> &'static str {
        "claude"
    }
    fn light_records(&self, paths: &StorePaths, _show_all: bool) -> Vec<LightRecord> {
        claude::light_records(paths)
    }
    fn resolve(&self, paths: &StorePaths, prefix: &str) -> Vec<String> {
        claude::resolve(paths, prefix)
    }
    fn session_cwd(&self, paths: &StorePaths, sid: &str) -> Option<String> {
        claude::session_cwd(paths, sid)
    }
    fn find_record(&self, paths: &StorePaths, sid: &str) -> Option<LightRecord> {
        claude::light_records(paths)
            .into_iter()
            .find(|r| r.id == sid)
    }
    fn snippet(&self, _paths: &StorePaths, r: &LightRecord) -> String {
        r.path
            .as_deref()
            .map(|p| claude::snippet(p, 12, 800))
            .unwrap_or_default()
    }
    fn handoff_source(&self, _paths: &StorePaths, r: &LightRecord) -> Option<(String, String)> {
        let path = r.path.as_deref()?;
        handoff_source_from_path(path, "claude")
    }
    fn title_and_cwd(&self, _paths: &StorePaths, r: &LightRecord) -> (String, Option<String>) {
        if let Some(ref p) = r.path {
            claude::title_and_cwd(p, r.cwd.as_deref())
        } else {
            ("(no title)".to_string(), r.cwd.clone())
        }
    }
    fn has_user_title(&self, _paths: &StorePaths, r: &LightRecord) -> bool {
        r.path.as_deref().and_then(claude::custom_title).is_some()
    }
    fn has_stored_topic_title(&self, _r: &LightRecord) -> bool {
        false
    }
    fn session_turns(&self, _paths: &StorePaths, r: &LightRecord) -> Option<usize> {
        count_turns_in_file(r.path.as_deref()?, b"\"type\":\"user\"", Some(b"\"tool_result\""))
    }
    fn session_last_message(&self, _paths: &StorePaths, r: &LightRecord) -> Option<String> {
        last_message_from_file(r.path.as_deref()?, "claude")
    }
    fn session_messages(&self, _paths: &StorePaths, r: &LightRecord) -> Vec<(String, String)> {
        r.path
            .as_deref()
            .map(claude::handoff_messages)
            .unwrap_or_default()
    }
    fn handoff_details(&self, paths: &StorePaths, sid: &str) -> Option<HandoffDetails> {
        let rec = claude::light_records(paths)
            .into_iter()
            .find(|r| r.id == sid)?;
        let path = rec.path?;
        let (_, cwd) = claude::title_and_cwd(&path, rec.cwd.as_deref());
        Some((cwd, claude::handoff_messages(&path)))
    }
}

impl ToolStore for CodexStore {
    fn name(&self) -> &'static str {
        "codex"
    }
    fn light_records(&self, paths: &StorePaths, _show_all: bool) -> Vec<LightRecord> {
        codex::light_records(paths)
    }
    fn resolve(&self, paths: &StorePaths, prefix: &str) -> Vec<String> {
        codex::resolve(paths, prefix)
    }
    fn session_cwd(&self, paths: &StorePaths, sid: &str) -> Option<String> {
        codex::rollout_path(paths, sid).and_then(|p| codex::cwd_from_path(&p))
    }
    fn find_record(&self, paths: &StorePaths, sid: &str) -> Option<LightRecord> {
        let (mut path_idx, extra_map) = codex::build_path_index(paths);
        let path = path_idx.remove(sid)?;
        let title = codex::thread_names(paths).remove(sid).flatten();
        let mut rec = LightRecord::new("codex", sid.to_string(), 0.0);
        rec.cwd = codex::cwd_from_path(&path);
        rec.path = Some(path);
        rec.title = title;
        rec.extra_home = extra_map.get(sid).cloned();
        Some(rec)
    }
    fn snippet(&self, paths: &StorePaths, r: &LightRecord) -> String {
        codex::rollout_snippet(paths, &r.id, r.path.as_deref(), 12, 800)
    }
    fn handoff_source(&self, paths: &StorePaths, r: &LightRecord) -> Option<(String, String)> {
        let path = r.path.clone().or_else(|| codex::rollout_path(paths, &r.id))?;
        handoff_source_from_path(&path, "codex")
    }
    fn title_and_cwd(&self, paths: &StorePaths, r: &LightRecord) -> (String, Option<String>) {
        let t = r
            .title
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| {
                r.path
                    .as_deref()
                    .map(codex::rollout_title)
                    .or_else(|| codex::rollout_path(paths, &r.id).map(|p| codex::rollout_title(&p)))
                    .unwrap_or_else(|| "(no title)".to_string())
            });
        let c = r
            .cwd
            .clone()
            .or_else(|| r.path.as_deref().and_then(codex::cwd_from_path))
            .or_else(|| codex::rollout_path(paths, &r.id).and_then(|p| codex::cwd_from_path(&p)));
        (t, c)
    }
    fn has_user_title(&self, _paths: &StorePaths, _r: &LightRecord) -> bool {
        false
    }
    fn has_stored_topic_title(&self, r: &LightRecord) -> bool {
        r.title.as_deref().is_some_and(|s| !s.is_empty())
    }
    fn session_turns(&self, _paths: &StorePaths, r: &LightRecord) -> Option<usize> {
        count_turns_in_file(r.path.as_deref()?, b"\"role\":\"user\"", None)
    }
    fn session_last_message(&self, paths: &StorePaths, r: &LightRecord) -> Option<String> {
        let path = r.path.clone().or_else(|| codex::rollout_path(paths, &r.id))?;
        last_message_from_file(&path, "codex")
    }
    fn session_messages(&self, paths: &StorePaths, r: &LightRecord) -> Vec<(String, String)> {
        r.path
            .clone()
            .or_else(|| codex::rollout_path(paths, &r.id))
            .as_deref()
            .map(codex::handoff_messages)
            .unwrap_or_default()
    }
    fn handoff_details(&self, paths: &StorePaths, sid: &str) -> Option<HandoffDetails> {
        let path = codex::rollout_path(paths, sid)?;
        let cwd = codex::cwd_from_path(&path);
        Some((cwd, codex::handoff_messages(&path)))
    }
}

impl ToolStore for KimiStore {
    fn name(&self) -> &'static str {
        "kimi"
    }
    fn light_records(&self, paths: &StorePaths, show_all: bool) -> Vec<LightRecord> {
        kimi::light_records(paths, show_all)
    }
    fn resolve(&self, paths: &StorePaths, prefix: &str) -> Vec<String> {
        kimi::resolve(paths, prefix)
    }
    fn session_cwd(&self, paths: &StorePaths, sid: &str) -> Option<String> {
        kimi::session_cwd(paths, sid)
    }
    fn find_record(&self, paths: &StorePaths, sid: &str) -> Option<LightRecord> {
        kimi::record_by_id(paths, sid)
    }
    fn snippet(&self, _paths: &StorePaths, r: &LightRecord) -> String {
        r.dir
            .as_deref()
            .map(|d| kimi::snippet(d, 12, 800))
            .unwrap_or_default()
    }
    fn handoff_source(&self, _paths: &StorePaths, r: &LightRecord) -> Option<(String, String)> {
        let path: PathBuf = r
            .path
            .clone()
            .or_else(|| r.dir.as_deref().map(kimi::wire_path))?;
        handoff_source_from_path(&path, "kimi")
    }
    fn title_and_cwd(&self, _paths: &StorePaths, r: &LightRecord) -> (String, Option<String>) {
        let t = r
            .dir
            .as_deref()
            .map(kimi::title)
            .unwrap_or_else(|| "(no title)".to_string());
        (t, r.cwd.clone())
    }
    fn has_user_title(&self, _paths: &StorePaths, r: &LightRecord) -> bool {
        r.dir.as_deref().is_some_and(kimi::has_custom_title)
    }
    fn has_stored_topic_title(&self, _r: &LightRecord) -> bool {
        false
    }
    fn session_turns(&self, _paths: &StorePaths, r: &LightRecord) -> Option<usize> {
        let path = r.dir.as_deref().map(kimi::wire_path)?;
        count_turns_in_file(&path, b"\"turn.prompt\"", None)
    }
    fn session_last_message(&self, _paths: &StorePaths, r: &LightRecord) -> Option<String> {
        let path = r
            .path
            .clone()
            .or_else(|| r.dir.as_deref().map(kimi::wire_path))?;
        last_message_from_file(&path, "kimi")
    }
    fn session_messages(&self, _paths: &StorePaths, r: &LightRecord) -> Vec<(String, String)> {
        r.dir
            .as_deref()
            .map(kimi::handoff_messages)
            .unwrap_or_default()
    }
    fn handoff_details(&self, paths: &StorePaths, sid: &str) -> Option<HandoffDetails> {
        let rec = kimi::record_by_id(paths, sid)?;
        let dir = rec.dir?;
        Some((rec.cwd, kimi::handoff_messages(&dir)))
    }
}

impl ToolStore for StepStore {
    fn name(&self) -> &'static str {
        "step"
    }
    fn light_records(&self, paths: &StorePaths, show_all: bool) -> Vec<LightRecord> {
        step::step_light_records(paths, show_all)
    }
    fn resolve(&self, paths: &StorePaths, prefix: &str) -> Vec<String> {
        step::step_resolve(paths, prefix)
    }
    fn session_cwd(&self, paths: &StorePaths, sid: &str) -> Option<String> {
        step::step_session_cwd(paths, sid)
    }
    fn find_record(&self, paths: &StorePaths, sid: &str) -> Option<LightRecord> {
        step::step_light_records(paths, true)
            .into_iter()
            .find(|r| r.id == sid)
    }
    fn snippet(&self, _paths: &StorePaths, r: &LightRecord) -> String {
        r.path
            .as_deref()
            .map(|p| step::step_snippet(p, 12, 800))
            .unwrap_or_default()
    }
    fn handoff_source(&self, _paths: &StorePaths, r: &LightRecord) -> Option<(String, String)> {
        handoff_source_from_path(r.path.as_deref()?, "step")
    }
    fn title_and_cwd(&self, _paths: &StorePaths, r: &LightRecord) -> (String, Option<String>) {
        let t = r
            .path
            .as_deref()
            .map(step::step_title_with_name)
            .unwrap_or_else(|| "(no title)".to_string());
        (t, r.cwd.clone())
    }
    fn has_user_title(&self, _paths: &StorePaths, r: &LightRecord) -> bool {
        r.path
            .as_deref()
            .and_then(step::step_display_name)
            .is_some()
    }
    fn has_stored_topic_title(&self, _r: &LightRecord) -> bool {
        false
    }
    fn session_turns(&self, _paths: &StorePaths, r: &LightRecord) -> Option<usize> {
        count_turns_in_file(r.path.as_deref()?, b"\"role\":\"user\"", None)
    }
    fn session_last_message(&self, _paths: &StorePaths, r: &LightRecord) -> Option<String> {
        last_message_from_file(r.path.as_deref()?, "step")
    }
    fn session_messages(&self, _paths: &StorePaths, r: &LightRecord) -> Vec<(String, String)> {
        r.path
            .as_deref()
            .map(step::step_handoff_messages)
            .unwrap_or_default()
    }
    fn handoff_details(&self, paths: &StorePaths, sid: &str) -> Option<HandoffDetails> {
        let rec = step::step_light_records(paths, true)
            .into_iter()
            .find(|r| r.id == sid)?;
        let path = rec.path?;
        Some((rec.cwd, step::step_handoff_messages(&path)))
    }
}

impl ToolStore for PiStore {
    fn name(&self) -> &'static str {
        "pi"
    }
    fn light_records(&self, paths: &StorePaths, show_all: bool) -> Vec<LightRecord> {
        step::pi_light_records(paths, show_all)
    }
    fn resolve(&self, paths: &StorePaths, prefix: &str) -> Vec<String> {
        step::pi_resolve(paths, prefix)
    }
    fn session_cwd(&self, paths: &StorePaths, sid: &str) -> Option<String> {
        step::pi_session_cwd(paths, sid)
    }
    fn find_record(&self, paths: &StorePaths, sid: &str) -> Option<LightRecord> {
        step::pi_light_records(paths, true)
            .into_iter()
            .find(|r| r.id == sid)
    }
    fn snippet(&self, _paths: &StorePaths, r: &LightRecord) -> String {
        r.path
            .as_deref()
            .map(|p| step::step_snippet(p, 12, 800))
            .unwrap_or_default()
    }
    fn handoff_source(&self, _paths: &StorePaths, r: &LightRecord) -> Option<(String, String)> {
        handoff_source_from_path(r.path.as_deref()?, "pi")
    }
    fn title_and_cwd(&self, _paths: &StorePaths, r: &LightRecord) -> (String, Option<String>) {
        let t = r
            .path
            .as_deref()
            .map(step::step_title_with_name)
            .unwrap_or_else(|| "(no title)".to_string());
        (t, r.cwd.clone())
    }
    fn has_user_title(&self, _paths: &StorePaths, r: &LightRecord) -> bool {
        r.path
            .as_deref()
            .and_then(step::step_display_name)
            .is_some()
    }
    fn has_stored_topic_title(&self, _r: &LightRecord) -> bool {
        false
    }
    fn session_turns(&self, _paths: &StorePaths, r: &LightRecord) -> Option<usize> {
        count_turns_in_file(r.path.as_deref()?, b"\"role\":\"user\"", None)
    }
    fn session_last_message(&self, _paths: &StorePaths, r: &LightRecord) -> Option<String> {
        last_message_from_file(r.path.as_deref()?, "pi")
    }
    fn session_messages(&self, _paths: &StorePaths, r: &LightRecord) -> Vec<(String, String)> {
        r.path
            .as_deref()
            .map(step::step_handoff_messages)
            .unwrap_or_default()
    }
    fn handoff_details(&self, paths: &StorePaths, sid: &str) -> Option<HandoffDetails> {
        let rec = step::pi_light_records(paths, true)
            .into_iter()
            .find(|r| r.id == sid)?;
        let path = rec.path?;
        Some((rec.cwd, step::step_handoff_messages(&path)))
    }
}

impl ToolStore for OpencodeStore {
    fn name(&self) -> &'static str {
        "opencode"
    }
    fn light_records(&self, paths: &StorePaths, show_all: bool) -> Vec<LightRecord> {
        opencode::light_records(paths, show_all)
    }
    fn resolve(&self, paths: &StorePaths, prefix: &str) -> Vec<String> {
        opencode::resolve(paths, prefix)
    }
    fn session_cwd(&self, paths: &StorePaths, sid: &str) -> Option<String> {
        opencode::session_cwd(paths, sid)
    }
    fn find_record(&self, paths: &StorePaths, sid: &str) -> Option<LightRecord> {
        opencode::record_by_id(paths, sid)
    }
    fn snippet(&self, paths: &StorePaths, r: &LightRecord) -> String {
        opencode::snippet(paths, &r.id, 12, 800)
    }
    fn handoff_source(&self, paths: &StorePaths, r: &LightRecord) -> Option<(String, String)> {
        let first = opencode::first_user_text(paths, &r.id);
        parse_handoff_seed(first.trim_start())
    }
    fn title_and_cwd(&self, _paths: &StorePaths, r: &LightRecord) -> (String, Option<String>) {
        (stored_title_or_placeholder(r), r.cwd.clone())
    }
    fn has_user_title(&self, _paths: &StorePaths, _r: &LightRecord) -> bool {
        false
    }
    fn has_stored_topic_title(&self, _r: &LightRecord) -> bool {
        false
    }
    fn session_turns(&self, paths: &StorePaths, r: &LightRecord) -> Option<usize> {
        opencode::session_turns(paths, &r.id)
    }
    fn session_last_message(&self, paths: &StorePaths, r: &LightRecord) -> Option<String> {
        direct_preview(opencode::last_message(paths, &r.id))
    }
    fn session_messages(&self, paths: &StorePaths, r: &LightRecord) -> Vec<(String, String)> {
        opencode::handoff_messages(paths, &r.id)
    }
    fn handoff_details(&self, paths: &StorePaths, sid: &str) -> Option<HandoffDetails> {
        let cwd = opencode::session_cwd(paths, sid);
        if cwd.is_none() && !opencode::resolve(paths, sid).iter().any(|x| x == sid) {
            return None;
        }
        Some((cwd, opencode::handoff_messages(paths, sid)))
    }
}

impl ToolStore for ZcodeStore {
    fn name(&self) -> &'static str {
        "zcode"
    }
    fn light_records(&self, paths: &StorePaths, show_all: bool) -> Vec<LightRecord> {
        zcode::light_records(paths, show_all)
    }
    fn resolve(&self, paths: &StorePaths, prefix: &str) -> Vec<String> {
        zcode::resolve(paths, prefix)
    }
    fn session_cwd(&self, paths: &StorePaths, sid: &str) -> Option<String> {
        zcode::session_cwd(paths, sid)
    }
    fn find_record(&self, paths: &StorePaths, sid: &str) -> Option<LightRecord> {
        zcode::record_by_id(paths, sid)
    }
    fn snippet(&self, paths: &StorePaths, r: &LightRecord) -> String {
        zcode::snippet(paths, &r.id, 12, 800)
    }
    fn handoff_source(&self, paths: &StorePaths, r: &LightRecord) -> Option<(String, String)> {
        let first = zcode::first_user_text(paths, &r.id);
        parse_handoff_seed(first.trim_start())
    }
    fn title_and_cwd(&self, _paths: &StorePaths, r: &LightRecord) -> (String, Option<String>) {
        (stored_title_or_placeholder(r), r.cwd.clone())
    }
    fn has_user_title(&self, paths: &StorePaths, r: &LightRecord) -> bool {
        zcode::has_custom_title(paths, &r.id)
    }
    fn has_stored_topic_title(&self, _r: &LightRecord) -> bool {
        false
    }
    fn session_turns(&self, paths: &StorePaths, r: &LightRecord) -> Option<usize> {
        zcode::session_turns(paths, &r.id)
    }
    fn session_last_message(&self, paths: &StorePaths, r: &LightRecord) -> Option<String> {
        direct_preview(zcode::last_message(paths, &r.id))
    }
    fn session_messages(&self, paths: &StorePaths, r: &LightRecord) -> Vec<(String, String)> {
        zcode::handoff_messages(paths, &r.id)
    }
    fn handoff_details(&self, paths: &StorePaths, sid: &str) -> Option<HandoffDetails> {
        let rec = zcode::record_by_id(paths, sid)?;
        Some((rec.cwd, zcode::handoff_messages(paths, sid)))
    }
}

impl ToolStore for AgyStore {
    fn name(&self) -> &'static str {
        "agy"
    }
    fn light_records(&self, paths: &StorePaths, show_all: bool) -> Vec<LightRecord> {
        agy::light_records(paths, show_all)
    }
    fn resolve(&self, paths: &StorePaths, prefix: &str) -> Vec<String> {
        agy::resolve(paths, prefix)
    }
    fn session_cwd(&self, paths: &StorePaths, sid: &str) -> Option<String> {
        agy::session_cwd(paths, sid)
    }
    fn find_record(&self, paths: &StorePaths, sid: &str) -> Option<LightRecord> {
        agy::record_by_id(paths, sid)
    }
    fn snippet(&self, paths: &StorePaths, r: &LightRecord) -> String {
        agy::snippet(paths, &r.id, 12, 800)
    }
    fn handoff_source(&self, paths: &StorePaths, r: &LightRecord) -> Option<(String, String)> {
        let first = agy::first_user_text(paths, &r.id);
        parse_handoff_seed(first.trim_start())
    }
    fn title_and_cwd(&self, _paths: &StorePaths, r: &LightRecord) -> (String, Option<String>) {
        (stored_title_or_placeholder(r), r.cwd.clone())
    }
    fn has_user_title(&self, paths: &StorePaths, r: &LightRecord) -> bool {
        agy::has_custom_title(paths, &r.id)
    }
    fn has_stored_topic_title(&self, _r: &LightRecord) -> bool {
        false
    }
    fn session_turns(&self, paths: &StorePaths, r: &LightRecord) -> Option<usize> {
        agy::session_turns(paths, &r.id)
    }
    fn session_last_message(&self, paths: &StorePaths, r: &LightRecord) -> Option<String> {
        direct_preview(agy::last_message(paths, &r.id))
    }
    fn session_messages(&self, paths: &StorePaths, r: &LightRecord) -> Vec<(String, String)> {
        agy::handoff_messages(paths, &r.id)
    }
    fn handoff_details(&self, paths: &StorePaths, sid: &str) -> Option<HandoffDetails> {
        let cwd = agy::session_cwd(paths, sid);
        if cwd.is_none() && !agy::resolve(paths, sid).iter().any(|x| x == sid) {
            return None;
        }
        Some((cwd, agy::handoff_messages(paths, sid)))
    }
}

impl ToolStore for KiroStore {
    fn name(&self) -> &'static str {
        "kiro"
    }
    fn light_records(&self, paths: &StorePaths, _show_all: bool) -> Vec<LightRecord> {
        kiro::light_records(paths)
    }
    fn resolve(&self, paths: &StorePaths, prefix: &str) -> Vec<String> {
        kiro::resolve(paths, prefix)
    }
    fn session_cwd(&self, paths: &StorePaths, sid: &str) -> Option<String> {
        kiro::session_cwd(paths, sid)
    }
    fn find_record(&self, paths: &StorePaths, sid: &str) -> Option<LightRecord> {
        kiro::light_records(paths).into_iter().find(|r| r.id == sid)
    }
    fn snippet(&self, _paths: &StorePaths, r: &LightRecord) -> String {
        r.path
            .as_deref()
            .map(|p| kiro::snippet(p, 12, 800))
            .unwrap_or_default()
    }
    fn handoff_source(&self, _paths: &StorePaths, r: &LightRecord) -> Option<(String, String)> {
        let path = r.path.as_ref()?.join("messages.jsonl");
        handoff_source_from_path(&path, "kiro")
    }
    fn title_and_cwd(&self, _paths: &StorePaths, r: &LightRecord) -> (String, Option<String>) {
        let t = r
            .path
            .as_deref()
            .and_then(kiro::title)
            .unwrap_or_else(|| "(no title)".to_string());
        (t, r.cwd.clone())
    }
    fn has_user_title(&self, _paths: &StorePaths, _r: &LightRecord) -> bool {
        false
    }
    fn has_stored_topic_title(&self, r: &LightRecord) -> bool {
        r.path.as_deref().and_then(kiro::stored_title).is_some()
    }
    fn session_turns(&self, _paths: &StorePaths, r: &LightRecord) -> Option<usize> {
        r.path.as_deref().and_then(kiro::turn_count)
    }
    fn session_last_message(&self, _paths: &StorePaths, r: &LightRecord) -> Option<String> {
        direct_preview(r.path.as_deref().and_then(kiro::last_message))
    }
    fn session_messages(&self, _paths: &StorePaths, r: &LightRecord) -> Vec<(String, String)> {
        r.path
            .as_deref()
            .map(kiro::handoff_messages)
            .unwrap_or_default()
    }
    fn handoff_details(&self, paths: &StorePaths, sid: &str) -> Option<HandoffDetails> {
        let rec = kiro::light_records(paths)
            .into_iter()
            .find(|r| r.id == sid)?;
        let path = rec.path?;
        Some((rec.cwd, kiro::handoff_messages(&path)))
    }
}

impl ToolStore for McodeStore {
    fn name(&self) -> &'static str {
        "mcode"
    }
    fn light_records(&self, paths: &StorePaths, show_all: bool) -> Vec<LightRecord> {
        mcode::light_records(paths, show_all)
    }
    fn resolve(&self, paths: &StorePaths, prefix: &str) -> Vec<String> {
        mcode::resolve(paths, prefix)
    }
    fn session_cwd(&self, paths: &StorePaths, sid: &str) -> Option<String> {
        mcode::session_cwd(paths, sid)
    }
    fn find_record(&self, paths: &StorePaths, sid: &str) -> Option<LightRecord> {
        mcode::light_records(paths, true)
            .into_iter()
            .find(|r| r.id == sid)
    }
    fn snippet(&self, _paths: &StorePaths, r: &LightRecord) -> String {
        r.path
            .as_deref()
            .map(|p| mcode::snippet(p, 12, 800))
            .unwrap_or_default()
    }
    fn handoff_source(&self, _paths: &StorePaths, r: &LightRecord) -> Option<(String, String)> {
        let path = r.path.as_ref()?.join("messages.jsonl");
        handoff_source_from_path(&path, "mcode")
    }
    fn title_and_cwd(&self, _paths: &StorePaths, r: &LightRecord) -> (String, Option<String>) {
        (stored_title_or_placeholder(r), r.cwd.clone())
    }
    fn has_user_title(&self, paths: &StorePaths, r: &LightRecord) -> bool {
        mcode::has_custom_title(paths, &r.id)
    }
    fn has_stored_topic_title(&self, r: &LightRecord) -> bool {
        r.title.as_deref().is_some_and(|s| !s.is_empty())
    }
    fn session_turns(&self, _paths: &StorePaths, r: &LightRecord) -> Option<usize> {
        r.path.as_deref().and_then(mcode::turn_count)
    }
    fn session_last_message(&self, _paths: &StorePaths, r: &LightRecord) -> Option<String> {
        direct_preview(r.path.as_deref().and_then(mcode::last_message))
    }
    fn session_messages(&self, _paths: &StorePaths, r: &LightRecord) -> Vec<(String, String)> {
        r.path
            .as_deref()
            .map(mcode::handoff_messages)
            .unwrap_or_default()
    }
    fn handoff_details(&self, paths: &StorePaths, sid: &str) -> Option<HandoffDetails> {
        let rec = mcode::light_records(paths, true)
            .into_iter()
            .find(|r| r.id == sid)?;
        let path = rec.path?;
        Some((rec.cwd, mcode::handoff_messages(&path)))
    }
}

pub static ALL_STORES: &[&'static dyn ToolStore] = &[
    &ClaudeStore,
    &CodexStore,
    &KimiStore,
    &StepStore,
    &PiStore,
    &OpencodeStore,
    &ZcodeStore,
    &AgyStore,
    &KiroStore,
    &McodeStore,
];

pub fn store_for(tool: &str) -> Option<&'static dyn ToolStore> {
    ALL_STORES.iter().copied().find(|s| s.name() == tool)
}

use std::env;
use std::fmt;
use std::path::Path;

use crate::zcode;

pub const TOOLS: &[&str] = &[
    "claude", "codex", "kimi", "step", "pi", "opencode", "zcode", "agy", "kiro",
];

pub const SUBCOMMANDS: &[&str] = &[
    "herdr", "sessions", "full", "search", "resume", "show", "export", "chat", "web", "gui",
    "tray", "mcp", "update", "stats", "doctor", "alias", "machines", "rename", "delete", "note",
    "context", "wiki", "ask", "ui",
];

const CONTEXT_TOOLS: &[&str] = &["claude", "step", "pi", "codex"];
const NO_CONTEXT_FLAGS: &[&str] = &["-p", "--print", "-c", "--continue"];
const OWN_PROMPT_FLAGS: &[&str] = &[
    "--system-prompt",
    "--append-system-prompt",
    "developer_instructions",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsageError(pub String);

impl fmt::Display for UsageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for UsageError {}

pub fn is_tool(name: &str) -> bool {
    TOOLS.contains(&name)
}

/// Whether `args[i..i+2]` is codex's `-c key=value` config override.
pub fn is_codex_override(tool: &str, args: &[String], i: usize) -> bool {
    if tool != "codex" || args.get(i).map(String::as_str) != Some("-c") {
        return false;
    }
    let Some(val) = args.get(i + 1) else {
        return false;
    };
    matches_codex_override_key(val)
}

fn matches_codex_override_key(val: &str) -> bool {
    let Some(eq_idx) = val.find('=') else {
        return false;
    };
    let key = &val[..eq_idx];
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

fn matches_subcommand_word(word: &str) -> bool {
    let mut chars = word.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_lowercase() {
        return false;
    }
    chars.all(|c| c.is_ascii_lowercase() || c == '-')
}

pub fn strip_no_context(rest: &[String]) -> (Vec<String>, bool) {
    let mut out = Vec::with_capacity(rest.len());
    let mut off = false;
    for (i, arg) in rest.iter().enumerate() {
        if arg == "--" {
            out.extend(rest[i..].iter().cloned());
            break;
        }
        if arg == "--no-context" {
            off = true;
        } else {
            out.push(arg.clone());
        }
    }
    (out, off)
}

pub fn wants_context(tool: &str, rest: &[String], cw_context_env: Option<&str>) -> bool {
    if !CONTEXT_TOOLS.contains(&tool) {
        return false;
    }
    if let Some(raw) = cw_context_env {
        let lower = raw.trim().to_ascii_lowercase();
        if matches!(lower.as_str(), "0" | "off" | "no" | "false") {
            return false;
        }
    }
    let own = match rest.iter().position(|a| a == "--") {
        Some(idx) => &rest[..idx],
        None => rest,
    };
    for (i, a) in own.iter().enumerate() {
        if NO_CONTEXT_FLAGS.contains(&a.as_str()) && !is_codex_override(tool, own, i) {
            return false;
        }
    }
    for a in rest {
        if OWN_PROMPT_FLAGS.iter().any(|flag| a.contains(flag)) {
            return false;
        }
    }
    let positional = own.iter().find(|a| !a.starts_with('-'));
    if let (Some(pos), Some(first)) = (positional, own.first()) {
        if pos == first && matches_subcommand_word(first) {
            return false;
        }
    }
    true
}

pub fn starts_session(tool: &str, rest: &[String]) -> bool {
    if !is_tool(tool) || tool == "zcode" {
        return false;
    }
    let own = match rest.iter().position(|a| a == "--") {
        Some(idx) => &rest[..idx],
        None => rest,
    };
    if own.iter().any(|a| a == "-p" || a == "--print") {
        return false;
    }
    let positional = own.iter().find(|a| !a.starts_with('-'));
    if let (Some(pos), Some(first)) = (positional, own.first()) {
        if pos == first && matches_subcommand_word(first) {
            return false;
        }
    }
    true
}

pub fn build_command(tool: &str, rest: &[String]) -> Result<Vec<String>, UsageError> {
    let cwd = env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let has_zcode_cli = if tool == "zcode" {
        zcode::zcode_cli_on_path()
    } else {
        false
    };
    build_command_with(tool, rest, has_zcode_cli, &cwd, |p| Path::new(p).is_dir())
}

pub fn build_command_with<F>(
    tool: &str,
    rest: &[String],
    zcode_cli_on_path: bool,
    cwd: &str,
    is_dir: F,
) -> Result<Vec<String>, UsageError>
where
    F: Fn(&str) -> bool,
{
    if !is_tool(tool) {
        return Err(UsageError(format!(
            "unknown tool '{}' (expected one of {}, {})",
            tool,
            TOOLS.join(", "),
            SUBCOMMANDS.join(", "),
        )));
    }

    let mut print_mode = false;
    let mut continue_session = false;
    let mut model: Option<String> = None;
    let mut add_dirs: Vec<String> = Vec::new();
    let mut yolo = false;
    let mut ide = false;
    let mut trailing: Vec<String> = Vec::new();

    let mut i = 0;
    while i < rest.len() {
        let a = &rest[i];
        if is_codex_override(tool, rest, i) {
            trailing.push(rest[i].clone());
            trailing.push(rest[i + 1].clone());
            i += 2;
        } else if a == "--ide" && tool == "kiro" {
            ide = true;
            i += 1;
        } else if a == "-p" || a == "--print" {
            print_mode = true;
            i += 1;
        } else if a == "-c" || a == "--continue" {
            continue_session = true;
            i += 1;
        } else if a == "-m" || a == "--model" {
            let Some(val) = rest.get(i + 1) else {
                return Err(UsageError("--model requires a value".into()));
            };
            model = Some(val.clone());
            i += 2;
        } else if a == "--add-dir" {
            let Some(val) = rest.get(i + 1) else {
                return Err(UsageError("--add-dir requires a value".into()));
            };
            add_dirs.push(val.clone());
            i += 2;
        } else if a == "-y" || a == "--yolo" {
            yolo = true;
            i += 1;
        } else if a == "--" {
            trailing.extend(rest[i + 1..].iter().cloned());
            break;
        } else {
            trailing.push(a.clone());
            i += 1;
        }
    }

    let mut cmd: Vec<String> = Vec::new();
    match tool {
        "claude" | "agy" => {
            cmd.push(tool.to_string());
            if print_mode {
                cmd.push("-p".into());
            }
            if continue_session {
                cmd.push("--continue".into());
            }
            if let Some(m) = model {
                cmd.push("--model".into());
                cmd.push(m);
            }
            for d in add_dirs {
                cmd.push("--add-dir".into());
                cmd.push(d);
            }
            if yolo {
                cmd.push("--dangerously-skip-permissions".into());
            }
        }
        "codex" => {
            if print_mode {
                cmd.push("codex".into());
                cmd.push("exec".into());
                if continue_session {
                    cmd.push("resume".into());
                    cmd.push("--last".into());
                }
            } else {
                cmd.push("codex".into());
            }
            if let Some(m) = model {
                cmd.push("-m".into());
                cmd.push(m);
            }
            for d in add_dirs {
                cmd.push("--add-dir".into());
                cmd.push(d);
            }
            if yolo {
                cmd.push("--approve-for-me".into());
            }
        }
        "step" => {
            cmd.push("step".into());
            if print_mode {
                cmd.push("-p".into());
            }
            if continue_session {
                cmd.push("-c".into());
            }
            if let Some(m) = model {
                cmd.push("--model".into());
                cmd.push(m);
            }
            if !add_dirs.is_empty() {
                return Err(UsageError("--add-dir is not supported for step".into()));
            }
            if yolo {
                cmd.extend([
                    "--approval-mode".into(),
                    "auto".into(),
                    "--non-interactive-approval".into(),
                    "allow".into(),
                ]);
            }
        }
        "pi" => {
            cmd.push("pi".into());
            if print_mode {
                cmd.push("-p".into());
            }
            if continue_session {
                cmd.push("-c".into());
            }
            if let Some(m) = model {
                cmd.push("--model".into());
                cmd.push(m);
            }
            if !add_dirs.is_empty() {
                return Err(UsageError("--add-dir is not supported for pi".into()));
            }
        }
        "opencode" => {
            if !add_dirs.is_empty() {
                return Err(UsageError("--add-dir is not supported for opencode".into()));
            }
            if print_mode {
                cmd.push("opencode".into());
                cmd.push("run".into());
                if let Some(m) = model {
                    cmd.push("-m".into());
                    cmd.push(m);
                }
            } else {
                if model.is_some() {
                    return Err(UsageError(
                        "opencode takes --model only with -p (`opencode run -m`); pick the model inside the TUI otherwise".into(),
                    ));
                }
                cmd.push("opencode".into());
            }
            if continue_session {
                cmd.push("-c".into());
            }
            if yolo {
                cmd.push("--auto".into());
            }
            let is_prompt = !print_mode
                && !trailing.is_empty()
                && !trailing.iter().any(|a| a.starts_with('-'))
                && !(trailing.len() == 1 && is_dir(&trailing[0]));
            if is_prompt {
                cmd.push("--prompt".into());
                cmd.push(trailing.join(" "));
                trailing.clear();
            }
        }
        "zcode" => {
            if print_mode
                || continue_session
                || model.is_some()
                || !add_dirs.is_empty()
                || yolo
                || !trailing.is_empty()
            {
                return Err(UsageError(
                    "zcode takes no wrapper flags -- run `zcode` directly".into(),
                ));
            }
            if zcode_cli_on_path {
                cmd.push("zcode".into());
            } else {
                cmd.push("zcode".into());
                cmd.push(zcode::zcode_workspace_link(cwd));
            }
        }
        "kiro" => {
            if ide {
                if print_mode
                    || continue_session
                    || model.is_some()
                    || !add_dirs.is_empty()
                    || yolo
                    || !trailing.is_empty()
                {
                    return Err(UsageError(
                        "kiro --ide opens the IDE on this directory and takes no session flags or prompt".into(),
                    ));
                }
                return Ok(vec!["kiro".into(), cwd.to_string()]);
            }
            if !add_dirs.is_empty() {
                return Err(UsageError("--add-dir is not supported for kiro".into()));
            }
            cmd.push("kiro-cli".into());
            cmd.push("chat".into());
            if print_mode {
                if trailing.is_empty() {
                    return Err(UsageError("-p requires a prompt for kiro".into()));
                }
                cmd.push("--no-interactive".into());
            }
            if continue_session {
                cmd.push("--resume".into());
            }
            if let Some(m) = model {
                cmd.push("--model".into());
                cmd.push(m);
            }
            if yolo {
                cmd.push("--trust-all-tools".into());
            }
        }
        "kimi" => {
            cmd.push("kimi".into());
            if print_mode {
                if trailing.is_empty() {
                    return Err(UsageError(
                        "-p requires a prompt (kimi's -p does not read stdin)".into(),
                    ));
                }
                cmd.push("-p".into());
            }
            if continue_session {
                cmd.push("-c".into());
            }
            if let Some(m) = model {
                cmd.push("-m".into());
                cmd.push(m);
            }
            for d in add_dirs {
                cmd.push("--add-dir".into());
                cmd.push(d);
            }
            if yolo {
                cmd.push("-y".into());
            }
        }
        _ => unreachable!(),
    }

    cmd.extend(trailing);
    Ok(cmd)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| (*v).to_string()).collect()
    }

    #[test]
    fn claude_codex_step_kimi_translation() {
        assert_eq!(
            build_command_with(
                "claude",
                &s(&["-p", "-m", "sonnet", "-y", "hi"]),
                false,
                "/w",
                |_| false
            )
            .unwrap(),
            s(&[
                "claude",
                "-p",
                "--model",
                "sonnet",
                "--dangerously-skip-permissions",
                "hi"
            ])
        );
        assert_eq!(
            build_command_with(
                "claude",
                &s(&["--", "--agent", "reviewer", "-p"]),
                false,
                "/w",
                |_| false
            )
            .unwrap(),
            s(&["claude", "--agent", "reviewer", "-p"])
        );
        assert_eq!(
            build_command_with("claude", &s(&["--ide"]), false, "/w", |_| false).unwrap(),
            s(&["claude", "--ide"])
        );
        assert_eq!(
            build_command_with("codex", &s(&["-p", "-c", "-y", "fix"]), false, "/w", |_| {
                false
            })
            .unwrap(),
            s(&[
                "codex",
                "exec",
                "resume",
                "--last",
                "--approve-for-me",
                "fix"
            ])
        );
        assert_eq!(
            build_command_with(
                "codex",
                &s(&["-c", "mcp_servers.x.command=\"npx\"", "hello"]),
                false,
                "/w",
                |_| false
            )
            .unwrap(),
            s(&["codex", "-c", "mcp_servers.x.command=\"npx\"", "hello"])
        );
        assert_eq!(
            build_command_with(
                "step",
                &s(&["-p", "-c", "-m", "step-5", "-y", "fix"]),
                false,
                "/w",
                |_| false
            )
            .unwrap(),
            s(&[
                "step",
                "-p",
                "-c",
                "--model",
                "step-5",
                "--approval-mode",
                "auto",
                "--non-interactive-approval",
                "allow",
                "fix"
            ])
        );
        assert!(build_command_with(
            "step",
            &s(&["--add-dir", "/tmp", "go"]),
            false,
            "/w",
            |_| false
        )
        .is_err());
        assert!(build_command_with("kimi", &s(&["-p", "-c"]), false, "/w", |_| false).is_err());
        assert!(build_command_with("bogus", &[], false, "/w", |_| false).is_err());
    }

    #[test]
    fn opencode_and_kiro_and_zcode() {
        assert_eq!(
            build_command_with("opencode", &s(&["summarize", "this"]), false, "/w", |_| {
                false
            })
            .unwrap(),
            s(&["opencode", "--prompt", "summarize this"])
        );
        assert_eq!(
            build_command_with("opencode", &s(&["/some/dir"]), false, "/w", |p| p
                == "/some/dir")
            .unwrap(),
            s(&["opencode", "/some/dir"])
        );
        assert_eq!(
            build_command_with("kiro", &s(&["--ide"]), false, "/work/demo", |_| false).unwrap(),
            s(&["kiro", "/work/demo"])
        );
        assert!(
            build_command_with("kiro", &s(&["--ide", "-c"]), false, "/work/demo", |_| false)
                .is_err()
        );
        assert_eq!(
            build_command_with("kiro", &s(&["-p", "-y", "hi"]), false, "/work/demo", |_| {
                false
            })
            .unwrap(),
            s(&[
                "kiro-cli",
                "chat",
                "--no-interactive",
                "--trust-all-tools",
                "hi"
            ])
        );
        assert_eq!(
            build_command_with("zcode", &[], true, "/work/demo", |_| false).unwrap(),
            s(&["zcode"])
        );
        assert_eq!(
            build_command_with("zcode", &[], false, "/work/demo", |_| false).unwrap(),
            s(&["zcode", "zcode://workspace/open?path=%2Fwork%2Fdemo"])
        );
    }

    #[test]
    fn context_and_session_detection() {
        let (cleaned, off) =
            strip_no_context(&s(&["--no-context", "-p", "hi", "--", "--no-context"]));
        assert!(off);
        assert_eq!(cleaned, s(&["-p", "hi", "--", "--no-context"]));

        assert!(!wants_context("claude", &s(&["-p", "hi"]), None));
        assert!(!wants_context("claude", &s(&["doctor"]), None));
        assert!(!wants_context("claude", &s(&["hello world"]), Some("off")));
        assert!(wants_context("claude", &s(&["hello world"]), None));
        assert!(wants_context("claude", &[], None));
        assert!(wants_context("codex", &s(&["-c", "model=o3"]), None));
        assert!(!wants_context("codex", &s(&["-c", "fix it"]), None));

        assert!(!starts_session("claude", &s(&["-p", "hi"])));
        assert!(!starts_session("claude", &s(&["doctor"])));
        assert!(!starts_session("zcode", &[]));
        assert!(starts_session("claude", &s(&["hello world"])));
        assert!(starts_session("claude", &[]));
    }
}

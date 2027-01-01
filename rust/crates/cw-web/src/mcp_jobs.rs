//! Shared async subprocess job engine for `cw mcp` (`exec_start`, `agent_run`,
//! `job_poll`, `job_cancel`, `job_list`).

use std::collections::{HashMap, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use cw_core::cli;
use cw_core::common::TOOLS;
use crate::mcp_auth::token_urlsafe;
use crate::mcp_tools::{contains_git_component, resolve_safe_path};
use cw_core::zcode;

pub const DEFAULT_EXEC_ALLOW: &[&str] = &["cargo", "pytest", "ruff", "git", "uv", "npm"];
pub const MAX_OUTPUT_BYTES: usize = 256 * 1024;
pub const DEFAULT_TIMEOUT_SECS: u64 = 600;
pub const MAX_COMPLETED_JOBS: usize = 64;
pub const DEFAULT_WAIT_SECS: i64 = 5;
pub const MAX_WAIT_SECS: i64 = 12;
pub const DEFAULT_TAIL_LINES: i64 = 100;
const MAX_TAIL_LINES: i64 = 2000;

static JOB_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn default_exec_allow() -> Vec<String> {
    DEFAULT_EXEC_ALLOW
        .iter()
        .map(|s| (*s).to_string())
        .collect()
}

pub fn default_agent_allow() -> Vec<String> {
    TOOLS.iter().map(|s| (*s).to_string()).collect()
}

pub fn parse_csv_list(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw.split(',') {
        let trimmed = part.trim();
        if !trimmed.is_empty() && !out.iter().any(|x| x == trimmed) {
            out.push(trimmed.to_string());
        }
    }
    out
}

pub fn validate_program_name(program: &str, allowlist: &[String]) -> Result<String, String> {
    let trimmed = program.trim();
    if trimmed.is_empty() {
        return Err("program must not be empty".to_string());
    }
    if trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains('\0')
        || trimmed.chars().any(char::is_whitespace)
    {
        return Err(format!(
            "Invalid program '{program}': bare command name required (path separators and whitespace are forbidden)"
        ));
    }
    if !allowlist.iter().any(|a| a == trimmed) {
        return Err(format!(
            "Program '{trimmed}' is not allowed (allowlist: {})",
            allowlist.join(", ")
        ));
    }
    Ok(trimmed.to_string())
}

pub fn build_agent_command(
    tool: &str,
    prompt: &str,
    cwd: &Path,
    model: Option<&str>,
    yolo: bool,
) -> Result<Vec<String>, String> {
    let tool_norm = tool.trim().to_ascii_lowercase();
    if !TOOLS.contains(&tool_norm.as_str()) {
        return Err(format!(
            "Unknown tool '{tool}'; expected one of {}",
            TOOLS.join(", ")
        ));
    }
    if prompt.trim().is_empty() {
        return Err("prompt must not be empty".to_string());
    }
    let mut rest: Vec<String> = vec!["-p".to_string()];
    if yolo {
        rest.push("-y".to_string());
    }
    if let Some(m) = model.map(str::trim).filter(|s| !s.is_empty()) {
        rest.push("-m".to_string());
        rest.push(m.to_string());
    }
    // Separate wrapper flags from prompt so prompts starting with '-' are never parsed as flags.
    rest.push("--".to_string());
    rest.push(prompt.to_string());

    let cwd_str = cwd.to_string_lossy();
    let has_zcode_cli = if tool_norm == "zcode" {
        zcode::zcode_cli_on_path()
    } else {
        false
    };
    cli::build_command_with(&tool_norm, &rest, has_zcode_cli, &cwd_str, |p| {
        Path::new(p).is_dir()
    })
    .map_err(|e| e.to_string())
}

#[derive(Debug)]
struct TailBuffer {
    buf: VecDeque<u8>,
    cap: usize,
    truncated: bool,
    total_bytes: u64,
}

impl TailBuffer {
    fn new(cap: usize) -> Self {
        Self {
            buf: VecDeque::new(),
            cap,
            truncated: false,
            total_bytes: 0,
        }
    }

    fn push(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        self.total_bytes = self.total_bytes.saturating_add(data.len() as u64);
        if self.cap == 0 {
            self.truncated = true;
            return;
        }
        if data.len() >= self.cap {
            self.buf.clear();
            let start = data.len() - self.cap;
            self.buf.extend(&data[start..]);
            self.truncated = true;
            return;
        }
        let needed = self.buf.len() + data.len();
        if needed > self.cap {
            let drop_n = needed - self.cap;
            self.buf.drain(..drop_n);
            self.truncated = true;
        }
        self.buf.extend(data);
    }

    fn tail_text(&self, tail_lines: usize) -> String {
        if self.buf.is_empty() {
            return String::new();
        }
        let bytes: Vec<u8> = self.buf.iter().copied().collect();
        let text = String::from_utf8_lossy(&bytes);
        if tail_lines == 0 {
            return String::new();
        }
        let lines: Vec<&str> = text.lines().collect();
        if lines.len() <= tail_lines {
            text.into_owned()
        } else {
            lines[lines.len() - tail_lines..].join("\n")
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobStatus {
    Running,
    Succeeded,
    Failed,
    Cancelled,
    TimedOut,
}

impl JobStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            JobStatus::Running => "running",
            JobStatus::Succeeded => "succeeded",
            JobStatus::Failed => "failed",
            JobStatus::Cancelled => "cancelled",
            JobStatus::TimedOut => "timed_out",
        }
    }

    pub fn is_terminal(self) -> bool {
        !matches!(self, JobStatus::Running)
    }
}

struct JobState {
    status: JobStatus,
    exit_code: Option<i32>,
    elapsed_secs: Option<f64>,
    cancel_requested: bool,
    stdout: TailBuffer,
    stderr: TailBuffer,
}

struct JobHandle {
    id: String,
    kind: String,
    command: Vec<String>,
    cwd: PathBuf,
    started_at: Instant,
    state: Mutex<JobState>,
    done_cv: Condvar,
    wake_cv: Condvar,
}

impl JobHandle {
    fn snapshot_json(&self, tail_lines: usize) -> Value {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let elapsed = guard
            .elapsed_secs
            .unwrap_or_else(|| self.started_at.elapsed().as_secs_f64());
        let rounded = (elapsed * 1000.0).round() / 1000.0;
        json!({
            "job_id": self.id,
            "kind": self.kind,
            "command": self.command,
            "cwd": self.cwd.to_string_lossy(),
            "status": guard.status.as_str(),
            "exit_code": guard.exit_code,
            "elapsed_secs": rounded,
            "stdout": guard.stdout.tail_text(tail_lines),
            "stderr": guard.stderr.tail_text(tail_lines),
            "stdout_truncated": guard.stdout.truncated,
            "stderr_truncated": guard.stderr.truncated,
        })
    }

    fn summary_json(&self) -> Value {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let elapsed = guard
            .elapsed_secs
            .unwrap_or_else(|| self.started_at.elapsed().as_secs_f64());
        let rounded = (elapsed * 1000.0).round() / 1000.0;
        json!({
            "job_id": self.id,
            "kind": self.kind,
            "command": self.command,
            "cwd": self.cwd.to_string_lossy(),
            "status": guard.status.as_str(),
            "exit_code": guard.exit_code,
            "elapsed_secs": rounded,
        })
    }

    fn wait_until_done(&self, wait_secs: u64) {
        if wait_secs == 0 {
            return;
        }
        let deadline = Instant::now() + Duration::from_secs(wait_secs);
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while !guard.status.is_terminal() {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let rem = deadline.saturating_duration_since(now);
            let (g, res) = self
                .done_cv
                .wait_timeout(guard, rem)
                .unwrap_or_else(|e| e.into_inner());
            guard = g;
            if res.timed_out() {
                break;
            }
        }
    }
}

struct JobStore {
    jobs: HashMap<String, Arc<JobHandle>>,
    order: VecDeque<String>,
    completed: VecDeque<String>,
}

pub struct JobManager {
    root_real: PathBuf,
    exec_allow: Vec<String>,
    agent_allow: Vec<String>,
    timeout: Duration,
    max_completed: usize,
    store: Arc<Mutex<JobStore>>,
}

impl JobManager {
    pub fn new(root_real: PathBuf, exec_allow: Vec<String>, agent_allow: Vec<String>) -> Self {
        Self::with_limits(
            root_real,
            exec_allow,
            agent_allow,
            Duration::from_secs(DEFAULT_TIMEOUT_SECS),
            MAX_COMPLETED_JOBS,
        )
    }

    pub fn with_limits(
        root_real: PathBuf,
        exec_allow: Vec<String>,
        agent_allow: Vec<String>,
        timeout: Duration,
        max_completed: usize,
    ) -> Self {
        Self {
            root_real,
            exec_allow,
            agent_allow,
            timeout,
            max_completed,
            store: Arc::new(Mutex::new(JobStore {
                jobs: HashMap::new(),
                order: VecDeque::new(),
                completed: VecDeque::new(),
            })),
        }
    }

    pub fn exec_allow(&self) -> &[String] {
        &self.exec_allow
    }

    pub fn agent_allow(&self) -> &[String] {
        &self.agent_allow
    }

    fn resolve_cwd(&self, cwd: &str) -> Result<PathBuf, String> {
        let rel = if cwd.trim().is_empty() {
            "."
        } else {
            cwd.trim()
        };
        let resolved = resolve_safe_path(&self.root_real, rel)?;
        if contains_git_component(&resolved) {
            return Err("Access denied: running inside .git internals is forbidden".to_string());
        }
        if !resolved.is_dir() {
            return Err(format!("Not a directory: {cwd}"));
        }
        Ok(resolved)
    }

    pub fn exec_start(
        &self,
        program: &str,
        args: &[String],
        cwd: &str,
        wait_secs: i64,
    ) -> Result<String, String> {
        let prog = validate_program_name(program, &self.exec_allow)?;
        let cwd_real = self.resolve_cwd(cwd)?;
        let mut argv = Vec::with_capacity(1 + args.len());
        argv.push(prog);
        argv.extend(args.iter().cloned());
        self.start_job("exec", &argv, cwd_real, wait_secs)
    }

    pub fn agent_run(
        &self,
        tool: &str,
        prompt: &str,
        cwd: &str,
        model: Option<&str>,
        yolo: bool,
        wait_secs: i64,
    ) -> Result<String, String> {
        let tool_norm = tool.trim().to_ascii_lowercase();
        if tool_norm.is_empty() {
            return Err("tool must not be empty".to_string());
        }
        if !self.agent_allow.iter().any(|t| t == &tool_norm) {
            return Err(format!(
                "Agent tool '{tool_norm}' is not allowed (allowlist: {})",
                self.agent_allow.join(", ")
            ));
        }
        let cwd_real = self.resolve_cwd(cwd)?;
        let argv = build_agent_command(&tool_norm, prompt, &cwd_real, model, yolo)?;
        self.start_job("agent", &argv, cwd_real, wait_secs)
    }

    fn start_job(
        &self,
        kind: &str,
        argv: &[String],
        cwd_real: PathBuf,
        wait_secs: i64,
    ) -> Result<String, String> {
        if argv.is_empty() {
            return Err("Command must not be empty".to_string());
        }

        let mut cmd = build_spawn_command(argv);
        cmd.current_dir(&cwd_real)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GCM_INTERACTIVE", "never");

        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("Failed to start '{}': {e}", argv[0]))?;

        let seq = JOB_SEQ.fetch_add(1, Ordering::Relaxed);
        let job_id = format!("job_{seq}_{}", token_urlsafe(4));

        let handle = Arc::new(JobHandle {
            id: job_id.clone(),
            kind: kind.to_string(),
            command: argv.to_vec(),
            cwd: cwd_real,
            started_at: Instant::now(),
            state: Mutex::new(JobState {
                status: JobStatus::Running,
                exit_code: None,
                elapsed_secs: None,
                cancel_requested: false,
                stdout: TailBuffer::new(MAX_OUTPUT_BYTES),
                stderr: TailBuffer::new(MAX_OUTPUT_BYTES),
            }),
            done_cv: Condvar::new(),
            wake_cv: Condvar::new(),
        });

        let stdout_pipe = child.stdout.take();
        let stderr_pipe = child.stderr.take();

        let out_handle = Arc::clone(&handle);
        let stdout_thread = thread::spawn(move || {
            if let Some(mut pipe) = stdout_pipe {
                let mut buf = [0u8; 8192];
                loop {
                    match pipe.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            let mut guard =
                                out_handle.state.lock().unwrap_or_else(|e| e.into_inner());
                            guard.stdout.push(&buf[..n]);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
            }
        });

        let err_handle = Arc::clone(&handle);
        let stderr_thread = thread::spawn(move || {
            if let Some(mut pipe) = stderr_pipe {
                let mut buf = [0u8; 8192];
                loop {
                    match pipe.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            let mut guard =
                                err_handle.state.lock().unwrap_or_else(|e| e.into_inner());
                            guard.stderr.push(&buf[..n]);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
            }
        });

        {
            let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
            store.jobs.insert(job_id.clone(), Arc::clone(&handle));
            store.order.push_back(job_id.clone());
        }

        let watch_handle = Arc::clone(&handle);
        let store_ref = Arc::clone(&self.store);
        let timeout = self.timeout;
        let max_completed = self.max_completed;
        let watched_id = job_id.clone();

        thread::spawn(move || {
            let pid = child.id();
            let (final_status, exit_code) = loop {
                match child.try_wait() {
                    Ok(Some(st)) => {
                        let code = st.code();
                        let status = if st.success() {
                            JobStatus::Succeeded
                        } else {
                            JobStatus::Failed
                        };
                        break (status, code);
                    }
                    Ok(None) => {}
                    Err(_) => break (JobStatus::Failed, None),
                }

                let guard = watch_handle.state.lock().unwrap_or_else(|e| e.into_inner());
                if guard.cancel_requested {
                    drop(guard);
                    kill_process_tree(pid, &mut child);
                    break (JobStatus::Cancelled, None);
                }
                if watch_handle.started_at.elapsed() >= timeout {
                    drop(guard);
                    kill_process_tree(pid, &mut child);
                    break (JobStatus::TimedOut, None);
                }
                let _ = watch_handle
                    .wake_cv
                    .wait_timeout(guard, Duration::from_millis(25));
            };

            let _ = stdout_thread.join();
            let _ = stderr_thread.join();

            {
                let mut store = store_ref.lock().unwrap_or_else(|e| e.into_inner());
                store.completed.push_back(watched_id);
                while store.completed.len() > max_completed {
                    if let Some(evict_id) = store.completed.pop_front() {
                        store.jobs.remove(&evict_id);
                        store.order.retain(|id| id != &evict_id);
                    }
                }
            }

            {
                let mut guard = watch_handle.state.lock().unwrap_or_else(|e| e.into_inner());
                guard.status = final_status;
                guard.exit_code = exit_code;
                guard.elapsed_secs = Some(watch_handle.started_at.elapsed().as_secs_f64());
                watch_handle.done_cv.notify_all();
            }
        });

        let wait = wait_secs.clamp(0, MAX_WAIT_SECS) as u64;
        handle.wait_until_done(wait);
        let payload = handle.snapshot_json(DEFAULT_TAIL_LINES as usize);
        Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string()))
    }

    pub fn job_poll(
        &self,
        job_id: &str,
        tail_lines: i64,
        wait_secs: i64,
    ) -> Result<String, String> {
        let id = job_id.trim();
        let handle = {
            let store = self.store.lock().unwrap_or_else(|e| e.into_inner());
            store.jobs.get(id).cloned()
        }
        .ok_or_else(|| format!("Unknown job_id: {id}"))?;

        let wait = wait_secs.clamp(0, MAX_WAIT_SECS) as u64;
        handle.wait_until_done(wait);
        let lines = tail_lines.clamp(1, MAX_TAIL_LINES) as usize;
        let payload = handle.snapshot_json(lines);
        Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string()))
    }

    pub fn job_cancel(&self, job_id: &str) -> Result<String, String> {
        let id = job_id.trim();
        let handle = {
            let store = self.store.lock().unwrap_or_else(|e| e.into_inner());
            store.jobs.get(id).cloned()
        }
        .ok_or_else(|| format!("Unknown job_id: {id}"))?;

        {
            let mut guard = handle.state.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.status.is_terminal() {
                guard.cancel_requested = true;
                handle.wake_cv.notify_all();
            }
        }

        handle.wait_until_done(3);
        let payload = handle.snapshot_json(DEFAULT_TAIL_LINES as usize);
        Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string()))
    }

    pub fn job_list(&self) -> Result<String, String> {
        let handles: Vec<Arc<JobHandle>> = {
            let store = self.store.lock().unwrap_or_else(|e| e.into_inner());
            store
                .order
                .iter()
                .rev()
                .filter_map(|id| store.jobs.get(id).cloned())
                .collect()
        };
        let items: Vec<Value> = handles.iter().map(|h| h.summary_json()).collect();
        let payload = json!({ "jobs": items });
        Ok(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string()))
    }

    pub fn cancel_all_running(&self) {
        let handles: Vec<Arc<JobHandle>> = {
            let store = self.store.lock().unwrap_or_else(|e| e.into_inner());
            store.jobs.values().cloned().collect()
        };
        for handle in &handles {
            let mut guard = handle.state.lock().unwrap_or_else(|e| e.into_inner());
            if !guard.status.is_terminal() {
                guard.cancel_requested = true;
                handle.wake_cv.notify_all();
            }
        }
        for handle in &handles {
            handle.wait_until_done(2);
        }
    }
}

impl Drop for JobManager {
    fn drop(&mut self) {
        self.cancel_all_running();
    }
}

fn build_spawn_command(argv: &[String]) -> Command {
    if cfg!(windows) {
        if let Some(found) = argv.first().and_then(|p| zcode::which_on_path(p)) {
            let low = found.to_string_lossy().to_ascii_lowercase();
            if low.ends_with(".cmd") || low.ends_with(".bat") {
                let comspec = std::env::var("COMSPEC").unwrap_or_else(|_| "cmd.exe".to_string());
                let mut cmd = Command::new(comspec);
                cmd.arg("/c").args(argv);
                return cmd;
            }
        }
    }
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]);
    cmd
}

fn kill_process_tree(pid: u32, child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        if pid > 0 {
            // Negative PID targets the entire process group created via process_group(0).
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
        }
    }
    #[cfg(not(unix))]
    let _ = pid;

    let _ = child.kill();
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn temp_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cw_mcp_jobs_{tag}_{}_{}",
            std::process::id(),
            token_urlsafe(4)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::canonicalize(&dir).unwrap()
    }

    #[test]
    fn tail_buffer_caps_and_marks_truncated() {
        let mut tb = TailBuffer::new(10);
        tb.push(b"12345");
        assert!(!tb.truncated);
        assert_eq!(tb.tail_text(10), "12345");
        tb.push(b"67890abc");
        assert!(tb.truncated);
        assert_eq!(tb.tail_text(10), "4567890abc");
        tb.push(b"0123456789xyz");
        assert_eq!(tb.tail_text(10), "3456789xyz");
    }

    #[test]
    fn validate_program_blocks_paths_whitespace_and_unlisted() {
        let allow = default_exec_allow();
        assert_eq!(validate_program_name("git", &allow).unwrap(), "git");
        assert_eq!(validate_program_name("cargo", &allow).unwrap(), "cargo");
        assert!(validate_program_name("/bin/sh", &allow).is_err());
        assert!(validate_program_name("./cargo", &allow).is_err());
        assert!(validate_program_name("sub\\git", &allow).is_err());
        assert!(validate_program_name("git status", &allow).is_err());
        assert!(validate_program_name("rm", &allow).is_err());
        assert!(validate_program_name("sh", &allow).is_err());
        assert!(validate_program_name("", &allow).is_err());
    }

    #[test]
    fn build_agent_command_translates_flags_per_tool() {
        let cwd = Path::new("/tmp/ws");

        let claude = build_agent_command("claude", "fix tests", cwd, Some("sonnet"), true).unwrap();
        assert_eq!(
            claude,
            vec![
                "claude",
                "-p",
                "--model",
                "sonnet",
                "--dangerously-skip-permissions",
                "fix tests"
            ]
        );

        let agy = build_agent_command("agy", "-weird-prompt", cwd, None, true).unwrap();
        assert_eq!(
            agy,
            vec![
                "agy",
                "-p",
                "--dangerously-skip-permissions",
                "-weird-prompt"
            ]
        );

        let codex = build_agent_command("codex", "refactor", cwd, Some("o3"), false).unwrap();
        assert_eq!(codex, vec!["codex", "exec", "-m", "o3", "refactor"]);

        let kiro = build_agent_command("kiro", "check", cwd, None, true).unwrap();
        assert_eq!(
            kiro,
            vec![
                "kiro-cli",
                "chat",
                "--no-interactive",
                "--trust-all-tools",
                "check"
            ]
        );

        let kimi = build_agent_command("kimi", "summarize", cwd, Some("k2"), true).unwrap();
        assert_eq!(kimi, vec!["kimi", "-p", "-m", "k2", "-y", "summarize"]);

        // Empty prompt or unknown tool rejected
        assert!(build_agent_command("claude", "   ", cwd, None, false).is_err());
        assert!(build_agent_command("nonexistent", "hi", cwd, None, false).is_err());
    }

    #[test]
    fn exec_start_short_command_completes_synchronously_and_blocks_escapes() {
        let tmp = temp_root("exec_short");
        let root = tmp.join("ws");
        let outside = tmp.join("out");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();

        let mgr = JobManager::new(root.clone(), vec!["git".into()], vec!["claude".into()]);

        // Short command returns completed status immediately
        let out_str = mgr
            .exec_start("git", &["--version".into()], ".", 5)
            .unwrap();
        let out: Value = serde_json::from_str(&out_str).unwrap();
        assert_eq!(out["status"], "succeeded");
        assert_eq!(out["exit_code"], 0);
        assert!(out["stdout"]
            .as_str()
            .unwrap()
            .to_ascii_lowercase()
            .contains("git version"));

        // Disallowed program, path injection, and cwd escape all fail
        assert!(mgr
            .exec_start("rm", &["-rf".into(), ".".into()], ".", 1)
            .is_err());
        assert!(mgr
            .exec_start("/usr/bin/git", &["--version".into()], ".", 1)
            .is_err());
        assert!(mgr
            .exec_start("git", &["--version".into()], "../out", 1)
            .is_err());

        // agent_run rejects disallowed tool and cwd escape
        assert!(mgr.agent_run("codex", "hi", ".", None, false, 1).is_err());
        assert!(mgr
            .agent_run("claude", "hi", "../out", None, false, 1)
            .is_err());

        // job_list includes the completed job
        let list_str = mgr.job_list().unwrap();
        let list_val: Value = serde_json::from_str(&list_str).unwrap();
        assert_eq!(list_val["jobs"].as_array().unwrap().len(), 1);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[cfg(unix)]
    #[test]
    fn long_running_job_returns_running_and_can_be_cancelled() {
        let root = temp_root("exec_cancel");
        let mgr = JobManager::new(root.clone(), vec!["sleep".into()], vec![]);

        let started_str = mgr.exec_start("sleep", &["30".into()], ".", 0).unwrap();
        let started: Value = serde_json::from_str(&started_str).unwrap();
        assert_eq!(started["status"], "running");
        let job_id = started["job_id"].as_str().unwrap().to_string();

        let polled_str = mgr.job_poll(&job_id, 50, 0).unwrap();
        let polled: Value = serde_json::from_str(&polled_str).unwrap();
        assert_eq!(polled["status"], "running");

        let cancelled_str = mgr.job_cancel(&job_id).unwrap();
        let cancelled: Value = serde_json::from_str(&cancelled_str).unwrap();
        assert_eq!(cancelled["status"], "cancelled");

        let _ = fs::remove_dir_all(&root);
    }

    #[cfg(unix)]
    #[test]
    fn job_times_out_and_evicts_old_completed_jobs() {
        let root = temp_root("exec_timeout");
        let mgr = JobManager::with_limits(
            root.clone(),
            vec!["sleep".into(), "true".into()],
            vec![],
            Duration::from_millis(200),
            2,
        );

        let timed_str = mgr.exec_start("sleep", &["10".into()], ".", 2).unwrap();
        let timed: Value = serde_json::from_str(&timed_str).unwrap();
        assert_eq!(timed["status"], "timed_out");

        // Run 3 more quick jobs; max_completed=2 should keep only the 2 newest
        for _ in 0..3 {
            let s = mgr.exec_start("true", &[], ".", 2).unwrap();
            let v: Value = serde_json::from_str(&s).unwrap();
            assert_eq!(v["status"], "succeeded");
        }
        let list_str = mgr.job_list().unwrap();
        let list_val: Value = serde_json::from_str(&list_str).unwrap();
        assert_eq!(list_val["jobs"].as_array().unwrap().len(), 2);

        let _ = fs::remove_dir_all(&root);
    }
}

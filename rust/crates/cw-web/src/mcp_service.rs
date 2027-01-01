//! User-level background service management for `cw mcp` (`cw mcp service`).
//!
//! Supports:
//! - Linux: `systemd --user` (`~/.config/systemd/user/crossweave-mcp.service`)
//! - macOS: `launchd` LaunchAgent (`~/Library/LaunchAgents/com.crossweave.mcp.plist`)

use std::collections::HashMap;
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use cw_core::common::StorePaths;
use crate::mcp_auth::token_urlsafe;
use cw_core::zcode::which_on_path;

pub const SERVICE_NAME: &str = "crossweave-mcp.service";
pub const LAUNCHD_LABEL: &str = "com.crossweave.mcp";

pub const SERVICE_ACTIONS: &[&str] = &[
    "install",
    "uninstall",
    "status",
    "start",
    "stop",
    "restart",
    "logs",
];

pub fn default_env_path(home: &Path) -> PathBuf {
    home.join(".config").join("crossweave").join("mcp.env")
}

pub fn default_systemd_unit_path(home: &Path) -> PathBuf {
    home.join(".config")
        .join("systemd")
        .join("user")
        .join(SERVICE_NAME)
}

pub fn default_launchd_plist_path(home: &Path) -> PathBuf {
    home.join("Library")
        .join("LaunchAgents")
        .join(format!("{LAUNCHD_LABEL}.plist"))
}

pub fn default_log_path(home: &Path) -> PathBuf {
    home.join(".local")
        .join("share")
        .join("crossweave")
        .join("mcp.log")
}

const NATIVE_BIN_MAGICS: &[&[u8]] = &[
    b"\x7fELF",
    b"\xfe\xed\xfa\xce",
    b"\xfe\xed\xfa\xcf",
    b"\xce\xfa\xed\xfe",
    b"\xcf\xfa\xed\xfe",
    b"\xca\xfe\xba\xbe",
    b"\xbe\xba\xfe\xca",
    b"MZ",
];

pub fn is_native_binary(path: &Path) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    let Ok(mut f) = fs::File::open(path) else {
        return false;
    };
    let mut head = [0u8; 4];
    let Ok(n) = std::io::Read::read(&mut f, &mut head) else {
        return false;
    };
    let slice = &head[..n];
    NATIVE_BIN_MAGICS.iter().any(|m| slice.starts_with(m))
}

/// Return an executable command prefix that invokes the native `cw` binary.
///
/// Prefers `cw` on `PATH` (or `~/.local/bin/cw`) when it is a native binary so
/// the service follows `~/.local/bin/cw` across `cw update` rebuilds; otherwise
/// falls back to the currently executing binary.
pub fn resolve_cw_command(home: &Path) -> Vec<String> {
    let exe_name = if cfg!(windows) { "cw.exe" } else { "cw" };
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(found) = which_on_path("cw") {
        candidates.push(found);
    }
    candidates.push(home.join(".local").join("bin").join(exe_name));
    candidates.push(
        home.join(".local")
            .join("share")
            .join("crossweave")
            .join("rust")
            .join("target")
            .join("release")
            .join(exe_name),
    );
    for candidate in candidates {
        if is_native_binary(&candidate) {
            return vec![candidate.to_string_lossy().into_owned()];
        }
    }
    if let Ok(cur) = env::current_exe() {
        return vec![cur.to_string_lossy().into_owned()];
    }
    vec!["cw".to_string()]
}

pub fn read_env_file(path: &Path) -> HashMap<String, String> {
    let mut values = HashMap::new();
    let Ok(raw) = fs::read_to_string(path) else {
        return values;
    };
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            values.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    values
}

pub fn format_env_file(env_vars: &[(String, String)]) -> String {
    let mut out = String::new();
    for (k, v) in env_vars {
        if !v.is_empty() {
            out.push_str(k);
            out.push('=');
            out.push_str(v);
            out.push('\n');
        }
    }
    out
}

pub fn write_private_file(path: &Path, content: &[u8], mode: u32) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("mcp");
    let nonce = token_urlsafe(6);
    let tmp = path.with_file_name(format!(".{file_name}.{}.{nonce}.tmp", std::process::id()));

    let write_res = (|| -> std::io::Result<()> {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(mode);
        }
        #[cfg(not(unix))]
        let _ = mode;
        let mut fh = opts.open(&tmp)?;
        fh.write_all(content)?;
        fh.sync_all()?;
        drop(fh);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&tmp, fs::Permissions::from_mode(mode))?;
        }
        fs::rename(&tmp, path)?;
        Ok(())
    })();

    if write_res.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_res
}

pub fn systemd_quote(arg: &str) -> String {
    if arg
        .chars()
        .any(|c| matches!(c, ' ' | '\t' | '"' | '\'' | '\\'))
    {
        let escaped = arg.replace('\\', "\\\\").replace('"', "\\\"");
        format!("\"{escaped}\"")
    } else {
        arg.to_string()
    }
}

pub fn render_systemd_unit(cw_cmd: &[String], env_path: &Path) -> String {
    let mut parts: Vec<String> = cw_cmd.iter().map(|p| systemd_quote(p)).collect();
    parts.push("mcp".to_string());
    let exec_start = parts.join(" ");
    format!(
        "[Unit]\n\
         Description=Crossweave MCP Server (cw mcp)\n\
         After=network-online.target\n\
         Wants=network-online.target\n\
         \n\
         [Service]\n\
         Type=simple\n\
         EnvironmentFile={}\n\
         ExecStart={exec_start}\n\
         Restart=on-failure\n\
         RestartSec=3\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n",
        env_path.display()
    )
}

fn xml_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            _ => out.push(ch),
        }
    }
    out
}

pub fn render_launchd_plist(
    cw_cmd: &[String],
    env_vars: &[(String, String)],
    log_path: &Path,
) -> String {
    let mut sorted_env: Vec<(&str, &str)> = env_vars
        .iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    sorted_env.sort_by(|a, b| a.0.cmp(b.0));

    let mut out = String::new();
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str(
        "<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
         \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n",
    );
    out.push_str("<plist version=\"1.0\">\n<dict>\n");

    out.push_str("\t<key>EnvironmentVariables</key>\n\t<dict>\n");
    for (k, v) in sorted_env {
        out.push_str(&format!("\t\t<key>{}</key>\n", xml_escape(k)));
        out.push_str(&format!("\t\t<string>{}</string>\n", xml_escape(v)));
    }
    out.push_str("\t</dict>\n");

    out.push_str("\t<key>KeepAlive</key>\n\t<dict>\n\t\t<key>SuccessfulExit</key>\n\t\t<false/>\n\t</dict>\n");
    out.push_str(&format!(
        "\t<key>Label</key>\n\t<string>{}</string>\n",
        xml_escape(LAUNCHD_LABEL)
    ));

    out.push_str("\t<key>ProgramArguments</key>\n\t<array>\n");
    for part in cw_cmd {
        out.push_str(&format!("\t\t<string>{}</string>\n", xml_escape(part)));
    }
    out.push_str("\t\t<string>mcp</string>\n\t</array>\n");

    out.push_str("\t<key>RunAtLoad</key>\n\t<true/>\n");
    let log_str = xml_escape(&log_path.to_string_lossy());
    out.push_str(&format!(
        "\t<key>StandardErrorPath</key>\n\t<string>{log_str}</string>\n"
    ));
    out.push_str(&format!(
        "\t<key>StandardOutPath</key>\n\t<string>{log_str}</string>\n"
    ));
    out.push_str("</dict>\n</plist>\n");
    out
}

#[cfg(unix)]
fn run_cmd(cmd: &[String]) -> i32 {
    if cmd.is_empty() {
        return 1;
    }
    match Command::new(&cmd[0]).args(&cmd[1..]).status() {
        Ok(st) => st.code().unwrap_or(1),
        Err(err) => {
            eprintln!("cw mcp service: failed to run '{}': {err}", cmd[0]);
            1
        }
    }
}

#[cfg(target_os = "linux")]
fn check_linux_linger() -> Option<bool> {
    which_on_path("loginctl")?;
    let user = env::var("USER").ok()?;
    if user.is_empty() {
        return None;
    }
    let out = Command::new("loginctl")
        .args(["show-user", &user, "-p", "Linger"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).contains("Linger=yes"))
}

#[cfg(target_os = "macos")]
fn current_uid() -> u32 {
    unsafe { libc::getuid() }
}

fn print_service_help() {
    println!(
        "usage: cw mcp service [-h] {{install,uninstall,status,start,stop,restart,logs}} ...

Install and manage `cw mcp` as a user-level background service.

positional arguments:
  {{install,uninstall,status,start,stop,restart,logs}}
    install             Install and enable the user background service
    uninstall           Stop, disable, and remove the service
    status              Show service status and active configuration
    start               Start the service
    stop                Stop the service
    restart             Restart the service
    logs                Show recent service logs

options:
  -h, --help            show this help message and exit"
    );
}

fn print_install_help() {
    println!(
        "usage: cw mcp service install [-h] [--root ROOT] [--host HOST] [--port PORT]
                              [--public-url PUBLIC_URL] [--password PASSWORD]
                              [--rotate-password] [--bearer BEARER]
                              [--allow-write] [--allow-exec] [--exec-allow CSV]
                              [--allow-agent] [--agent-allow CSV]
                              [--no-sessions] [--no-auth] [--no-start]

options:
  -h, --help            show this help message and exit
  --root ROOT           Root directory to expose (default: current directory)
  --host HOST           Bind host (default: 127.0.0.1)
  --port PORT           Bind port (default: 8788)
  --public-url PUBLIC_URL
                        Public HTTPS base URL (e.g. https://xxx.ts.net:8443)
  --password PASSWORD   OAuth login password (reuses existing mcp.env password or auto-generates if omitted)
  --rotate-password     Generate a new random OAuth login password even if mcp.env already has one
  --bearer BEARER       Optional static Bearer token
  --allow-write         Enable controlled write_file, edit_file, git_commit, git_push tools inside --root
  --allow-exec          Enable allowlisted exec_start and job_* tools inside --root
  --exec-allow CSV      Comma-separated allowed programs for exec_start
  --allow-agent         Enable local coding agent dispatch (agent_run and job_*) inside --root
  --agent-allow CSV     Comma-separated allowed agent tools for agent_run
  --no-sessions         Disable crossweave session history tools
  --no-auth             Disable OAuth (ONLY for local trusted testing)
  --no-start            Write and enable service files without starting immediately"
    );
}

fn print_uninstall_help() {
    println!(
        "usage: cw mcp service uninstall [-h] [--purge]

options:
  -h, --help  show this help message and exit
  --purge     Also delete ~/.config/crossweave/mcp.env"
    );
}

fn print_logs_help() {
    println!(
        "usage: cw mcp service logs [-h] [-f] [-n LINES]

options:
  -h, --help            show this help message and exit
  -f, --follow          Follow log output
  -n, --lines LINES     Number of lines (default: 50)"
    );
}

fn print_control_help(action: &str) {
    println!(
        "usage: cw mcp service {action} [-h]

options:
  -h, --help  show this help message and exit"
    );
}

struct InstallArgs {
    root: String,
    host: String,
    port: u16,
    public_url: String,
    password: String,
    rotate_password: bool,
    bearer: String,
    allow_write: bool,
    allow_exec: bool,
    exec_allow: String,
    allow_agent: bool,
    agent_allow: String,
    no_sessions: bool,
    no_auth: bool,
    no_start: bool,
}

fn parse_install_args(argv: &[String]) -> Result<Option<InstallArgs>, i32> {
    let mut cfg = InstallArgs {
        root: env::var("CW_MCP_ROOT").unwrap_or_else(|_| ".".to_string()),
        host: env::var("CW_MCP_HOST").unwrap_or_else(|_| "127.0.0.1".to_string()),
        port: env::var("CW_MCP_PORT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(8788),
        public_url: env::var("CW_MCP_PUBLIC_URL").unwrap_or_default(),
        password: env::var("CW_MCP_PASSWORD").unwrap_or_default(),
        rotate_password: false,
        bearer: env::var("CW_MCP_BEARER").unwrap_or_default(),
        allow_write: false,
        allow_exec: false,
        exec_allow: env::var("CW_MCP_EXEC_ALLOW").unwrap_or_default(),
        allow_agent: false,
        agent_allow: env::var("CW_MCP_AGENT_ALLOW").unwrap_or_default(),
        no_sessions: false,
        no_auth: false,
        no_start: false,
    };

    let mut i = 0;
    while i < argv.len() {
        let arg = &argv[i];
        let (flag, inline_val) = match arg.split_once('=') {
            Some((f, v)) if f.starts_with("--") => (f, Some(v)),
            _ => (arg.as_str(), None),
        };
        match flag {
            "-h" | "--help" => {
                print_install_help();
                return Ok(None);
            }
            "--rotate-password" => cfg.rotate_password = true,
            "--allow-write" => cfg.allow_write = true,
            "--allow-exec" => cfg.allow_exec = true,
            "--allow-agent" => cfg.allow_agent = true,
            "--no-sessions" => cfg.no_sessions = true,
            "--no-auth" => cfg.no_auth = true,
            "--no-start" => cfg.no_start = true,
            "--root"
            | "--host"
            | "--port"
            | "--public-url"
            | "--password"
            | "--bearer"
            | "--exec-allow"
            | "--agent-allow" => {
                let val = if let Some(v) = inline_val {
                    v.to_string()
                } else {
                    i += 1;
                    let Some(v) = argv.get(i) else {
                        eprintln!("cw mcp service install: option {flag} requires a value");
                        return Err(2);
                    };
                    v.clone()
                };
                match flag {
                    "--root" => cfg.root = val,
                    "--host" => cfg.host = val,
                    "--port" => match val.parse::<u16>() {
                        Ok(p) => cfg.port = p,
                        Err(_) => {
                            eprintln!("cw mcp service install: invalid port '{val}'");
                            return Err(2);
                        }
                    },
                    "--public-url" => cfg.public_url = val,
                    "--password" => cfg.password = val,
                    "--bearer" => cfg.bearer = val,
                    "--exec-allow" => cfg.exec_allow = val,
                    "--agent-allow" => cfg.agent_allow = val,
                    _ => {}
                }
            }
            _ => {
                eprintln!("cw mcp service install: unrecognized argument '{arg}'");
                return Err(2);
            }
        }
        i += 1;
    }

    Ok(Some(cfg))
}

fn install_service(home: &Path, args: InstallArgs) -> i32 {
    let root_path = match fs::canonicalize(&args.root) {
        Ok(p) if p.is_dir() => p,
        _ => {
            eprintln!(
                "cw mcp service: root directory does not exist: {}",
                args.root
            );
            return 1;
        }
    };

    let env_path = default_env_path(home);
    let existing_env = read_env_file(&env_path);

    let mut password = args.password.trim().to_string();
    let mut generated_pw = false;
    let mut reused_pw = false;
    if !args.no_auth && password.is_empty() {
        if !args.rotate_password {
            if let Some(prev) = existing_env
                .get("CW_MCP_PASSWORD")
                .filter(|s| !s.is_empty())
            {
                password = prev.clone();
                reused_pw = true;
            }
        }
        if password.is_empty() {
            password = token_urlsafe(12);
            generated_pw = true;
        }
    }

    let mut env_vars: Vec<(String, String)> = vec![
        (
            "CW_MCP_ROOT".into(),
            root_path.to_string_lossy().into_owned(),
        ),
        ("CW_MCP_HOST".into(), args.host.clone()),
        ("CW_MCP_PORT".into(), args.port.to_string()),
    ];
    let public_url = args.public_url.trim().to_string();
    if !public_url.is_empty() {
        env_vars.push(("CW_MCP_PUBLIC_URL".into(), public_url.clone()));
    }
    if !args.no_auth && !password.is_empty() {
        env_vars.push(("CW_MCP_PASSWORD".into(), password.clone()));
    }
    let bearer = args.bearer.trim().to_string();
    if !bearer.is_empty() {
        env_vars.push(("CW_MCP_BEARER".into(), bearer));
    }
    if args.allow_write {
        env_vars.push(("CW_MCP_ALLOW_WRITE".into(), "1".into()));
    }
    if args.allow_exec {
        env_vars.push(("CW_MCP_ALLOW_EXEC".into(), "1".into()));
    }
    let exec_allow = args.exec_allow.trim().to_string();
    if !exec_allow.is_empty() {
        env_vars.push(("CW_MCP_EXEC_ALLOW".into(), exec_allow));
    }
    if args.allow_agent {
        env_vars.push(("CW_MCP_ALLOW_AGENT".into(), "1".into()));
    }
    let agent_allow = args.agent_allow.trim().to_string();
    if !agent_allow.is_empty() {
        env_vars.push(("CW_MCP_AGENT_ALLOW".into(), agent_allow));
    }
    if args.no_sessions {
        env_vars.push(("CW_MCP_NO_SESSIONS".into(), "1".into()));
    }
    if args.no_auth {
        env_vars.push(("CW_MCP_NO_AUTH".into(), "1".into()));
    }

    let env_text = format_env_file(&env_vars);
    if let Err(err) = write_private_file(&env_path, env_text.as_bytes(), 0o600) {
        eprintln!(
            "cw mcp service: could not write {}: {err}",
            env_path.display()
        );
        return 1;
    }
    let cw_cmd = resolve_cw_command(home);

    #[cfg(target_os = "linux")]
    {
        if which_on_path("systemctl").is_none() {
            eprintln!("cw mcp service: systemctl not found on PATH.");
            return 1;
        }
        let unit_path = default_systemd_unit_path(home);
        let unit_text = render_systemd_unit(&cw_cmd, &env_path);
        if let Err(err) = write_private_file(&unit_path, unit_text.as_bytes(), 0o644) {
            eprintln!(
                "cw mcp service: could not write {}: {err}",
                unit_path.display()
            );
            return 1;
        }
        let rc = run_cmd(&["systemctl".into(), "--user".into(), "daemon-reload".into()]);
        if rc != 0 {
            return rc;
        }
        let mut enable_cmd: Vec<String> =
            vec!["systemctl".into(), "--user".into(), "enable".into()];
        if !args.no_start {
            enable_cmd.push("--now".into());
        }
        enable_cmd.push(SERVICE_NAME.into());
        let rc = run_cmd(&enable_cmd);
        if rc != 0 {
            return rc;
        }
        if !args.no_start {
            let rc = run_cmd(&[
                "systemctl".into(),
                "--user".into(),
                "restart".into(),
                SERVICE_NAME.into(),
            ]);
            if rc != 0 {
                return rc;
            }
        }

        println!("Installed systemd user service: {}", unit_path.display());
        println!("Environment file: {}", env_path.display());
        println!(
            "Root directory ({}): {}",
            if args.allow_write {
                "read-write"
            } else {
                "read-only"
            },
            root_path.display()
        );
        println!("Endpoint: http://{}:{}/mcp", args.host, args.port);
        if !public_url.is_empty() {
            println!("Public URL: {public_url}/mcp");
        }
        if generated_pw {
            println!("Generated OAuth login password: {password}");
        } else if reused_pw {
            println!("OAuth login password: (reused from {})", env_path.display());
        } else if args.no_auth {
            println!("WARNING: OAuth is DISABLED (--no-auth)");
        }
        if check_linux_linger() == Some(false) {
            println!(
                "Tip: run 'loginctl enable-linger \"$USER\"' so the service starts at boot before login."
            );
        }
        0
    }

    #[cfg(target_os = "macos")]
    {
        if which_on_path("launchctl").is_none() {
            eprintln!("cw mcp service: launchctl not found on PATH.");
            return 1;
        }
        let plist_path = default_launchd_plist_path(home);
        let log_path = default_log_path(home);
        if let Some(parent) = log_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let plist_text = render_launchd_plist(&cw_cmd, &env_vars, &log_path);
        if let Err(err) = write_private_file(&plist_path, plist_text.as_bytes(), 0o600) {
            eprintln!(
                "cw mcp service: could not write {}: {err}",
                plist_path.display()
            );
            return 1;
        }
        let domain = format!("gui/{}", current_uid());
        let plist_str = plist_path.to_string_lossy().into_owned();
        let _ = run_cmd(&[
            "launchctl".into(),
            "bootout".into(),
            domain.clone(),
            plist_str.clone(),
        ]);
        if !args.no_start {
            let rc = run_cmd(&["launchctl".into(), "bootstrap".into(), domain, plist_str]);
            if rc != 0 {
                return rc;
            }
        }
        println!("Installed launchd LaunchAgent: {}", plist_path.display());
        println!("Environment file: {}", env_path.display());
        println!("Log file: {}", log_path.display());
        println!(
            "Root directory ({}): {}",
            if args.allow_write {
                "read-write"
            } else {
                "read-only"
            },
            root_path.display()
        );
        println!("Endpoint: http://{}:{}/mcp", args.host, args.port);
        if !public_url.is_empty() {
            println!("Public URL: {public_url}/mcp");
        }
        if generated_pw {
            println!("Generated OAuth login password: {password}");
        } else if reused_pw {
            println!("OAuth login password: (reused from {})", env_path.display());
        } else if args.no_auth {
            println!("WARNING: OAuth is DISABLED (--no-auth)");
        }
        return 0;
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (cw_cmd, generated_pw, reused_pw, public_url);
        eprintln!(
            "cw mcp service: unsupported platform '{}'. Supported: Linux (systemd --user) and macOS (launchd).",
            env::consts::OS
        );
        1
    }
}

fn uninstall_service(home: &Path, purge: bool) -> i32 {
    let env_path = default_env_path(home);

    #[cfg(target_os = "linux")]
    {
        if which_on_path("systemctl").is_some() {
            let _ = run_cmd(&[
                "systemctl".into(),
                "--user".into(),
                "disable".into(),
                "--now".into(),
                SERVICE_NAME.into(),
            ]);
        }
        let unit_path = default_systemd_unit_path(home);
        if unit_path.exists() {
            let _ = fs::remove_file(&unit_path);
            println!("Removed {}", unit_path.display());
        }
        if which_on_path("systemctl").is_some() {
            let _ = run_cmd(&["systemctl".into(), "--user".into(), "daemon-reload".into()]);
        }
    }

    #[cfg(target_os = "macos")]
    {
        let plist_path = default_launchd_plist_path(home);
        if which_on_path("launchctl").is_some() {
            let _ = run_cmd(&[
                "launchctl".into(),
                "bootout".into(),
                format!("gui/{}", current_uid()),
                plist_path.to_string_lossy().into_owned(),
            ]);
        }
        if plist_path.exists() {
            let _ = fs::remove_file(&plist_path);
            println!("Removed {}", plist_path.display());
        }
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (env_path, purge);
        eprintln!(
            "cw mcp service: unsupported platform '{}'.",
            env::consts::OS
        );
        return 1;
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        if purge && env_path.exists() {
            let _ = fs::remove_file(&env_path);
            println!("Removed {}", env_path.display());
        } else if env_path.exists() {
            println!("Kept {} (pass --purge to remove)", env_path.display());
        }
        0
    }
}

fn control_service(home: &Path, action: &str) -> i32 {
    #[cfg(target_os = "linux")]
    {
        let _ = home;
        if which_on_path("systemctl").is_none() {
            eprintln!("cw mcp service: systemctl not found on PATH.");
            return 1;
        }
        let mut cmd: Vec<String> = vec![
            "systemctl".into(),
            "--user".into(),
            action.into(),
            SERVICE_NAME.into(),
        ];
        if action == "status" {
            cmd.push("--no-pager".into());
        }
        run_cmd(&cmd)
    }

    #[cfg(target_os = "macos")]
    {
        if which_on_path("launchctl").is_none() {
            eprintln!("cw mcp service: launchctl not found on PATH.");
            return 1;
        }
        let domain = format!("gui/{}", current_uid());
        let target = format!("{domain}/{LAUNCHD_LABEL}");
        let plist_str = default_launchd_plist_path(home)
            .to_string_lossy()
            .into_owned();
        return match action {
            "status" => run_cmd(&["launchctl".into(), "print".into(), target]),
            "start" => run_cmd(&["launchctl".into(), "bootstrap".into(), domain, plist_str]),
            "stop" => run_cmd(&["launchctl".into(), "bootout".into(), domain, plist_str]),
            "restart" => {
                let _ = run_cmd(&[
                    "launchctl".into(),
                    "bootout".into(),
                    domain.clone(),
                    plist_str.clone(),
                ]);
                run_cmd(&["launchctl".into(), "bootstrap".into(), domain, plist_str])
            }
            _ => 1,
        };
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (home, action);
        eprintln!(
            "cw mcp service: unsupported platform '{}'.",
            env::consts::OS
        );
        1
    }
}

fn logs_service(home: &Path, follow: bool, lines: usize) -> i32 {
    #[cfg(target_os = "linux")]
    {
        let _ = home;
        if which_on_path("journalctl").is_none() {
            eprintln!("cw mcp service: journalctl not found on PATH.");
            return 1;
        }
        let mut cmd: Vec<String> = vec![
            "journalctl".into(),
            "--user".into(),
            "-u".into(),
            SERVICE_NAME.into(),
            "-n".into(),
            lines.to_string(),
            "--no-pager".into(),
        ];
        if follow {
            cmd.push("-f".into());
        }
        run_cmd(&cmd)
    }

    #[cfg(target_os = "macos")]
    {
        let log_path = default_log_path(home);
        if !log_path.exists() {
            println!("No log file found at {}", log_path.display());
            return 0;
        }
        let mut cmd: Vec<String> = vec!["tail".into(), "-n".into(), lines.to_string()];
        if follow {
            cmd.push("-f".into());
        }
        cmd.push(log_path.to_string_lossy().into_owned());
        return run_cmd(&cmd);
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = (home, follow, lines);
        eprintln!(
            "cw mcp service: unsupported platform '{}'.",
            env::consts::OS
        );
        1
    }
}

/// CLI entry point for `cw mcp service ...` (and shorthand `cw mcp <action>`).
pub fn cmd_mcp_service(paths: &StorePaths, argv: &[String]) -> i32 {
    let Some((action, rest)) = argv.split_first() else {
        print_service_help();
        return 2;
    };

    match action.as_str() {
        "-h" | "--help" => {
            print_service_help();
            0
        }
        "install" => match parse_install_args(rest) {
            Ok(Some(args)) => install_service(&paths.home, args),
            Ok(None) => 0,
            Err(code) => code,
        },
        "uninstall" => {
            let mut purge = false;
            for arg in rest {
                match arg.as_str() {
                    "-h" | "--help" => {
                        print_uninstall_help();
                        return 0;
                    }
                    "--purge" => purge = true,
                    other => {
                        eprintln!("cw mcp service uninstall: unrecognized argument '{other}'");
                        return 2;
                    }
                }
            }
            uninstall_service(&paths.home, purge)
        }
        "status" | "start" | "stop" | "restart" => {
            if rest.iter().any(|a| a == "-h" || a == "--help") {
                print_control_help(action);
                return 0;
            }
            if let Some(other) = rest.first() {
                eprintln!("cw mcp service {action}: unrecognized argument '{other}'");
                return 2;
            }
            control_service(&paths.home, action)
        }
        "logs" => {
            let mut follow = false;
            let mut lines: usize = 50;
            let mut i = 0;
            while i < rest.len() {
                let arg = &rest[i];
                let (flag, inline_val) = match arg.split_once('=') {
                    Some((f, v)) if f == "--lines" => (f, Some(v)),
                    _ => (arg.as_str(), None),
                };
                match flag {
                    "-h" | "--help" => {
                        print_logs_help();
                        return 0;
                    }
                    "-f" | "--follow" => follow = true,
                    "-n" | "--lines" => {
                        let raw = if let Some(v) = inline_val {
                            v
                        } else {
                            i += 1;
                            let Some(v) = rest.get(i) else {
                                eprintln!("cw mcp service logs: option {flag} requires a value");
                                return 2;
                            };
                            v.as_str()
                        };
                        match raw.parse::<usize>() {
                            Ok(n) => lines = n,
                            Err(_) => {
                                eprintln!("cw mcp service logs: invalid line count '{raw}'");
                                return 2;
                            }
                        }
                    }
                    other => {
                        eprintln!("cw mcp service logs: unrecognized argument '{other}'");
                        return 2;
                    }
                }
                i += 1;
            }
            logs_service(&paths.home, follow, lines)
        }
        other => {
            eprintln!(
                "cw mcp service: invalid choice '{other}' (choose from {})",
                SERVICE_ACTIONS.join(", ")
            );
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_systemd_unit_quotes_paths_with_spaces() {
        let env_path = Path::new("/tmp/cw/mcp.env");
        let unit = render_systemd_unit(&["/path with spaces/cw".to_string()], env_path);
        assert!(unit.contains("EnvironmentFile=/tmp/cw/mcp.env"));
        assert!(unit.contains("ExecStart=\"/path with spaces/cw\" mcp"));
        assert!(unit.contains("WantedBy=default.target"));
    }

    #[test]
    fn render_launchd_plist_formats_valid_xml_with_sorted_env() {
        let env_vars = vec![
            ("CW_MCP_PORT".to_string(), "8788".to_string()),
            ("CW_MCP_ROOT".to_string(), "/work/a&b".to_string()),
            ("EMPTY".to_string(), String::new()),
        ];
        let xml = render_launchd_plist(
            &["/usr/local/bin/cw".to_string()],
            &env_vars,
            Path::new("/tmp/mcp.log"),
        );
        assert!(xml.contains("<key>Label</key>\n\t<string>com.crossweave.mcp</string>"));
        assert!(xml.contains("<string>/usr/local/bin/cw</string>\n\t\t<string>mcp</string>"));
        assert!(xml.contains("<key>CW_MCP_ROOT</key>\n\t\t<string>/work/a&amp;b</string>"));
        assert!(!xml.contains("EMPTY"));
        let port_pos = xml.find("CW_MCP_PORT").unwrap();
        let root_pos = xml.find("CW_MCP_ROOT").unwrap();
        assert!(port_pos < root_pos);
    }

    #[test]
    fn env_file_roundtrip_and_private_permissions() {
        let dir = env::temp_dir().join(format!("cw_mcp_svc_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let env_path = dir.join("mcp.env");

        let pairs = vec![
            ("CW_MCP_ROOT".to_string(), "/work/repo".to_string()),
            ("CW_MCP_PASSWORD".to_string(), "secret=with=eq".to_string()),
            ("SKIP_EMPTY".to_string(), String::new()),
        ];
        let text = format_env_file(&pairs);
        write_private_file(&env_path, text.as_bytes(), 0o600).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&env_path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }

        let parsed = read_env_file(&env_path);
        assert_eq!(
            parsed.get("CW_MCP_ROOT").map(String::as_str),
            Some("/work/repo")
        );
        assert_eq!(
            parsed.get("CW_MCP_PASSWORD").map(String::as_str),
            Some("secret=with=eq")
        );
        assert!(!parsed.contains_key("SKIP_EMPTY"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn is_native_binary_distinguishes_elf_from_script() {
        let dir = env::temp_dir().join(format!("cw_mcp_bin_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let script = dir.join("cw-script");
        fs::write(&script, "#!/bin/sh\necho hi\n").unwrap();
        let elf = dir.join("cw-elf");
        fs::write(&elf, b"\x7fELF\x02\x01\x01\x00").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
            fs::set_permissions(&elf, fs::Permissions::from_mode(0o755)).unwrap();
        }

        assert!(!is_native_binary(&script));
        assert!(is_native_binary(&elf));

        let _ = fs::remove_dir_all(&dir);
    }
}

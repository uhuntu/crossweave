use std::env;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use cw_core::{cli, VERSION};

fn main() -> ExitCode {
    let args: Vec<String> = env::args().collect();
    let argv = if args.len() > 1 { &args[1..] } else { &[] };

    if let Some(first) = argv.first().map(String::as_str) {
        if first == "-v" || first == "--version" {
            println!("crossweave {VERSION}");
            return ExitCode::SUCCESS;
        }
    }

    if let Some((tool, rest)) = argv.split_first() {
        if cli::is_tool(tool) {
            let (cleaned, no_context) = cli::strip_no_context(rest);
            let cw_context_env = env::var("CW_CONTEXT").ok();
            let needs_context = !no_context
                && cli::wants_context(tool, &cleaned, cw_context_env.as_deref());
            let starts_session = cli::starts_session(tool, &cleaned);
            let force_native = env::var("CW_RUST_EXEC")
                .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
                .unwrap_or(false);

            if force_native || (!needs_context && !starts_session) {
                match cli::build_command(tool, &cleaned) {
                    Ok(cmd) => return exec_or_die(&cmd),
                    Err(err) => {
                        eprintln!("cw: {err}");
                        return ExitCode::from(1);
                    }
                }
            }
        }
    }

    delegate_to_python(argv)
}

fn exec_or_die(cmd: &[String]) -> ExitCode {
    if cmd.is_empty() {
        return ExitCode::from(1);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let err = Command::new(&cmd[0]).args(&cmd[1..]).exec();
        if err.kind() == std::io::ErrorKind::NotFound {
            eprintln!("cw: '{}' not found on PATH", cmd[0]);
            return ExitCode::from(127);
        }
        eprintln!("cw: failed to execute '{}': {err}", cmd[0]);
        ExitCode::from(1)
    }
    #[cfg(not(unix))]
    {
        match Command::new(&cmd[0]).args(&cmd[1..]).status() {
            Ok(status) => ExitCode::from(status.code().unwrap_or(1) as u8),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                eprintln!("cw: '{}' not found on PATH", cmd[0]);
                ExitCode::from(127)
            }
            Err(err) => {
                eprintln!("cw: failed to execute '{}': {err}", cmd[0]);
                ExitCode::from(1)
            }
        }
    }
}

fn find_python_repo() -> Option<PathBuf> {
    if let Ok(explicit) = env::var("CW_PY_REPO") {
        let p = PathBuf::from(explicit);
        if p.join("src").join("crossweave").is_dir() {
            return Some(p);
        }
    }

    if let Ok(exe) = env::current_exe() {
        let resolved = exe.canonicalize().unwrap_or(exe);
        for ancestor in resolved.ancestors() {
            if ancestor.join("src").join("crossweave").is_dir() {
                return Some(ancestor.to_path_buf());
            }
        }
    }

    if let Ok(cwd) = env::current_dir() {
        for ancestor in cwd.ancestors() {
            if ancestor.join("src").join("crossweave").is_dir() {
                return Some(ancestor.to_path_buf());
            }
        }
    }

    if let Some(home) = env::var_os("HOME").map(PathBuf::from) {
        let shared = home.join(".local").join("share").join("crossweave");
        if shared.join("src").join("crossweave").is_dir() {
            return Some(shared);
        }
    }

    None
}

fn delegate_to_python(argv: &[String]) -> ExitCode {
    let py = env::var("CW_PY_BIN").unwrap_or_else(|_| {
        if cfg!(windows) {
            "python".to_string()
        } else {
            "python3".to_string()
        }
    });

    if let Some(repo) = find_python_repo() {
        let shim = repo.join("bin").join("cw");
        if shim.is_file() {
            let mut cmd = vec![py, shim.to_string_lossy().into_owned()];
            cmd.extend(argv.iter().cloned());
            return exec_or_die(&cmd);
        }
        let src = repo.join("src");
        if Path::new(&src).is_dir() {
            let existing = env::var_os("PYTHONPATH");
            let mut paths = vec![src];
            if let Some(ex) = existing {
                paths.extend(env::split_paths(&ex));
            }
            if let Ok(joined) = env::join_paths(paths) {
                env::set_var("PYTHONPATH", joined);
            }
        }
    }

    let mut cmd = vec![
        py,
        "-c".to_string(),
        "from crossweave.cli import main; main()".to_string(),
    ];
    cmd.extend(argv.iter().cloned());
    exec_or_die(&cmd)
}

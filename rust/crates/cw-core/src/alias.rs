use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::common::{read_json, StorePaths};

const PROTECTED: &[&str] = &["cw", "cx", "crossweave"];
const RESERVED: &[&str] = &["CON", "PRN", "AUX", "NUL"];

fn alias_bin_dir(paths: &StorePaths) -> PathBuf {
    env::var_os("CROSSWEAVE_BIN_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| paths.home.join(".local").join("bin"))
}

fn alias_manifest(paths: &StorePaths) -> PathBuf {
    paths
        .home
        .join(".config")
        .join("crossweave")
        .join("aliases.json")
}

fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !first.is_ascii_alphanumeric() {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
}

fn read_manifest(manifest_path: &Path) -> Vec<String> {
    let Some(Value::Object(map)) = read_json(manifest_path) else {
        return Vec::new();
    };
    let Some(Value::Array(arr)) = map.get("names") else {
        return Vec::new();
    };
    arr.iter()
        .filter_map(|v| v.as_str().map(ToString::to_string))
        .collect()
}

fn write_manifest(manifest_path: &Path, names: &[String]) -> std::io::Result<()> {
    if let Some(parent) = manifest_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let unique: Vec<String> = names
        .iter()
        .cloned()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let body =
        serde_json::to_vec_pretty(&json!({ "names": unique })).map_err(std::io::Error::other)?;
    let tmp = manifest_path.with_file_name(format!("aliases.{}.tmp", std::process::id()));
    fs::write(&tmp, body)?;
    fs::rename(&tmp, manifest_path)?;
    Ok(())
}

fn launcher_path(bin_dir: &Path, name: &str) -> PathBuf {
    if cfg!(windows) {
        bin_dir.join(format!("{name}.cmd"))
    } else {
        bin_dir.join(name)
    }
}

fn write_launcher(bin_dir: &Path, name: &str, target_exe: &Path) -> std::io::Result<PathBuf> {
    fs::create_dir_all(bin_dir)?;
    let path = launcher_path(bin_dir, name);
    #[cfg(windows)]
    {
        let body = format!("@echo off\r\n\"{}\" %*\r\n", target_exe.display());
        fs::write(&path, body)?;
    }
    #[cfg(not(windows))]
    {
        if fs::symlink_metadata(&path).is_ok() {
            let _ = fs::remove_file(&path);
        }
        if std::os::unix::fs::symlink(target_exe, &path).is_err() {
            use std::os::unix::fs::PermissionsExt;
            let body = format!("#!/bin/sh\nexec \"{}\" \"$@\"\n", target_exe.display());
            fs::write(&path, body)?;
            let mut perms = fs::metadata(&path)?.permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&path, perms)?;
        }
    }
    Ok(path)
}

fn remove_launcher(bin_dir: &Path, name: &str) {
    for suffix in [".cmd", ""] {
        let p = bin_dir.join(format!("{name}{suffix}"));
        if fs::symlink_metadata(&p).is_ok() {
            let _ = fs::remove_file(&p);
        }
    }
}

fn validate(names: &[String], bin_dir: &Path, manifest_path: &Path) -> bool {
    let manifest = read_manifest(manifest_path);
    for name in names {
        if !valid_name(name) {
            eprintln!(
                "cw alias: '{name}' is not a valid command name \
                 (letters, digits, . _ - only -- the union of filename, \
                 PyPI-name and shell-word rules)"
            );
            return false;
        }
        if RESERVED.contains(&name.to_ascii_uppercase().as_str()) {
            eprintln!("cw alias: '{name}' is a reserved device name on Windows");
            return false;
        }
        if PROTECTED.contains(&name.as_str()) {
            eprintln!(
                "cw alias: '{name}' is crossweave's own command -- an alias \
                 on top of it could only shadow it"
            );
            return false;
        }
        let existing = launcher_path(bin_dir, name);
        if fs::symlink_metadata(&existing).is_ok() && !manifest.iter().any(|n| n == name) {
            eprintln!(
                "cw alias: {} already exists and was not created by \
                 `cw alias` -- remove it first if it is yours",
                existing.display()
            );
            return false;
        }
    }
    true
}

pub fn cmd_alias(paths: &StorePaths, argv: &[String]) -> i32 {
    if argv.is_empty() || !matches!(argv[0].as_str(), "add" | "list" | "remove") {
        eprintln!(
            "Usage: cw alias add <name>... | list | remove <name>...\n  \
             add with no names re-creates every name in the manifest \
             (the fresh-machine restore)."
        );
        return 2;
    }

    let sub = argv[0].as_str();
    let rest = &argv[1..];
    let bin_dir = alias_bin_dir(paths);
    let manifest_path = alias_manifest(paths);

    if sub == "list" {
        let names = read_manifest(&manifest_path);
        if names.is_empty() {
            println!("(no personal aliases -- `cw alias add <name>` creates one)");
            return 0;
        }
        for name in names {
            let path = launcher_path(&bin_dir, &name);
            let state = if path.is_file() { "ok" } else { "MISSING" };
            println!("{name}  {state}  {}", path.display());
        }
        return 0;
    }

    let mut names: Vec<String> = rest.to_vec();
    if sub == "add" && names.is_empty() {
        let manifest = read_manifest(&manifest_path);
        for name in &manifest {
            if PROTECTED.contains(&name.as_str()) {
                eprintln!("skipping {name}: now crossweave's own command");
            }
        }
        names = manifest
            .into_iter()
            .filter(|n| !PROTECTED.contains(&n.as_str()))
            .collect();
        if names.is_empty() {
            if !read_manifest(&manifest_path).is_empty() {
                return 0;
            }
            eprintln!("cw alias: nothing to restore -- the manifest is empty");
            return 1;
        }
        eprintln!("restoring: {}", names.join(", "));
    }

    if names.is_empty() {
        eprintln!("cw alias: {sub} requires at least one name");
        return 2;
    }

    if !validate(&names, &bin_dir, &manifest_path) {
        return 1;
    }

    if sub == "remove" {
        for name in &names {
            remove_launcher(&bin_dir, name);
        }
        let kept: Vec<String> = read_manifest(&manifest_path)
            .into_iter()
            .filter(|n| !names.iter().any(|rm| rm == n))
            .collect();
        if let Err(err) = write_manifest(&manifest_path, &kept) {
            eprintln!("cw alias: {err}");
            return 1;
        }
        for name in &names {
            println!("removed {name}");
        }
        return 0;
    }

    let target_exe = env::current_exe().unwrap_or_else(|_| PathBuf::from("cw"));
    for name in &names {
        match write_launcher(&bin_dir, name, &target_exe) {
            Ok(path) => {
                println!("linked {} -> {}", path.display(), target_exe.display());
            }
            Err(err) => {
                eprintln!("cw alias: {err}");
                return 1;
            }
        }
    }
    let mut all = read_manifest(&manifest_path);
    all.extend(names);
    if let Err(err) = write_manifest(&manifest_path, &all) {
        eprintln!("cw alias: {err}");
        return 1;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn alias_lifecycle_and_validation() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let tmp = std::env::temp_dir().join(format!("cw_alias_test_{nanos}"));
        let _paths = StorePaths::for_home(&tmp);
        let bin_dir = tmp.join(".local/bin");
        let manifest = tmp.join(".config/crossweave/aliases.json");

        assert!(valid_name("xx"));
        assert!(valid_name("x.y-z_1"));
        assert!(!valid_name("x#"));
        assert!(!valid_name("-foo"));

        assert!(!validate(&["xx".into(), "x#".into()], &bin_dir, &manifest));
        assert!(!validate(&["cw".into()], &bin_dir, &manifest));
        assert!(!validate(&["CON".into()], &bin_dir, &manifest));
        assert!(validate(&["xx".into(), "zz".into()], &bin_dir, &manifest));

        let _ = fs::remove_dir_all(&tmp);
    }
}

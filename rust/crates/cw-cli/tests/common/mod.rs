//! Golden reference outputs for the integration tests.
//!
//! The stage tests used to run the Python implementation next to the Rust binary and compare
//! the two. The Python outputs are now recorded under `tests/fixtures/golden/<name>.json` and
//! [`Golden`] hands them back in the same order the test asks for them. See
//! `tests/fixtures/README.md` for the format and how to re-bless.
#![allow(dead_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Output};

use serde_json::{json, Map, Value};

/// True when the reference outputs should be rewritten from the current producers.
pub fn blessing() -> bool {
    std::env::var("CW_BLESS").map(|v| v == "1").unwrap_or(false)
}

fn fixtures_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join("golden")
}

/// The recorded reference outputs of one test, consumed in order.
pub struct Golden {
    name: String,
    path: PathBuf,
    bless: bool,
    calls: Vec<Value>,
    pos: usize,
    subs: Vec<(String, String)>,
    now: bool,
}

impl Golden {
    /// Opens `tests/fixtures/golden/<name>.json`. `name` may contain `/` for a subdirectory.
    pub fn new(name: &str) -> Self {
        let path = fixtures_dir().join(format!("{name}.json"));
        let bless = blessing();
        let calls = if bless {
            Vec::new()
        } else {
            let text = fs::read_to_string(&path).unwrap_or_else(|e| {
                panic!("missing golden file {}: {e} (run with CW_BLESS=1)", path.display())
            });
            let doc: Value = serde_json::from_str(&text).unwrap();
            doc["calls"].as_array().cloned().unwrap_or_default()
        };
        Self {
            name: name.to_string(),
            path,
            bless,
            calls,
            pos: 0,
            subs: Vec::new(),
            now: false,
        }
    }

    /// Writes `actual` as `placeholder` in recorded outputs and expands it again on replay.
    /// Register longer paths before the paths that contain them.
    pub fn sub(&mut self, placeholder: &str, actual: impl AsRef<Path>) {
        let actual = actual.as_ref().to_string_lossy().into_owned();
        if self.subs.iter().any(|(p, a)| p == placeholder && *a == actual) {
            return;
        }
        self.subs.push((placeholder.to_string(), actual));
    }

    /// Also records the current UTC minute (`YYYY-MM-DD HH:MM` and `YYYY-MM-DDTHH:MM`) as
    /// `$NOW` and replays it as the minute of the replay, for outputs that print "built at now".
    /// Like the old side-by-side comparison, this can fail when a minute boundary falls between
    /// the command and the comparison.
    pub fn sub_now(&mut self) {
        self.now = true;
    }

    fn all_subs(&self) -> Vec<(String, String)> {
        let mut subs = self.subs.clone();
        if self.now {
            let iso = iso_utc(std::time::SystemTime::now());
            subs.push(("$NOW_T".into(), iso[..16].to_string()));
            subs.push(("$NOW_SP".into(), iso[..16].replace('T', " ")));
        }
        // Today's date shows up in note and answer file names. Recorded as $TODAY and
        // replayed as the day of the run, so the goldens don't expire at midnight UTC.
        let iso = iso_utc(std::time::SystemTime::now());
        subs.push(("$TODAY".into(), iso[..10].to_string()));
        subs
    }

    fn normalise(&self, text: &str) -> String {
        let mut out = text.to_string();
        for (placeholder, actual) in &self.all_subs() {
            out = out.replace(actual.as_str(), placeholder);
        }
        out
    }

    fn expand(&self, text: &str) -> String {
        let mut out = text.to_string();
        for (placeholder, actual) in self.all_subs().iter().rev() {
            out = out.replace(placeholder.as_str(), actual);
        }
        out
    }

    fn next(&mut self, label: &str) -> Value {
        let Some(call) = self.calls.get(self.pos).cloned() else {
            panic!(
                "{}: no recorded call #{} ({label}); re-bless with CW_BLESS=1",
                self.name, self.pos
            );
        };
        assert_eq!(
            call["label"].as_str(),
            Some(label),
            "{}: recorded call #{} is for a different command",
            self.name,
            self.pos
        );
        self.pos += 1;
        call
    }

    /// The reference result of a command. `produce` runs only when blessing.
    /// Temp paths in `label` are replaced by their placeholders.
    pub fn output(&mut self, label: &str, produce: impl FnOnce() -> Output) -> Output {
        let label = &self.normalise(label);
        if self.bless {
            let out = produce();
            let mut call = Map::new();
            call.insert("label".into(), json!(label));
            call.insert("code".into(), json!(out.status.code()));
            for (key, bytes) in [("stdout", &out.stdout), ("stderr", &out.stderr)] {
                match std::str::from_utf8(bytes) {
                    Ok(text) => call.insert(key.into(), json!(self.normalise(text))),
                    Err(_) => call.insert(format!("{key}_hex"), json!(hex(bytes))),
                };
            }
            self.calls.push(Value::Object(call));
            return out;
        }
        let call = self.next(label);
        let bytes = |key: &str| -> Vec<u8> {
            if let Some(text) = call[key].as_str() {
                self.expand(text).into_bytes()
            } else {
                unhex(call[format!("{key}_hex")].as_str().unwrap_or(""))
            }
        };
        Output {
            status: exit_status(call["code"].as_i64().map(|c| c as i32)),
            stdout: bytes("stdout"),
            stderr: bytes("stderr"),
        }
    }

    /// A recorded JSON value (for files the reference wrote). `produce` runs only when blessing.
    pub fn value(&mut self, label: &str, produce: impl FnOnce() -> Value) -> Value {
        let label = &self.normalise(label);
        if self.bless {
            let value = produce();
            let text = self.normalise(&serde_json::to_string(&value).unwrap());
            let stored: Value = serde_json::from_str(&text).unwrap();
            self.calls.push(json!({"label": label, "value": stored}));
            return value;
        }
        let call = self.next(label);
        let text = self.expand(&serde_json::to_string(&call["value"]).unwrap());
        serde_json::from_str(&text).unwrap()
    }

    /// A recorded string (e.g. a file the reference wrote). `produce` runs only when blessing.
    pub fn text(&mut self, label: &str, produce: impl FnOnce() -> String) -> String {
        let value = self.value(label, || Value::String(produce()));
        value.as_str().unwrap_or_default().to_string()
    }
}

impl Drop for Golden {
    fn drop(&mut self) {
        if std::thread::panicking() {
            return;
        }
        if self.bless {
            fs::create_dir_all(self.path.parent().unwrap()).unwrap();
            let doc = json!({"calls": self.calls});
            let mut text = serde_json::to_string_pretty(&doc).unwrap();
            text.push('\n');
            fs::write(&self.path, text).unwrap();
        } else {
            assert_eq!(
                self.pos,
                self.calls.len(),
                "{}: only {} of {} recorded calls were used; re-bless with CW_BLESS=1",
                self.name,
                self.pos,
                self.calls.len()
            );
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).unwrap())
        .collect()
}

#[cfg(unix)]
fn exit_status(code: Option<i32>) -> ExitStatus {
    use std::os::unix::process::ExitStatusExt;
    // A missing code means the reference was killed by a signal; replay it as SIGKILL.
    match code {
        Some(c) => ExitStatus::from_raw((c & 0xff) << 8),
        None => ExitStatus::from_raw(9),
    }
}

#[cfg(windows)]
fn exit_status(code: Option<i32>) -> ExitStatus {
    use std::os::windows::process::ExitStatusExt;
    ExitStatus::from_raw(code.unwrap_or(1) as u32)
}

/// Last path component of [`stable_root`]. Long enough that the truncated CWD column of
/// `cw sessions` shows only this name, never the random part of the temp path.
pub const STABLE_ROOT_NAME: &str = "cw_golden_root_with_a_name_long_enough_for_tails";

/// A fresh temp directory `<tmp>/<prefix>_<nanos>/<STABLE_ROOT_NAME>`. Remove it with
/// [`remove_stable_root`].
pub fn stable_root(prefix: &str) -> PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let outer = std::env::temp_dir().join(format!("{prefix}_{nanos}_{seq}"));
    let root = outer.join(STABLE_ROOT_NAME);
    fs::create_dir_all(&root).unwrap();
    root
}

pub fn remove_stable_root(root: &Path) {
    if root.file_name().and_then(|n| n.to_str()) == Some(STABLE_ROOT_NAME) {
        let _ = fs::remove_dir_all(root.parent().unwrap());
    } else {
        let _ = fs::remove_dir_all(root);
    }
}

/// `t` as `YYYY-MM-DDTHH:MM:SSZ`.
pub fn iso_utc(t: std::time::SystemTime) -> String {
    let secs = t.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // Civil-from-days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// POSIX sh functions for fake tools: `json_str S` prints S as the inside of a JSON string and
/// `json_args ARGS...` prints the arguments as a JSON array (non-ASCII is kept as is).
pub const SH_JSON: &str = r#"json_str() {
    # The extra newline makes awk see a final (possibly empty) line, keeping trailing newlines.
    printf '%s\n' "$1" | awk '
    BEGIN { for (i = 1; i < 32; i++) ctl[sprintf("%c", i)] = sprintf("\\u%04x", i) }
    {
        out = ""
        for (i = 1; i <= length($0); i++) {
            c = substr($0, i, 1)
            if (c == "\\") c = "\\\\"
            else if (c == "\"") c = "\\\""
            else if (c == "\t") c = "\\t"
            else if (c == "\r") c = "\\r"
            else if (c in ctl) c = ctl[c]
            out = out c
        }
        printf "%s%s", (NR > 1 ? "\\n" : ""), out
    }'
}
json_args() {
    out='['
    sep=''
    for arg in "$@"; do
        out="$out$sep\"$(json_str "$arg")\""
        sep=', '
    done
    printf '%s]' "$out"
}
"#;

/// Writes an executable `#!/bin/sh` script with [`SH_JSON`] available.
#[cfg(unix)]
pub fn install_sh(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    fs::write(&path, format!("#!/bin/sh\n{SH_JSON}\n{body}")).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    path
}

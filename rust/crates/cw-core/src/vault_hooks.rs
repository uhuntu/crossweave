use std::path::Path;
use std::sync::OnceLock;

use serde_json::Value;

use crate::common::StorePaths;

pub struct VaultHooks {
    pub cmd_note: fn(&StorePaths, &[String]) -> i32,
    pub export_notes: fn(&Path) -> Vec<Value>,
    pub mirror_remote_notes: fn(&StorePaths, &str, &[Value]) -> Option<usize>,
}

static HOOKS: OnceLock<VaultHooks> = OnceLock::new();

pub fn register(hooks: VaultHooks) {
    let _ = HOOKS.set(hooks);
}

pub fn get() -> Option<&'static VaultHooks> {
    HOOKS.get()
}

pub mod ask;
pub mod autoexport;
pub mod exporter;
pub mod lint;
pub mod llmwiki;
pub mod note;
pub mod wiki;

pub fn register_hooks() {
    cw_core::vault_hooks::register(cw_core::vault_hooks::VaultHooks {
        cmd_note: note::cmd_note,
        export_notes: note::export_notes,
        mirror_remote_notes: note::mirror_remote_notes,
    });
}

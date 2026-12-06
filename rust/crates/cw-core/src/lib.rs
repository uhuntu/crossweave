pub mod cache;
pub mod cli;
pub mod color;
pub mod common;
pub mod list;
pub mod model;
pub mod render;
pub mod resume;
pub mod retrieval;
pub mod scan;
pub mod search;
pub mod show;
pub mod stores;
pub mod vault_index;
pub mod zcode;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

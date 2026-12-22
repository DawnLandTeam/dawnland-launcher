pub mod backend;
pub mod background;
pub mod cache;
pub mod crash_history;
pub mod curseforge;
pub mod fabric;
pub mod forge;
pub mod fs_utils;
pub mod instance_icon;
pub mod java;
pub mod launcher;
pub mod manager;
pub mod mod_loader;
pub mod mod_duplicate;
pub mod mod_parser;
pub mod modpack;
pub mod modrinth;
pub mod mojang;
pub mod ping;
pub mod server;
pub mod task;
pub mod utils;

// Re-export types from mojang for easier importing
pub use crate::core::mojang::VanillaVersion;

// Re-export modrinth types
pub use crate::core::modrinth::{OnlineModpackVersion, UnifiedModFile, UnifiedModProject};
pub mod security;
pub mod settings;
pub mod ai;
pub mod hash;
pub mod jvm_tuner;
pub mod resource_naming;
pub mod resource_rename_ops;
pub mod screenshots;
pub mod statistics;
pub mod storage;
pub mod drop_install;
pub mod translation;

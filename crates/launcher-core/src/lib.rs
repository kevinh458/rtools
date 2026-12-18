pub mod app_scanner;
pub mod db;
pub mod fuzzy;
pub mod icon_util;
pub mod panel;
pub mod plugin;
pub mod settings;
pub mod store;
pub mod wasm_plugin;
pub mod win_util;

use std::path::PathBuf;

/// Returns the base data directory for RTools (`%LOCALAPPDATA%\RTools`).
/// Migrates existing files from the legacy `cpui-tools` directory on first run if present.
pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let dir = base.join("RTools");
    if !dir.exists() {
        let legacy = base.join("cpui-tools");
        if legacy.exists() {
            let _ = std::fs::create_dir_all(&dir);
            if let Ok(rd) = std::fs::read_dir(&legacy) {
                for entry in rd.flatten() {
                    let src = entry.path();
                    if src.is_file()
                        && let Some(name) = src.file_name()
                    {
                        let _ = std::fs::copy(&src, dir.join(name));
                    }
                }
            }
        }
    }
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Returns the plugins installation directory (`%LOCALAPPDATA%\RTools\plugins`).
pub fn plugins_dir() -> PathBuf {
    let dir = data_dir().join("plugins");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Loads JSON from `data_dir()/<filename>`, returning `T::default()` if absent or invalid.
pub fn load_json<T: serde::de::DeserializeOwned + Default>(filename: &str) -> T {
    let path = data_dir().join(filename);
    std::fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

/// Saves JSON pretty-printed to `data_dir()/<filename>` via an atomic temp-file swap.
pub fn save_json<T: serde::Serialize>(filename: &str, value: &T) -> Result<(), String> {
    let path = data_dir().join(filename);
    let tmp = data_dir().join(format!("{filename}.{}.tmp", std::process::id()));
    let content = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    std::fs::write(&tmp, content).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, &path)
        .or_else(|_| {
            let _ = std::fs::remove_file(&path);
            std::fs::rename(&tmp, &path)
        })
        .map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            e.to_string()
        })
}

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::PathBuf;

use crate::plugin::{DynamicPluginManifest, InstalledDynamicPlugin};

/// Default free registry URL (GitHub Raw / jsDelivr CDN / Gitee / Cloudflare Pages).
pub const DEFAULT_REGISTRY_URL: &str =
    "https://cdn.jsdelivr.net/gh/YOUR_GITHUB_USER/cpui-tools-plugins@main/registry.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoreSettings {
    pub registry_url: String,
    pub mirror_prefix: String,
}

impl Default for StoreSettings {
    fn default() -> Self {
        Self {
            registry_url: DEFAULT_REGISTRY_URL.to_string(),
            mirror_prefix: String::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemotePluginEntry {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub author: String,
    pub keywords: Vec<String>,
    /// Direct download URL to the compiled Windows `.exe` binary (e.g. GitHub Releases asset).
    pub download_url: String,
    /// Optional hex SHA-256 checksum for integrity verification.
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub size_kb: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RemoteRegistry {
    #[serde(default)]
    pub registry_name: String,
    #[serde(default)]
    pub plugins: Vec<RemotePluginEntry>,
}

/// Fetches a remote plugin registry JSON from GitHub Raw / jsDelivr / Cloudflare Pages / Gitee.
pub fn fetch_registry(url: &str) -> Result<RemoteRegistry, String> {
    let url = url.trim();
    if url.is_empty() {
        return Err("请先填写插件源 registry.json 地址".to_string());
    }
    // Also allow testing with a local file path!
    if !url.starts_with("http://") && !url.starts_with("https://") {
        let content = std::fs::read_to_string(url)
            .map_err(|e| format!("读取本地插件源失败 ({url}): {e}"))?;
        return serde_json::from_str(&content).map_err(|e| format!("解析 registry.json 失败: {e}"));
    }

    let resp = ureq::get(url)
        .timeout(std::time::Duration::from_secs(12))
        .call()
        .map_err(|e| format!("拉取远程插件列表失败: {e}"))?;
    let body = resp
        .into_string()
        .map_err(|e| format!("读取响应内容失败: {e}"))?;
    serde_json::from_str(&body).map_err(|e| format!("解析 registry.json 失败: {e}"))
}

/// Downloads, verifies (SHA-256), and installs a remote Rust plugin into `%LOCALAPPDATA%\cpui-tools\plugins\<id>\`.
pub fn install_remote_plugin(
    entry: &RemotePluginEntry,
    mirror_prefix: &str,
) -> Result<InstalledDynamicPlugin, String> {
    let url = if mirror_prefix.trim().is_empty() {
        entry.download_url.clone()
    } else {
        format!(
            "{}/{}",
            mirror_prefix.trim().trim_end_matches('/'),
            entry.download_url.trim_start_matches('/')
        )
    };

    let resp = ureq::get(&url)
        .timeout(std::time::Duration::from_secs(60))
        .call()
        .map_err(|e| format!("下载插件 {} 失败: {e}", entry.name))?;

    let mut bytes = Vec::new();
    resp.into_reader()
        .take(64 * 1024 * 1024)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("读取插件安装包失败: {e}"))?;

    if !entry.sha256.trim().is_empty() {
        let mut hasher = Sha256::new();
        hasher.update(&bytes);
        let actual = format!("{:x}", hasher.finalize());
        if actual != entry.sha256.trim().to_lowercase() {
            return Err(format!(
                "SHA-256 校验失败！预期 {}，实际 {}",
                entry.sha256, actual
            ));
        }
    }

    let plugin_dir = crate::plugins_dir().join(&entry.id);
    std::fs::create_dir_all(&plugin_dir).map_err(|e| format!("创建插件目录失败: {e}"))?;

    let exe_name = format!("{}.exe", entry.id);
    let exe_path = plugin_dir.join(&exe_name);
    std::fs::write(&exe_path, &bytes).map_err(|e| format!("写入插件二进制失败: {e}"))?;

    let manifest = DynamicPluginManifest {
        id: entry.id.clone(),
        name: entry.name.clone(),
        version: entry.version.clone(),
        description: entry.description.clone(),
        author: entry.author.clone(),
        keywords: entry.keywords.clone(),
        features: Vec::new(),
        entry: exe_name,
    };
    let manifest_path = plugin_dir.join("plugin.json");
    let manifest_json =
        serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?;
    std::fs::write(manifest_path, manifest_json)
        .map_err(|e| format!("写入 plugin.json 失败: {e}"))?;

    Ok(InstalledDynamicPlugin {
        manifest,
        dir: plugin_dir,
        exe_path,
    })
}

/// Removes an installed dynamic plugin directory.
pub fn uninstall_plugin(id: &str) -> Result<(), String> {
    let dir = crate::plugins_dir().join(id);
    if dir.exists() {
        std::fs::remove_dir_all(&dir).map_err(|e| format!("卸载插件失败: {e}"))?;
    }
    Ok(())
}

/// Scans `%LOCALAPPDATA%\cpui-tools\plugins` for installed dynamic Rust plugins.
pub fn load_installed_dynamic_plugins() -> Vec<InstalledDynamicPlugin> {
    let root = crate::plugins_dir();
    let Ok(rd) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut list = Vec::new();
    for entry in rd.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let manifest_path = dir.join("plugin.json");
        let Ok(raw) = std::fs::read_to_string(&manifest_path) else {
            continue;
        };
        let Ok(manifest) = serde_json::from_str::<DynamicPluginManifest>(&raw) else {
            continue;
        };
        let exe_path: PathBuf = dir.join(&manifest.entry);
        if exe_path.exists() {
            list.push(InstalledDynamicPlugin {
                manifest,
                dir,
                exe_path,
            });
        }
    }
    list
}

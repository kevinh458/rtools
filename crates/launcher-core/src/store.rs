use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::io::Read;
use std::path::PathBuf;

use crate::plugin::{DynamicFeatureSpec, DynamicPluginManifest, InstalledDynamicPlugin};

/// Default free registry URL (Cloudflare Pages direct CDN, synced automatically by GitHub Actions).
pub const DEFAULT_REGISTRY_URL: &str = "https://rtools-plugins.pages.dev/registry.json";

/// Default Cloudflare Pages manifest URL for RTools main application releases (direct CN CDN).
pub const DEFAULT_APP_RELEASE_URL: &str = "https://rtools-releases.pages.dev/latest.json";

/// GitHub repository for RTools main application releases (`owner/repo`).
pub const APP_GITHUB_REPO: &str = "kevinh458/rtools";

/// Fallback public GitHub acceleration prefixes used only when direct GitHub access fails
/// and the user has not configured a custom mirror prefix.
const FALLBACK_GITHUB_MIRRORS: &[&str] = &["https://ghfast.top", "https://gh-proxy.com"];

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
    #[serde(default)]
    pub badge: String,
    /// Optional icon URL or built-in icon key.
    #[serde(default)]
    pub icon: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub min_rtools: String,
    #[serde(default)]
    pub panel_protocol: Option<u32>,
    #[serde(default)]
    pub permissions: Vec<String>,
    pub keywords: Vec<String>,
    #[serde(default)]
    pub matchers: Vec<String>,
    #[serde(default)]
    pub features: Vec<DynamicFeatureSpec>,
    /// Direct download URL to the compiled Windows `.exe` binary (e.g. GitHub Releases asset).
    pub download_url: String,
    /// Optional hex SHA-256 checksum for integrity verification.
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub size_kb: u64,
    #[serde(default)]
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RemoteRegistry {
    #[serde(default)]
    pub registry_name: String,
    #[serde(default)]
    pub plugins: Vec<RemotePluginEntry>,
}

/// Information about the latest RTools application release (from Cloudflare Pages CDN or GitHub Releases).
#[derive(Debug, Clone)]
pub struct AppReleaseInfo {
    pub version: String,
    pub tag_name: String,
    pub name: String,
    pub notes: String,
    pub html_url: String,
    pub setup_url: Option<String>,
    pub setup_sha256: Option<String>,
    pub portable_url: Option<String>,
    pub portable_sha256: Option<String>,
    pub published_at: String,
    pub has_update: bool,
}

#[derive(Debug, Clone, Deserialize)]
struct StaticReleaseManifest {
    #[serde(default)]
    version: String,
    #[serde(default)]
    tag_name: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    notes: String,
    #[serde(default)]
    html_url: String,
    #[serde(default)]
    setup_url: Option<String>,
    #[serde(default)]
    setup_sha256: Option<String>,
    #[serde(default)]
    portable_url: Option<String>,
    #[serde(default)]
    portable_sha256: Option<String>,
    #[serde(default)]
    published_at: String,
}

/// Parses a SemVer-like version string (e.g. `"v1.2.3"`, `"0.2.0-beta.1"`) into
/// `(major, minor, patch, is_stable, prerelease)`.
fn parse_semver(raw: &str) -> (u64, u64, u64, bool, String) {
    let s = raw.trim().trim_start_matches(['v', 'V']);
    let (core, pre) = match s.split_once('-') {
        Some((c, p)) => (c, p.to_string()),
        None => (s, String::new()),
    };
    let mut parts = core.split('.').map(|p| p.parse::<u64>().unwrap_or(0));
    let major = parts.next().unwrap_or(0);
    let minor = parts.next().unwrap_or(0);
    let patch = parts.next().unwrap_or(0);
    let is_stable = pre.is_empty();
    (major, minor, patch, is_stable, pre)
}

/// Compares two SemVer-like strings (`"v1.2.0"` vs `"1.10.0"`).
pub fn compare_versions(a: &str, b: &str) -> Ordering {
    let pa = parse_semver(a);
    let pb = parse_semver(b);
    (pa.0, pa.1, pa.2, pa.3, &pa.4).cmp(&(pb.0, pb.1, pb.2, pb.3, &pb.4))
}

/// Returns `true` if `candidate` is strictly newer than `current`.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    compare_versions(candidate, current) == Ordering::Greater
}

/// Evaluates whether `current` satisfies a comma-separated SemVer constraint string
/// such as `">=0.2.2"` or `">=0.2.2, <1.0.0"`. Empty range always returns `true`.
pub fn satisfies_version_range(current: &str, range: &str) -> bool {
    let trimmed = range.trim();
    if trimmed.is_empty() {
        return true;
    }
    for part in trimmed.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (op, bound) = [">=", "<=", ">", "<", "="]
            .into_iter()
            .find_map(|op| part.strip_prefix(op).map(|b| (op, b.trim())))
            .unwrap_or((">=", part));
        let ord = compare_versions(current, bound);
        let ok = match op {
            ">=" => ord != Ordering::Less,
            "<=" => ord != Ordering::Greater,
            ">" => ord == Ordering::Greater,
            "<" => ord == Ordering::Less,
            _ => ord == Ordering::Equal,
        };
        if !ok {
            return false;
        }
    }
    true
}

fn apply_mirror_prefix(url: &str, mirror_prefix: &str) -> String {
    let prefix = mirror_prefix.trim().trim_end_matches('/');
    if prefix.is_empty() || (!url.starts_with("http://") && !url.starts_with("https://")) {
        url.to_string()
    } else {
        format!("{prefix}/{}", url.trim_start_matches('/'))
    }
}

fn is_github_raw_or_release_url(url: &str) -> bool {
    url.starts_with("https://github.com/") || url.starts_with("https://raw.githubusercontent.com/")
}

/// Performs an HTTP GET with automatic fallback for GitHub URLs:
/// - If `mirror_prefix` is configured, tries the user's mirror first, then direct URL.
/// - Otherwise tries direct URL first, and if it fails on a GitHub URL, tries built-in
///   public mirrors so users in mainland China can download without VPN.
fn http_get_with_fallback(
    url: &str,
    mirror_prefix: &str,
    timeout_secs: u64,
    no_cache: bool,
) -> Result<ureq::Response, String> {
    let mut candidates: Vec<String> = Vec::new();
    let custom = mirror_prefix.trim();
    if is_github_raw_or_release_url(url) {
        if !custom.is_empty() {
            candidates.push(apply_mirror_prefix(url, custom));
            candidates.push(url.to_string());
        } else {
            candidates.push(url.to_string());
            for &m in FALLBACK_GITHUB_MIRRORS {
                candidates.push(apply_mirror_prefix(url, m));
            }
        }
    } else {
        // Non-GitHub direct CDN URLs (e.g. Cloudflare Pages): try direct first so a GitHub-only
        // mirror prefix does not break or stall direct downloads.
        candidates.push(url.to_string());
        if !custom.is_empty() {
            candidates.push(apply_mirror_prefix(url, custom));
        }
    }

    let mut last_err = String::new();
    for (idx, target) in candidates.iter().enumerate() {
        // Keep the first attempt snappy when fallback mirrors are available
        let per_try_timeout = if idx == 0 && candidates.len() > 1 {
            timeout_secs.min(10)
        } else {
            timeout_secs
        };
        let mut req = ureq::get(target)
            .set("User-Agent", concat!("RTools/", env!("CARGO_PKG_VERSION")))
            .timeout(std::time::Duration::from_secs(per_try_timeout));
        if no_cache {
            req = req.set("Cache-Control", "no-cache");
        }
        match req.call() {
            Ok(resp) => return Ok(resp),
            Err(e) => last_err = format!("{e}"),
        }
    }
    Err(last_err)
}

/// Fetches a remote plugin registry JSON from GitHub Raw / jsDelivr / Cloudflare Pages / Gitee.
pub fn fetch_registry(url: &str) -> Result<RemoteRegistry, String> {
    fetch_registry_with_mirror(url, "")
}

/// Fetches a remote plugin registry JSON, optionally routing HTTP(S) URLs through `mirror_prefix`.
pub fn fetch_registry_with_mirror(url: &str, mirror_prefix: &str) -> Result<RemoteRegistry, String> {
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

    let resp = http_get_with_fallback(url, mirror_prefix, 15, true)
        .map_err(|e| format!("拉取远程插件列表失败: {e}"))?;
    let body = resp
        .into_string()
        .map_err(|e| format!("读取响应内容失败: {e}"))?;
    serde_json::from_str(&body).map_err(|e| format!("解析 registry.json 失败: {e}"))
}

/// Downloads, verifies (SHA-256), and installs/updates a remote Rust plugin into
/// `%LOCALAPPDATA%\RTools\plugins\<id>\`.
pub fn install_remote_plugin(
    entry: &RemotePluginEntry,
    mirror_prefix: &str,
) -> Result<InstalledDynamicPlugin, String> {
    let host_ver = env!("CARGO_PKG_VERSION");
    if let Some(proto) = entry.panel_protocol
        && proto > crate::panel::PANEL_PROTOCOL_VERSION
    {
        return Err(format!(
            "插件 {} 需要面板协议 v{}（当前主程序仅支持 v{}），请先升级 RTools",
            entry.name,
            proto,
            crate::panel::PANEL_PROTOCOL_VERSION
        ));
    }
    if !satisfies_version_range(host_ver, &entry.min_rtools) {
        return Err(format!(
            "插件 {} 需要 RTools {}（当前版本 v{}），请先升级主程序",
            entry.name,
            entry.min_rtools.trim(),
            host_ver
        ));
    }

    let resp = http_get_with_fallback(&entry.download_url, mirror_prefix, 60, false)
        .map_err(|e| format!("下载插件 {} 失败: {e}", entry.name))?;

    let mut bytes = Vec::new();
    resp.into_reader()
        .take(64 * 1024 * 1024)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("读取插件安装包失败: {e}"))?;

    let is_wasm = entry
        .download_url
        .split('?')
        .next()
        .unwrap_or(&entry.download_url)
        .to_ascii_lowercase()
        .ends_with(".wasm")
        || (bytes.len() >= 4 && bytes[0..4] == crate::wasm_plugin::WASM_MAGIC);

    if is_wasm {
        if bytes.len() < 4 || bytes[0..4] != crate::wasm_plugin::WASM_MAGIC {
            return Err("下载到的文件不是有效的 WASM 插件模块（可能被代理拦截）".to_string());
        }
    } else if bytes.len() < 2 || &bytes[0..2] != b"MZ" {
        return Err("下载到的文件不是有效的 Windows 可执行程序（可能被防盗链或代理拦截）".to_string());
    }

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

    let exe_name = if is_wasm {
        format!("{}.wasm", entry.id)
    } else {
        format!("{}.exe", entry.id)
    };
    let exe_path = plugin_dir.join(&exe_name);
    let tmp_path = plugin_dir.join(format!("{exe_name}.tmp"));
    std::fs::write(&tmp_path, &bytes).map_err(|e| format!("写入插件临时文件失败: {e}"))?;
    if exe_path.exists() {
        let _ = std::fs::remove_file(&exe_path);
    }
    std::fs::rename(&tmp_path, &exe_path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp_path);
        format!("替换插件二进制失败: {e}")
    })?;

    // Clean up stale binary from the opposite format when migrating `.exe` <-> `.wasm`.
    let legacy_path = if is_wasm {
        plugin_dir.join(format!("{}.exe", entry.id))
    } else {
        plugin_dir.join(format!("{}.wasm", entry.id))
    };
    if legacy_path.exists() {
        let _ = std::fs::remove_file(&legacy_path);
    }

    let mut saved_icon = entry.icon.clone();
    if entry.icon.starts_with("http://") || entry.icon.starts_with("https://") {
        if let Ok(icon_resp) = http_get_with_fallback(&entry.icon, mirror_prefix, 15, false) {
            let mut icon_bytes = Vec::new();
            if icon_resp
                .into_reader()
                .take(2 * 1024 * 1024)
                .read_to_end(&mut icon_bytes)
                .is_ok()
                && icon_bytes.len() > 8
            {
                let icon_path = plugin_dir.join("logo.png");
                if std::fs::write(&icon_path, &icon_bytes).is_ok() {
                    saved_icon = "logo.png".to_string();
                }
            }
        }
    }

    let manifest = DynamicPluginManifest {
        id: entry.id.clone(),
        name: entry.name.clone(),
        version: entry.version.clone(),
        description: entry.description.clone(),
        author: entry.author.clone(),
        badge: entry.badge.clone(),
        icon: saved_icon,
        mode: entry.mode.clone(),
        min_rtools: entry.min_rtools.clone(),
        panel_protocol: entry.panel_protocol,
        permissions: entry.permissions.clone(),
        keywords: entry.keywords.clone(),
        matchers: entry.matchers.clone(),
        features: entry.features.clone(),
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

fn non_empty_opt(v: Option<String>) -> Option<String> {
    v.and_then(|s| {
        let t = s.trim();
        if t.is_empty() {
            None
        } else {
            Some(t.to_string())
        }
    })
}

fn parse_static_release_manifest(
    body: &str,
    current_version: &str,
) -> Result<Option<AppReleaseInfo>, String> {
    let manifest: StaticReleaseManifest =
        serde_json::from_str(body).map_err(|e| format!("解析更新清单 latest.json 失败: {e}"))?;
    let raw_ver = if !manifest.version.trim().is_empty() {
        manifest.version.trim()
    } else {
        manifest.tag_name.trim()
    };
    let version = raw_ver.trim_start_matches(['v', 'V']).to_string();
    if version.is_empty() {
        return Ok(None);
    }
    let tag_name = if manifest.tag_name.trim().is_empty() {
        format!("v{version}")
    } else {
        manifest.tag_name.trim().to_string()
    };
    let name = if manifest.name.trim().is_empty() {
        format!("RTools {tag_name}")
    } else {
        manifest.name.trim().to_string()
    };
    let html_url = if manifest.html_url.trim().is_empty() {
        "https://rtools-releases.pages.dev/".to_string()
    } else {
        manifest.html_url.trim().to_string()
    };
    let has_update = is_newer_version(current_version, &version);
    Ok(Some(AppReleaseInfo {
        version,
        tag_name,
        name,
        notes: manifest.notes.trim().to_string(),
        html_url,
        setup_url: non_empty_opt(manifest.setup_url),
        setup_sha256: non_empty_opt(manifest.setup_sha256),
        portable_url: non_empty_opt(manifest.portable_url),
        portable_sha256: non_empty_opt(manifest.portable_sha256),
        published_at: manifest.published_at.trim().to_string(),
        has_update,
    }))
}

fn parse_github_release_json(
    body: &str,
    current_version: &str,
) -> Result<Option<AppReleaseInfo>, String> {
    let json: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("解析 Release JSON 失败: {e}"))?;

    let tag_name = json
        .get("tag_name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    if tag_name.is_empty() {
        return Ok(None);
    }

    let version = tag_name.trim_start_matches(['v', 'V']).to_string();
    let name = json
        .get("name")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&tag_name)
        .to_string();
    let notes = json
        .get("body")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    let html_url = json
        .get("html_url")
        .and_then(|v| v.as_str())
        .unwrap_or("https://github.com/kevinh458/rtools/releases")
        .to_string();
    let published_at = json
        .get("published_at")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();

    let mut setup_url: Option<String> = None;
    let mut portable_url: Option<String> = None;
    if let Some(assets) = json.get("assets").and_then(|v| v.as_array()) {
        for asset in assets {
            let aname = asset
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let dl = asset
                .get("browser_download_url")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            let Some(dl) = dl else { continue };
            if aname.ends_with(".exe") && (aname.contains("setup") || setup_url.is_none()) {
                setup_url = Some(dl);
            } else if aname.ends_with(".zip") && aname.contains("portable") {
                portable_url = Some(dl);
            }
        }
    }

    let has_update = is_newer_version(current_version, &version);
    Ok(Some(AppReleaseInfo {
        version,
        tag_name,
        name,
        notes,
        html_url,
        setup_url,
        setup_sha256: None,
        portable_url,
        portable_sha256: None,
        published_at,
        has_update,
    }))
}

fn check_static_release_manifest(
    url: &str,
    current_version: &str,
) -> Result<Option<AppReleaseInfo>, String> {
    let resp = match ureq::get(url)
        .set("User-Agent", &format!("RTools/{current_version}"))
        .set("Cache-Control", "no-cache")
        .timeout(std::time::Duration::from_secs(10))
        .call()
    {
        Ok(r) => r,
        Err(ureq::Error::Status(404, _)) => return Ok(None),
        Err(e) => return Err(format!("拉取 Cloudflare 更新清单失败: {e}")),
    };
    let body = resp
        .into_string()
        .map_err(|e| format!("读取更新清单失败: {e}"))?;
    parse_static_release_manifest(&body, current_version)
}

/// Checks for the latest RTools desktop release.
/// Prefers the Cloudflare Pages direct CDN manifest (`latest.json`) so users in mainland China
/// can check and download updates without GitHub API rate limits or proxies, and automatically
/// falls back to the GitHub Releases API if the static manifest is unavailable.
pub fn check_latest_app_release(current_version: &str) -> Result<Option<AppReleaseInfo>, String> {
    let cf_err = match check_static_release_manifest(DEFAULT_APP_RELEASE_URL, current_version) {
        Ok(Some(info)) => return Ok(Some(info)),
        Ok(None) => None,
        Err(e) => Some(e),
    };

    let api_url = format!("https://api.github.com/repos/{APP_GITHUB_REPO}/releases/latest");
    let resp = match ureq::get(&api_url)
        .set("User-Agent", &format!("RTools/{current_version}"))
        .set("Accept", "application/vnd.github+json")
        .timeout(std::time::Duration::from_secs(10))
        .call()
    {
        Ok(r) => r,
        Err(ureq::Error::Status(404, _)) => return Ok(None),
        Err(e) => {
            if let Some(primary) = cf_err {
                return Err(format!("检查更新失败: {primary}；GitHub 回退失败: {e}"));
            }
            return Err(format!("检查更新失败: {e}"));
        }
    };

    let body = resp
        .into_string()
        .map_err(|e| format!("读取更新信息失败: {e}"))?;
    parse_github_release_json(&body, current_version)
}

fn verify_sha256_bytes(bytes: &[u8], expected_sha256: Option<&str>) -> Result<(), String> {
    let Some(expected) = expected_sha256.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(());
    };
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let actual = format!("{:x}", hasher.finalize());
    if actual != expected.to_ascii_lowercase() {
        return Err(format!(
            "安装包 SHA-256 校验失败！预期 {expected}，实际 {actual}"
        ));
    }
    Ok(())
}

/// Downloads a remote installer asset into `%TEMP%\RTools-Update\<filename>`,
/// verifying SHA-256 integrity when `expected_sha256` is provided.
pub fn download_app_installer(
    url: &str,
    filename: &str,
    mirror_prefix: &str,
    expected_sha256: Option<&str>,
) -> Result<PathBuf, String> {
    let resp = http_get_with_fallback(url, mirror_prefix, 120, false)
        .map_err(|e| format!("下载安装包失败: {e}"))?;

    let mut bytes = Vec::new();
    resp.into_reader()
        .take(128 * 1024 * 1024)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("读取安装包数据失败: {e}"))?;

    if filename.to_ascii_lowercase().ends_with(".exe")
        && (bytes.len() < 2 || &bytes[0..2] != b"MZ")
    {
        return Err("下载的安装包无效（可能被网络代理拦截），请尝试在浏览器中下载".to_string());
    }

    verify_sha256_bytes(&bytes, expected_sha256)?;

    let dir = std::env::temp_dir().join("RTools-Update");
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建更新临时目录失败: {e}"))?;
    let dest = dir.join(filename);
    std::fs::write(&dest, &bytes).map_err(|e| format!("保存安装包失败: {e}"))?;
    Ok(dest)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_comparison_works() {
        assert!(is_newer_version("0.1.0", "0.1.1"));
        assert!(is_newer_version("v0.1.9", "0.1.10"));
        assert!(is_newer_version("1.0.0-beta.1", "1.0.0"));
        assert!(!is_newer_version("1.2.0", "1.2.0"));
        assert!(!is_newer_version("1.2.1", "1.2.0"));
    }

    #[test]
    fn version_range_compatibility_works() {
        assert!(satisfies_version_range("0.2.2", ""));
        assert!(satisfies_version_range("0.2.2", ">=0.2.2"));
        assert!(satisfies_version_range("0.2.5", ">=0.2.2, <0.3.0"));
        assert!(!satisfies_version_range("0.2.1", ">=0.2.2"));
        assert!(!satisfies_version_range("0.3.0", ">=0.2.2, <0.3.0"));
        assert!(satisfies_version_range("0.2.2", "=0.2.2"));
    }

    #[test]
    fn static_release_manifest_parsing_works() {
        let raw = r#"{
            "version": "0.2.6",
            "tag_name": "v0.2.6",
            "name": "RTools v0.2.6",
            "notes": "支持 Cloudflare CDN 直连更新",
            "html_url": "https://rtools-releases.pages.dev/",
            "published_at": "2026-12-17T08:00:00Z",
            "setup_url": "https://rtools-releases.pages.dev/releases/v0.2.6/RTools-v0.2.6-windows-x64-setup.exe",
            "setup_sha256": "abcdef0123456789",
            "portable_url": "https://rtools-releases.pages.dev/releases/v0.2.6/RTools-v0.2.6-windows-x64-portable.zip",
            "portable_sha256": "9876543210fedcba"
        }"#;
        let info = parse_static_release_manifest(raw, "0.2.5")
            .unwrap()
            .expect("should parse release");
        assert_eq!(info.version, "0.2.6");
        assert_eq!(info.tag_name, "v0.2.6");
        assert!(info.has_update);
        assert_eq!(info.setup_sha256.as_deref(), Some("abcdef0123456789"));
        assert_eq!(info.portable_sha256.as_deref(), Some("9876543210fedcba"));

        let same = parse_static_release_manifest(raw, "0.2.6")
            .unwrap()
            .expect("should parse release");
        assert!(!same.has_update);
    }

    #[test]
    fn installer_sha256_verification_works() {
        let payload = b"MZ-rtools-installer";
        let mut hasher = Sha256::new();
        hasher.update(payload);
        let digest = format!("{:x}", hasher.finalize());

        assert!(verify_sha256_bytes(payload, None).is_ok());
        assert!(verify_sha256_bytes(payload, Some("")).is_ok());
        assert!(verify_sha256_bytes(payload, Some(&digest)).is_ok());
        assert!(verify_sha256_bytes(payload, Some(&digest.to_uppercase())).is_ok());
        assert!(verify_sha256_bytes(payload, Some("0000")).is_err());
    }
}

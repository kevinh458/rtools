use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::collections::HashMap;
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

use crate::plugin::{DynamicFeatureSpec, DynamicPluginManifest, InstalledDynamicPlugin};
use crate::win_util::CREATE_NO_WINDOW;

/// Default free registry URL (Cloudflare Pages direct CDN, synced automatically by GitHub Actions).
pub const DEFAULT_REGISTRY_URL: &str = "https://rtools-plugins.pages.dev/registry.json";

/// Default Cloudflare Pages manifest URL for RTools main application releases (direct CN CDN).
pub const DEFAULT_APP_RELEASE_URL: &str = "https://rtools-releases.pages.dev/latest.json";

/// GitHub repository for RTools main application releases (`owner/repo`).
pub const APP_GITHUB_REPO: &str = "kevinh458/rtools";

/// Fallback public GitHub acceleration prefixes used only when direct GitHub access fails
/// and the user has not configured a custom mirror prefix.
const FALLBACK_GITHUB_MIRRORS: &[&str] = &["https://ghfast.top", "https://gh-proxy.com"];

fn default_true() -> bool {
    true
}

/// A single plugin repository source (`registry.json` URL or local JSON path).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PluginRepoSource {
    pub id: String,
    pub name: String,
    pub url: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub builtin: bool,
}

impl PluginRepoSource {
    pub fn official() -> Self {
        Self {
            id: "official".to_string(),
            name: "RTools 官方源".to_string(),
            url: DEFAULT_REGISTRY_URL.to_string(),
            enabled: true,
            builtin: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoreSettings {
    #[serde(default)]
    pub registry_url: String,
    #[serde(default)]
    pub mirror_prefix: String,
    #[serde(default)]
    pub sources: Vec<PluginRepoSource>,
}

impl Default for StoreSettings {
    fn default() -> Self {
        Self {
            registry_url: DEFAULT_REGISTRY_URL.to_string(),
            mirror_prefix: String::new(),
            sources: vec![PluginRepoSource::official()],
        }
    }
}

impl StoreSettings {
    /// Migrates legacy single-`registry_url` settings and guarantees the built-in official source exists.
    pub fn normalize(&mut self) -> bool {
        let mut changed = false;
        let legacy_url = self.registry_url.trim().to_string();
        if legacy_url.is_empty()
            || legacy_url.contains("YOUR_GITHUB_USER")
            || legacy_url
                == "https://raw.githubusercontent.com/kevinh458/rtools-plugins/main/registry.json"
        {
            if self.registry_url != DEFAULT_REGISTRY_URL {
                self.registry_url = DEFAULT_REGISTRY_URL.to_string();
                changed = true;
            }
        }

        if self.sources.is_empty() {
            self.sources.push(PluginRepoSource::official());
            if !legacy_url.is_empty()
                && !legacy_url.contains("YOUR_GITHUB_USER")
                && legacy_url != DEFAULT_REGISTRY_URL
                && legacy_url
                    != "https://raw.githubusercontent.com/kevinh458/rtools-plugins/main/registry.json"
            {
                self.sources.push(PluginRepoSource {
                    id: "custom-migrated".to_string(),
                    name: "自定义插件源".to_string(),
                    url: legacy_url,
                    enabled: true,
                    builtin: false,
                });
            }
            changed = true;
        } else if !self.sources.iter().any(|s| s.builtin || s.id == "official") {
            self.sources.insert(0, PluginRepoSource::official());
            changed = true;
        }

        for src in &mut self.sources {
            if src.builtin
                && (src.url.trim().is_empty()
                    || src.url
                        == "https://raw.githubusercontent.com/kevinh458/rtools-plugins/main/registry.json")
            {
                src.url = DEFAULT_REGISTRY_URL.to_string();
                changed = true;
            }
        }
        changed
    }

    pub fn enabled_sources(&self) -> Vec<PluginRepoSource> {
        self.sources
            .iter()
            .filter(|s| s.enabled && !s.url.trim().is_empty())
            .cloned()
            .collect()
    }

    pub fn add_custom_source(&mut self, name: &str, url: &str) -> Result<(), String> {
        let clean_url = url.trim();
        if clean_url.is_empty() {
            return Err("请填写有效的插件源 registry.json 地址或本地路径".to_string());
        }
        if self
            .sources
            .iter()
            .any(|s| s.url.trim().eq_ignore_ascii_case(clean_url))
        {
            return Err("该插件仓库地址已存在".to_string());
        }
        let clean_name = if name.trim().is_empty() {
            infer_repo_name(clean_url)
        } else {
            name.trim().to_string()
        };
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        self.sources.push(PluginRepoSource {
            id: format!("custom-{ts}"),
            name: clean_name,
            url: clean_url.to_string(),
            enabled: true,
            builtin: false,
        });
        Ok(())
    }

    pub fn remove_source(&mut self, id: &str) -> bool {
        let before = self.sources.len();
        self.sources.retain(|s| s.builtin || s.id != id);
        self.sources.len() != before
    }
}

fn infer_repo_name(url: &str) -> String {
    if let Some(rest) = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://")) {
        let host = rest.split('/').next().unwrap_or("自定义仓库");
        return host.to_string();
    }
    Path::new(url)
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .unwrap_or("本地插件源")
        .to_string()
}

/// Real-time download progress payload shared by plugin installs and host self-updates.
#[derive(Debug, Clone)]
pub struct DownloadProgress {
    pub label: String,
    pub downloaded: u64,
    pub total: Option<u64>,
    pub step_index: usize,
    pub step_total: usize,
}

impl DownloadProgress {
    pub fn fraction(&self) -> Option<f64> {
        let total = self.total?;
        if total == 0 {
            return None;
        }
        Some((self.downloaded as f64 / total as f64).clamp(0.0, 1.0))
    }

    pub fn percent_u8(&self) -> Option<u8> {
        self.fraction().map(|f| (f * 100.0).round() as u8)
    }
}

/// Per-repository fetch outcome recorded during multi-registry aggregation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RepoFetchStatus {
    pub source_id: String,
    pub source_name: String,
    pub url: String,
    pub plugin_count: usize,
    pub error: Option<String>,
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
    /// Populated at fetch time to indicate which configured repository provided this plugin.
    #[serde(default)]
    pub source_id: String,
    #[serde(default)]
    pub source_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RemoteRegistry {
    #[serde(default)]
    pub registry_name: String,
    #[serde(default)]
    pub plugins: Vec<RemotePluginEntry>,
    #[serde(default)]
    pub source_statuses: Vec<RepoFetchStatus>,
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

/// Returns `true` when `candidate` jumps to a higher SemVer major version (e.g. `0.x -> 1.0` or `1.x -> 2.0`),
/// indicating the full installer wizard should be preferred over a seamless binary hot-swap.
pub fn is_major_upgrade(current: &str, candidate: &str) -> bool {
    parse_semver(candidate).0 > parse_semver(current).0
}

impl AppReleaseInfo {
    /// Patch and minor updates with a portable zip artifact perform a fast seamless hot-update
    /// (replace executable + instant restart), while major upgrades fall back to the full installer.
    pub fn prefers_hot_update(&self, current_version: &str) -> bool {
        self.has_update
            && !is_major_upgrade(current_version, &self.version)
            && self.portable_url.is_some()
    }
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
            req = req
                .set("Cache-Control", "no-cache")
                .set("Pragma", "no-cache");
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

/// Fetches and merges plugin catalogs from all enabled repositories in parallel.
/// When multiple repositories provide the same plugin `id`, the higher SemVer version wins
/// (ties preserve repository priority order). Partial failures do not block healthy sources.
pub fn fetch_multi_registries(
    sources: &[PluginRepoSource],
    mirror_prefix: &str,
) -> Result<RemoteRegistry, String> {
    let active: Vec<PluginRepoSource> = sources
        .iter()
        .filter(|s| s.enabled && !s.url.trim().is_empty())
        .cloned()
        .collect();
    if active.is_empty() {
        return Err("未启用任何插件仓库，请在源配置中启用或添加仓库".to_string());
    }

    let handles: Vec<_> = active
        .into_iter()
        .map(|src| {
            let mirror = mirror_prefix.to_string();
            std::thread::spawn(move || {
                let res = fetch_registry_with_mirror(&src.url, &mirror);
                (src, res)
            })
        })
        .collect();

    let mut merged_plugins: Vec<RemotePluginEntry> = Vec::new();
    let mut index_by_id: HashMap<String, usize> = HashMap::new();
    let mut statuses: Vec<RepoFetchStatus> = Vec::new();
    let mut ok_count = 0usize;
    let mut first_err: Option<String> = None;

    for handle in handles {
        let Ok((src, res)) = handle.join() else {
            continue;
        };
        match res {
            Ok(mut reg) => {
                ok_count += 1;
                let display_name = if !src.name.trim().is_empty() {
                    src.name.trim().to_string()
                } else if !reg.registry_name.trim().is_empty() {
                    reg.registry_name.trim().to_string()
                } else {
                    infer_repo_name(&src.url)
                };
                let count = reg.plugins.len();
                for mut p in reg.plugins.drain(..) {
                    p.source_id = src.id.clone();
                    p.source_name = display_name.clone();
                    if let Some(&existing_idx) = index_by_id.get(&p.id) {
                        if is_newer_version(&merged_plugins[existing_idx].version, &p.version) {
                            merged_plugins[existing_idx] = p;
                        }
                    } else {
                        let idx = merged_plugins.len();
                        index_by_id.insert(p.id.clone(), idx);
                        merged_plugins.push(p);
                    }
                }
                statuses.push(RepoFetchStatus {
                    source_id: src.id,
                    source_name: display_name,
                    url: src.url,
                    plugin_count: count,
                    error: None,
                });
            }
            Err(e) => {
                if first_err.is_none() {
                    first_err = Some(format!("{}：{e}", src.name));
                }
                statuses.push(RepoFetchStatus {
                    source_id: src.id,
                    source_name: src.name,
                    url: src.url,
                    plugin_count: 0,
                    error: Some(e),
                });
            }
        }
    }

    if ok_count == 0 {
        return Err(first_err.unwrap_or_else(|| "所有插件仓库均拉取失败".to_string()));
    }

    let registry_name = if statuses.len() == 1 {
        statuses[0].source_name.clone()
    } else {
        format!("已聚合 {} 个插件仓库", ok_count)
    };

    Ok(RemoteRegistry {
        registry_name,
        plugins: merged_plugins,
        source_statuses: statuses,
    })
}

fn read_response_with_progress<F>(
    resp: ureq::Response,
    max_bytes: u64,
    fallback_total: Option<u64>,
    mut on_progress: F,
) -> Result<Vec<u8>, String>
where
    F: FnMut(u64, Option<u64>),
{
    let total = resp
        .header("Content-Length")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&n| n > 0)
        .or(fallback_total.filter(|&n| n > 0));

    let mut reader = resp.into_reader().take(max_bytes);
    let mut bytes = Vec::with_capacity(total.unwrap_or(64 * 1024).min(8 * 1024 * 1024) as usize);
    let mut buf = [0u8; 32 * 1024];
    let mut last_emit = Instant::now();
    let mut last_bytes = 0u64;

    on_progress(0, total);
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("读取下载数据失败: {e}"))?;
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&buf[..n]);
        let cur = bytes.len() as u64;
        if cur.saturating_sub(last_bytes) >= 48 * 1024
            || last_emit.elapsed() >= Duration::from_millis(60)
        {
            on_progress(cur, total);
            last_bytes = cur;
            last_emit = Instant::now();
        }
    }
    let final_len = bytes.len() as u64;
    on_progress(final_len, total.or(Some(final_len)));
    Ok(bytes)
}

/// Downloads, verifies (SHA-256), and installs/updates a remote Rust plugin into
/// `%LOCALAPPDATA%\RTools\plugins\<id>\`.
pub fn install_remote_plugin(
    entry: &RemotePluginEntry,
    mirror_prefix: &str,
) -> Result<InstalledDynamicPlugin, String> {
    install_remote_plugin_with_progress(entry, mirror_prefix, |_, _| {})
}

/// Same as [`install_remote_plugin`], reporting incremental `(downloaded_bytes, total_bytes)` progress.
pub fn install_remote_plugin_with_progress<F>(
    entry: &RemotePluginEntry,
    mirror_prefix: &str,
    on_progress: F,
) -> Result<InstalledDynamicPlugin, String>
where
    F: FnMut(u64, Option<u64>),
{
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

    let fallback_total = if entry.size_kb > 0 {
        Some(entry.size_kb * 1024)
    } else {
        None
    };
    let bytes = read_response_with_progress(resp, 64 * 1024 * 1024, fallback_total, on_progress)?;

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
    let tmp_path = plugin_dir.join(format!("{exe_name}.{}.tmp", std::process::id()));
    std::fs::write(&tmp_path, &bytes).map_err(|e| format!("写入插件临时文件失败: {e}"))?;
    let _ = replace_file_allowing_in_use(&tmp_path, &exe_path)
        .map_err(|e| format!("替换插件二进制失败: {e}"))?;

    // Clean up stale binary from the opposite format when migrating `.exe` <-> `.wasm`.
    let legacy_path = if is_wasm {
        plugin_dir.join(format!("{}.exe", entry.id))
    } else {
        plugin_dir.join(format!("{}.wasm", entry.id))
    };
    if legacy_path.exists() && std::fs::remove_file(&legacy_path).is_err() {
        let backup = allocate_old_backup_path(&legacy_path);
        let _ = std::fs::rename(&legacy_path, backup);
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
                let icon_tmp = plugin_dir.join(format!("logo.png.{}.tmp", std::process::id()));
                if std::fs::write(&icon_tmp, &icon_bytes).is_ok()
                    && replace_file_allowing_in_use(&icon_tmp, &icon_path).is_ok()
                {
                    saved_icon = "logo.png".to_string();
                } else {
                    let _ = std::fs::remove_file(&icon_tmp);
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
    let manifest_tmp = plugin_dir.join(format!("plugin.json.{}.tmp", std::process::id()));
    let manifest_json =
        serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?;
    std::fs::write(&manifest_tmp, manifest_json)
        .map_err(|e| format!("写入 plugin.json 临时文件失败: {e}"))?;
    replace_file_allowing_in_use(&manifest_tmp, &manifest_path)
        .map_err(|e| format!("写入 plugin.json 失败: {e}"))?;

    cleanup_stale_plugin_artifacts_in_dir(&plugin_dir);

    Ok(InstalledDynamicPlugin {
        manifest,
        dir: plugin_dir,
        exe_path,
    })
}

fn is_stale_artifact_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".old")
        || lower.contains(".old.")
        || lower.ends_with(".tmp")
}

fn allocate_old_backup_path(target: &Path) -> PathBuf {
    let base_old = PathBuf::from(format!("{}.old", target.to_string_lossy()));
    if !base_old.exists() || std::fs::remove_file(&base_old).is_ok() {
        return base_old;
    }
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    for seq in 0u32..100 {
        let candidate = if seq == 0 {
            PathBuf::from(format!("{}.old.{ts}", target.to_string_lossy()))
        } else {
            PathBuf::from(format!("{}.old.{ts}.{seq}", target.to_string_lossy()))
        };
        if !candidate.exists() {
            return candidate;
        }
    }
    PathBuf::from(format!(
        "{}.old.{ts}.{}",
        target.to_string_lossy(),
        std::process::id()
    ))
}

/// Replaces `target_path` with `tmp_path` even when `target_path` is a currently running
/// Windows `.exe`.
///
/// Windows forbids deleting or overwriting a running executable directly, but allows renaming
/// it to a `.old` sibling path. Returns `Ok(true)` if the displaced `.old` file is still
/// locked by a running process and deferred for later cleanup.
fn replace_file_allowing_in_use(tmp_path: &Path, target_path: &Path) -> Result<bool, String> {
    if !target_path.exists() {
        return std::fs::rename(tmp_path, target_path)
            .map(|()| false)
            .map_err(|e| {
                let _ = std::fs::remove_file(tmp_path);
                e.to_string()
            });
    }

    let backup_path = allocate_old_backup_path(target_path);
    if let Err(e) = std::fs::rename(target_path, &backup_path) {
        let _ = std::fs::remove_file(tmp_path);
        return Err(e.to_string());
    }

    if let Err(e) = std::fs::rename(tmp_path, target_path) {
        let _ = std::fs::rename(&backup_path, target_path);
        let _ = std::fs::remove_file(tmp_path);
        return Err(e.to_string());
    }

    // Best-effort immediate removal; if a running plugin process still holds the old image,
    // keep the `.old` file until that process exits and clean it up on the next reload/startup.
    let deferred_cleanup = std::fs::remove_file(&backup_path).is_err();
    Ok(deferred_cleanup)
}

/// Removes any unlocked `.old` / `.old.*` / `.tmp` artifacts left inside a plugin directory.
pub fn cleanup_stale_plugin_artifacts_in_dir(dir: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if path
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(is_stale_artifact_filename)
        {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Returns `true` if a plugin directory still has a locked `.old` binary from an in-use update.
pub fn has_stale_old_binary(plugin_dir: &Path) -> bool {
    let Ok(rd) = std::fs::read_dir(plugin_dir) else {
        return false;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        if let Some(name) = path.file_name().and_then(|s| s.to_str()) {
            let lower = name.to_ascii_lowercase();
            if lower.contains(".exe.old") || lower.contains(".wasm.old") {
                return true;
            }
        }
    }
    false
}

fn normalize_path_for_prefix_compare(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    let stripped = raw
        .strip_prefix(r"\\?\UNC\")
        .map(|rest| format!(r"\\{rest}"))
        .or_else(|| raw.strip_prefix(r"\\?\").map(str::to_string))
        .unwrap_or_else(|| raw.into_owned());
    let normalized = stripped.replace('/', "\\").to_ascii_lowercase();
    PathBuf::from(normalized)
}

fn path_is_within_dir(candidate: &Path, dir: &Path) -> bool {
    let norm_cand = normalize_path_for_prefix_compare(candidate);
    let norm_dir = normalize_path_for_prefix_compare(dir);
    norm_cand.starts_with(&norm_dir)
}

/// Terminates any running process whose executable resides inside `dir` (excluding this host
/// process) and briefly waits for file locks to release.
pub fn terminate_processes_in_dir(dir: &Path) -> usize {
    let canonical_dir = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let self_pid = std::process::id();
    let refresh = ProcessRefreshKind::nothing().with_exe(UpdateKind::OnlyIfNotSet);
    let mut sys = System::new();
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, refresh);

    let mut killed_pids = Vec::new();
    for (pid, proc_info) in sys.processes() {
        if pid.as_u32() == self_pid {
            continue;
        }
        let Some(exe) = proc_info.exe() else {
            continue;
        };
        if path_is_within_dir(exe, &canonical_dir) || path_is_within_dir(exe, dir) {
            if proc_info.kill() {
                killed_pids.push(*pid);
            }
        }
    }

    if !killed_pids.is_empty() {
        for _ in 0..8 {
            std::thread::sleep(Duration::from_millis(120));
            sys.refresh_processes_specifics(ProcessesToUpdate::Some(&killed_pids), true, refresh);
            if killed_pids.iter().all(|pid| sys.process(*pid).is_none()) {
                break;
            }
        }
    }

    killed_pids.len()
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
        .set("Pragma", "no-cache")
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

/// Downloads a remote release asset (installer `.exe` or portable `.zip`) into
/// `%TEMP%\RTools-Update\<filename>`, verifying SHA-256 integrity when provided.
pub fn download_app_installer(
    url: &str,
    filename: &str,
    mirror_prefix: &str,
    expected_sha256: Option<&str>,
) -> Result<PathBuf, String> {
    download_app_asset_with_progress(url, filename, mirror_prefix, expected_sha256, |_, _| {})
}

/// Same as [`download_app_installer`], reporting incremental `(downloaded_bytes, total_bytes)` progress.
pub fn download_app_asset_with_progress<F>(
    url: &str,
    filename: &str,
    mirror_prefix: &str,
    expected_sha256: Option<&str>,
    on_progress: F,
) -> Result<PathBuf, String>
where
    F: FnMut(u64, Option<u64>),
{
    let resp = http_get_with_fallback(url, mirror_prefix, 120, false)
        .map_err(|e| format!("下载更新包失败: {e}"))?;

    let bytes = read_response_with_progress(resp, 128 * 1024 * 1024, None, on_progress)?;

    let lower = filename.to_ascii_lowercase();
    if lower.ends_with(".exe") && (bytes.len() < 2 || &bytes[0..2] != b"MZ") {
        return Err("下载的安装包无效（可能被网络代理拦截），请尝试在浏览器中下载".to_string());
    }
    if lower.ends_with(".zip") && (bytes.len() < 4 || &bytes[0..2] != b"PK") {
        return Err("下载的便携更新包无效（可能被网络代理拦截），请尝试使用安装包更新".to_string());
    }

    verify_sha256_bytes(&bytes, expected_sha256)?;

    let dir = std::env::temp_dir().join("RTools-Update");
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建更新临时目录失败: {e}"))?;
    let dest = dir.join(filename);
    let tmp = dir.join(format!("{filename}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, &bytes).map_err(|e| format!("保存更新包临时文件失败: {e}"))?;
    replace_file_allowing_in_use(&tmp, &dest).map_err(|e| format!("保存更新包失败: {e}"))?;
    Ok(dest)
}

/// Extracts `RTools.exe` from a downloaded portable `.zip` and launches a hidden self-swap script
/// that waits for this process to exit, atomically replaces the current executable, and restarts RTools.
/// Caller should immediately invoke `app.quit()` upon `Ok(())`.
pub fn apply_seamless_hot_update(portable_zip: &Path) -> Result<(), String> {
    let current_exe = std::env::current_exe()
        .map_err(|e| format!("无法获取当前程序路径: {e}"))?;
    let current_dir = current_exe
        .parent()
        .ok_or_else(|| "无法定位当前程序目录".to_string())?;

    let work_dir = std::env::temp_dir().join("RTools-Update");
    let extract_dir = work_dir.join("extracted");
    if extract_dir.exists() {
        let _ = std::fs::remove_dir_all(&extract_dir);
    }
    std::fs::create_dir_all(&extract_dir).map_err(|e| format!("创建解压目录失败: {e}"))?;

    // Extract portable zip using Windows built-in PowerShell Expand-Archive (zero external deps)
    let zip_esc = portable_zip.to_string_lossy().replace('\'', "''");
    let dst_esc = extract_dir.to_string_lossy().replace('\'', "''");
    let expand_cmd = format!(
        "Expand-Archive -LiteralPath '{zip_esc}' -DestinationPath '{dst_esc}' -Force"
    );
    let out = Command::new("powershell.exe")
        .args(["-NoProfile", "-Command", &expand_cmd])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("解压更新包失败: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(format!("解压更新包失败: {err}"));
    }

    // Locate extracted RTools.exe
    let new_exe = find_extracted_rtools_exe(&extract_dir)
        .ok_or_else(|| "更新包中未找到 RTools.exe".to_string())?;
    let head = std::fs::read(&new_exe).map_err(|e| format!("读取新版程序失败: {e}"))?;
    if head.len() < 2 || &head[0..2] != b"MZ" {
        return Err("解压出的 RTools.exe 校验失败".to_string());
    }

    // Probe write permission in the current executable directory
    let probe = current_dir.join(format!(".rtools_upd_probe_{}.tmp", std::process::id()));
    let can_write_directly = std::fs::write(&probe, b"ok").is_ok();
    if can_write_directly {
        let _ = std::fs::remove_file(&probe);
    }

    let pid = std::process::id();
    let cur_str = current_exe.to_string_lossy().replace('\'', "''");
    let new_str = new_exe.to_string_lossy().replace('\'', "''");
    let old_str = format!("{cur_str}.old");
    let script_path = work_dir.join("apply_hot_update.ps1");

    let ps_script = format!(
        r#"$ErrorActionPreference = 'SilentlyContinue'
$oldPid = {pid}
$target = '{cur_str}'
$source = '{new_str}'
$backup = '{old_str}'

Wait-Process -Id $oldPid -Timeout 12 -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 180

$replaced = $false
for ($i = 0; $i -lt 25; $i++) {{
    try {{
        if (Test-Path -LiteralPath $backup) {{
            Remove-Item -LiteralPath $backup -Force -ErrorAction SilentlyContinue
            if (Test-Path -LiteralPath $backup) {{
                $backup = "$target.old.$(Get-Date -Format 'yyyyMMddHHmmssfff').$i"
            }}
        }}
        if (Test-Path -LiteralPath $target) {{
            Move-Item -LiteralPath $target -Destination $backup -Force -ErrorAction Stop
        }}
        Copy-Item -LiteralPath $source -Destination $target -Force -ErrorAction Stop
        $replaced = $true
        break
    }} catch {{
        Start-Sleep -Milliseconds 200
    }}
}}

if (-not $replaced -and (Test-Path -LiteralPath $backup) -and -not (Test-Path -LiteralPath $target)) {{
    Move-Item -LiteralPath $backup -Destination $target -Force -ErrorAction SilentlyContinue
}}

if (Test-Path -LiteralPath $target) {{
    Start-Process -FilePath $target
}}
Start-Sleep -Milliseconds 600
Remove-Item -LiteralPath $backup -Force -ErrorAction SilentlyContinue
"#
    );
    std::fs::write(&script_path, ps_script).map_err(|e| format!("写入更新脚本失败: {e}"))?;

    if can_write_directly {
        Command::new("powershell.exe")
            .args([
                "-NoProfile",
                "-WindowStyle",
                "Hidden",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                &script_path.to_string_lossy(),
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("启动热更新脚本失败: {e}"))?;
    } else {
        let sp_esc = script_path.to_string_lossy().replace('\'', "''");
        let elevate_cmd = format!(
            "Start-Process -FilePath 'powershell.exe' -Verb RunAs -WindowStyle Hidden -ArgumentList @('-NoProfile','-WindowStyle','Hidden','-ExecutionPolicy','Bypass','-File','{sp_esc}')"
        );
        Command::new("powershell.exe")
            .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &elevate_cmd])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("请求管理员权限应用热更新失败: {e}"))?;
    }

    Ok(())
}

fn find_extracted_rtools_exe(dir: &Path) -> Option<PathBuf> {
    let direct = dir.join("RTools.exe");
    if direct.exists() {
        return Some(direct);
    }
    let rd = std::fs::read_dir(dir).ok()?;
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_file()
            && p.file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|n| n.eq_ignore_ascii_case("RTools.exe"))
        {
            return Some(p);
        }
        if p.is_dir()
            && let Some(found) = find_extracted_rtools_exe(&p)
        {
            return Some(found);
        }
    }
    None
}

/// Cleans up any lingering `.old` / `.tmp` binaries left over from previous host or plugin
/// seamless updates.
pub fn cleanup_stale_update_artifacts() {
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
        && let Some(exe_name) = exe.file_name().and_then(|s| s.to_str())
    {
        let old_prefix = format!("{exe_name}.old").to_ascii_lowercase();
        if let Ok(rd) = std::fs::read_dir(dir) {
            for entry in rd.flatten() {
                let path = entry.path();
                if path.is_file()
                    && path
                        .file_name()
                        .and_then(|s| s.to_str())
                        .is_some_and(|n| n.to_ascii_lowercase().starts_with(&old_prefix))
                {
                    let _ = std::fs::remove_file(path);
                }
            }
        }
    }

    let plugins_root = crate::plugins_dir();
    if let Ok(rd) = std::fs::read_dir(plugins_root) {
        for entry in rd.flatten() {
            let dir = entry.path();
            if dir.is_dir() {
                cleanup_stale_plugin_artifacts_in_dir(&dir);
            }
        }
    }

    crate::plugin::cleanup_stale_payload_files();
}

/// Removes an installed dynamic plugin directory, terminating any lingering plugin processes
/// running from that directory if the first deletion attempt encounters a Windows file lock.
pub fn uninstall_plugin(id: &str) -> Result<(), String> {
    let dir = crate::plugins_dir().join(id);
    if !dir.exists() {
        return Ok(());
    }
    if std::fs::remove_dir_all(&dir).is_ok() {
        return Ok(());
    }

    // A standalone (`window` mode) or background plugin process may still lock its `.exe`.
    let _ = terminate_processes_in_dir(&dir);

    let mut last_err = String::new();
    for _ in 0..6 {
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last_err = e.to_string();
                std::thread::sleep(Duration::from_millis(150));
            }
        }
    }
    Err(format!("卸载插件失败: {last_err}"))
}

/// Scans `%LOCALAPPDATA%\RTools\plugins` for installed dynamic Rust plugins.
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
        cleanup_stale_plugin_artifacts_in_dir(&dir);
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

    #[test]
    fn major_upgrade_detection_and_multi_source_normalize() {
        assert!(!is_major_upgrade("0.2.7", "0.2.8"));
        assert!(!is_major_upgrade("0.2.7", "0.3.0"));
        assert!(is_major_upgrade("0.2.7", "1.0.0"));
        assert!(is_major_upgrade("1.4.2", "2.0.0"));

        let mut cfg = StoreSettings {
            registry_url: "https://example.com/custom-registry.json".to_string(),
            mirror_prefix: String::new(),
            sources: Vec::new(),
        };
        assert!(cfg.normalize());
        assert_eq!(cfg.sources.len(), 2);
        assert!(cfg.sources[0].builtin);
        assert_eq!(cfg.sources[1].url, "https://example.com/custom-registry.json");
        assert!(cfg.add_custom_source("团队源", "https://team.local/registry.json").is_ok());
        assert!(cfg.add_custom_source("重复", "https://team.local/registry.json").is_err());
        assert_eq!(cfg.sources.len(), 3);
        // Official builtin cannot be removed
        assert!(!cfg.remove_source("official"));
    }

    #[test]
    fn replace_file_and_stale_artifact_cleanup_work() {
        let base = std::env::temp_dir().join(format!(
            "rtools-store-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&base).unwrap();

        let target = base.join("sample.exe");
        let tmp = base.join("sample.exe.tmp");
        std::fs::write(&target, b"MZ-old").unwrap();
        std::fs::write(&tmp, b"MZ-new").unwrap();

        let deferred = replace_file_allowing_in_use(&tmp, &target).unwrap();
        assert!(!deferred);
        assert_eq!(std::fs::read(&target).unwrap(), b"MZ-new");
        assert!(!tmp.exists());
        assert!(!has_stale_old_binary(&base));

        // Simulated leftover `.old` and `.tmp` artifacts
        let stale_old = base.join("sample.exe.old.12345");
        let stale_tmp = base.join("plugin.json.99.tmp");
        std::fs::write(&stale_old, b"MZ-stale").unwrap();
        std::fs::write(&stale_tmp, b"{}").unwrap();
        assert!(has_stale_old_binary(&base));

        cleanup_stale_plugin_artifacts_in_dir(&base);
        assert!(!stale_old.exists());
        assert!(!stale_tmp.exists());
        assert!(!has_stale_old_binary(&base));
        assert!(target.exists());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn path_within_dir_respects_component_boundaries_and_windows_prefixes() {
        let dir = Path::new(r"C:\Users\Demo\AppData\Local\RTools\plugins\secret-reader");
        assert!(path_is_within_dir(
            Path::new(r"\\?\C:\Users\Demo\AppData\Local\RTools\plugins\secret-reader\secret-reader.exe"),
            dir
        ));
        assert!(path_is_within_dir(
            Path::new(r"c:/users/demo/appdata/local/rtools/plugins/secret-reader/secret-reader.exe.old"),
            dir
        ));
        // Sibling plugin with matching string prefix must NOT match
        assert!(!path_is_within_dir(
            Path::new(r"C:\Users\Demo\AppData\Local\RTools\plugins\secret-reader-pro\secret-reader-pro.exe"),
            dir
        ));
    }
}

use cpui::{Ui, Waker};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use crate::db::PluginDb;
use crate::win_util::CREATE_NO_WINDOW;

/// Content matcher rule aligned with uTools `features[].cmds` (`regex` / `over`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentMatcher {
    /// Matches JSON object/array payloads (`{...}` or `[...]`) or escaped JSON strings.
    JsonPayload,
    /// Matches IPv4 address or `host:port` (e.g. `192.168.1.10:3389`).
    IpOrHostPort,
    /// Matches hosts mapping lines (e.g. `127.0.0.1 api.local`).
    HostsRule,
    /// Matches local ebook file paths (`.txt`, `.epub`, `.mobi`, `.azw`, `.prc`).
    EbookFile,
    /// Matches any non-empty text as a lower-priority fallback (uTools `over` cmd).
    OverFallback,
}

impl ContentMatcher {
    /// Parses a matcher identifier from `plugin.json` / `registry.json`.
    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "json" | "json_payload" => Some(Self::JsonPayload),
            "ip" | "ip_or_host_port" | "rdp" => Some(Self::IpOrHostPort),
            "hosts" | "hosts_rule" => Some(Self::HostsRule),
            "ebook" | "ebook_file" | "book" => Some(Self::EbookFile),
            "over" | "over_fallback" => Some(Self::OverFallback),
            _ => None,
        }
    }

    /// Short display badge shown on the Home tile when matched by content.
    pub fn badge_tag(&self) -> Option<&'static str> {
        match self {
            Self::JsonPayload => Some("JSON"),
            Self::IpOrHostPort => Some("RDP"),
            Self::HostsRule => Some("Hosts"),
            Self::EbookFile => Some("电子书"),
            Self::OverFallback => Some("搜全盘"),
        }
    }

    /// Evaluates whether `input` matches this rule and returns a ranking score if matched.
    pub fn match_score(&self, input: &str) -> Option<i32> {
        let s = input.trim();
        if s.is_empty() {
            return None;
        }
        match self {
            ContentMatcher::JsonPayload => {
                if (s.starts_with('{') && s.ends_with('}'))
                    || (s.starts_with('[') && s.ends_with(']'))
                {
                    if serde_json::from_str::<Value>(s).is_ok() {
                        return Some(1080);
                    }
                    // Even partially-pasted JSON deserves top suggestion
                    if s.len() >= 4 && (s.contains(':') || s.contains(',')) {
                        return Some(960);
                    }
                }
                // Escaped JSON string like `"{\"a\":1}"`
                if s.starts_with("\"{\\") || s.starts_with("{\\\"") {
                    return Some(980);
                }
                None
            }
            ContentMatcher::IpOrHostPort => {
                let host = s.split(':').next().unwrap_or(s);
                let parts: Vec<&str> = host.split('.').collect();
                if parts.len() == 4
                    && parts
                        .iter()
                        .all(|p| !p.is_empty() && p.len() <= 3 && p.parse::<u8>().is_ok())
                {
                    if let Some(port_s) = s.split(':').nth(1) {
                        if port_s.parse::<u16>().is_ok() {
                            return Some(980);
                        }
                    } else {
                        return Some(860);
                    }
                }
                None
            }
            ContentMatcher::HostsRule => {
                let mut iter = s.split_whitespace();
                let first = iter.next()?;
                let second = iter.next()?;
                let parts: Vec<&str> = first.split('.').collect();
                if parts.len() == 4
                    && parts.iter().all(|p| p.parse::<u8>().is_ok())
                    && second.contains('.')
                {
                    return Some(970);
                }
                None
            }
            ContentMatcher::EbookFile => {
                let first_line = s.lines().next().unwrap_or(s).trim();
                let candidate = first_line.trim_matches('"').trim_matches('\'').trim();
                if candidate.is_empty() {
                    return None;
                }
                let lower = candidate.to_ascii_lowercase();
                let is_ebook_ext = [".txt", ".epub", ".mobi", ".azw", ".prc"]
                    .iter()
                    .any(|ext| lower.ends_with(ext));
                if !is_ebook_ext {
                    return None;
                }
                let path = std::path::Path::new(candidate);
                if path.is_file() {
                    return Some(1060);
                }
                let looks_like_path = (candidate.len() >= 3
                    && candidate.as_bytes()[1] == b':'
                    && (candidate.as_bytes()[2] == b'\\' || candidate.as_bytes()[2] == b'/'))
                    || candidate.starts_with("\\\\")
                    || candidate.starts_with('/');
                if looks_like_path {
                    Some(920)
                } else {
                    None
                }
            }
            ContentMatcher::OverFallback => {
                if s.chars().count() >= 1 {
                    Some(200)
                } else {
                    None
                }
            }
        }
    }
}

/// A declarative feature entry mirroring uTools `plugin.json -> features[]`.
#[derive(Debug, Clone)]
pub struct PluginFeature {
    pub code: &'static str,
    pub explain: &'static str,
    pub keywords: &'static [&'static str],
    pub matchers: &'static [ContentMatcher],
}

/// Action payload passed into `on_enter` (mirroring uTools `onPluginEnter({ code, type, payload })`).
#[derive(Debug, Clone, Default)]
pub struct EnterAction {
    pub code: String,
    pub match_type: String,
    pub payload: String,
}

/// Metadata describing a plugin (used by launcher keyword/content matching, settings, and plugin cards).
#[derive(Debug, Clone)]
pub struct PluginMeta {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub badge: &'static str,
    pub version: &'static str,
    pub author: &'static str,
    pub keywords: &'static [&'static str],
    pub matchers: &'static [ContentMatcher],
    /// Whether this plugin wants the main search bar input forwarded as `sub_query`.
    pub uses_sub_input: bool,
    pub sub_input_placeholder: &'static str,
}

/// Actions a plugin can request the host launcher to perform.
#[derive(Debug, Default)]
pub struct PluginHostActions {
    pub hide_window: bool,
    pub close_plugin: bool,
    pub toast: Option<String>,
    pub toggle_theme: bool,
    pub set_sub_query: Option<String>,
    pub open_settings: bool,
}

/// Context passed into plugin UI rendering and lifecycle callbacks.
/// Provides uTools-style host capabilities (`db`, `toast`, `hide_window`, `set_sub_query`, etc.).
pub struct PluginCtx {
    pub waker: Option<Waker>,
    pub dark_mode: bool,
    pub db: PluginDb,
    pub actions: PluginHostActions,
}

impl PluginCtx {
    pub fn new(waker: Option<Waker>, dark_mode: bool) -> Self {
        Self::for_plugin("rtools-core", waker, dark_mode)
    }

    pub fn for_plugin(plugin_id: &str, waker: Option<Waker>, dark_mode: bool) -> Self {
        Self {
            waker,
            dark_mode,
            db: PluginDb::new(plugin_id),
            actions: PluginHostActions::default(),
        }
    }

    pub fn toast(&mut self, msg: impl Into<String>) {
        self.actions.toast = Some(msg.into());
    }

    pub fn hide_window(&mut self) {
        self.actions.hide_window = true;
    }

    pub fn close_plugin(&mut self) {
        self.actions.close_plugin = true;
    }

    pub fn toggle_theme(&mut self) {
        self.actions.toggle_theme = true;
    }

    pub fn set_sub_query(&mut self, q: impl Into<String>) {
        self.actions.set_sub_query = Some(q.into());
    }

    pub fn open_settings(&mut self) {
        self.actions.open_settings = true;
    }
}

/// Trait implemented by all built-in Rust + CPUI plugins.
/// Follows the uTools plugin lifecycle (`onPluginEnter` / `onPluginOut` / `subInput` / `db`).
pub trait BuiltinPlugin {
    fn meta(&self) -> PluginMeta;

    /// Called when the user enters this plugin (optionally passing initial query/matched payload).
    fn on_enter(&mut self, _initial_query: &str, _ctx: &mut PluginCtx) {}

    /// Called when the user leaves this plugin or hides the launcher window.
    fn on_exit(&mut self) {}

    /// Returns `true` when the plugin has an active foreground/background workflow
    /// (e.g. recording screen or picking a region) so the host should not auto-reset
    /// back to Home on hide timeout.
    fn is_busy(&self) -> bool {
        false
    }

    /// Called when the top sub-input changes (for plugins with `uses_sub_input = true`).
    fn on_query_change(&mut self, _query: &str, _ctx: &mut PluginCtx) {}

    /// Called every frame to pump background thread results/events.
    fn poll(&mut self, _ctx: &mut PluginCtx) {}

    /// Called every frame BEFORE the host renders its top sub-input box,
    /// allowing plugins to consume navigation keys (`Up`/`Down`/`Enter`/`Tab`) via `ui.take_key(...)`.
    fn pre_input_keys(&mut self, _ui: &mut Ui<'_>, _ctx: &mut PluginCtx) {}

    /// Renders the plugin interface using CPUI.
    fn ui(&mut self, ui: &mut Ui<'_>, ctx: &mut PluginCtx);
}

// ---------------------------------------------------------------------------
// Dynamic External Rust Plugin Protocol (uTools-inspired plugin.json + JSON-RPC)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DynamicFeatureSpec {
    pub code: String,
    #[serde(default)]
    pub explain: String,
    #[serde(default)]
    pub cmds: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DynamicPluginManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub author: String,
    #[serde(default)]
    pub badge: String,
    /// Optional plugin icon path (e.g. `"logo.png"`) or built-in icon key.
    #[serde(default)]
    pub icon: String,
    /// Execution mode: `"list"` (default JSON-RPC list), `"panel"` (lightweight persistent
    /// host-rendered declarative UI), or `"window"` (standalone CPUI GUI process).
    #[serde(default)]
    pub mode: String,
    /// Optional minimum/range RTools host version requirement (e.g. `">=0.2.2"` or `">=0.2.2, <1.0.0"`).
    #[serde(default)]
    pub min_rtools: String,
    /// Optional panel protocol version required by a `mode: "panel"` plugin.
    #[serde(default)]
    pub panel_protocol: Option<u32>,
    /// Declared capability permissions (e.g. `["db"]` for WASM sandbox plugins).
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default)]
    pub matchers: Vec<String>,
    #[serde(default)]
    pub features: Vec<DynamicFeatureSpec>,
    pub entry: String,
}

impl DynamicPluginManifest {
    /// Returns `true` if this plugin runs as a standalone native GUI window process.
    pub fn is_window_mode(&self) -> bool {
        self.mode.trim().eq_ignore_ascii_case("window")
    }

    /// Returns `true` if this plugin runs as a lightweight persistent host-rendered panel.
    pub fn is_panel_mode(&self) -> bool {
        self.mode.trim().eq_ignore_ascii_case("panel")
    }

    /// Returns `true` if this plugin entry is a sandboxed `.wasm` module.
    pub fn is_wasm(&self) -> bool {
        self.entry.trim().to_ascii_lowercase().ends_with(".wasm")
    }

    /// Checks whether the current RTools host version satisfies `min_rtools` and `panel_protocol`.
    pub fn is_host_compatible(&self, host_version: &str) -> bool {
        if let Some(proto) = self.panel_protocol
            && proto > crate::panel::PANEL_PROTOCOL_VERSION
        {
            return false;
        }
        crate::store::satisfies_version_range(host_version, &self.min_rtools)
    }

    /// Human-readable compatibility error when `is_host_compatible` returns `false`.
    pub fn incompatibility_reason(&self, host_version: &str) -> Option<String> {
        if let Some(proto) = self.panel_protocol
            && proto > crate::panel::PANEL_PROTOCOL_VERSION
        {
            return Some(format!(
                "插件 {} 需要面板协议 v{}（当前主程序仅支持 v{}），请升级 RTools",
                self.name,
                proto,
                crate::panel::PANEL_PROTOCOL_VERSION
            ));
        }
        if !crate::store::satisfies_version_range(host_version, &self.min_rtools) {
            return Some(format!(
                "插件 {} 需要 RTools {}（当前版本 v{}），请先升级主程序",
                self.name,
                self.min_rtools.trim(),
                host_version
            ));
        }
        None
    }

    /// Resolves declared content matchers for clipboard/input smart detection.
    pub fn parsed_matchers(&self) -> Vec<ContentMatcher> {
        self.matchers
            .iter()
            .filter_map(|m| ContentMatcher::from_name(m))
            .collect()
    }

    /// Collects all searchable keywords from both top-level `keywords` and uTools-style `features[].cmds`.
    pub fn all_keywords(&self) -> Vec<String> {
        let mut out = self.keywords.clone();
        for f in &self.features {
            for c in &f.cmds {
                if !out.iter().any(|x| x.eq_ignore_ascii_case(c)) {
                    out.push(c.clone());
                }
            }
        }
        out
    }

    /// Matches a typed query against individual `features[].cmds` so multi-feature plugins
    /// receive the exact matched `feature.code` (e.g. `secret-reader-next-page`, `toggle-show-fish-book`).
    pub fn match_feature_cmd(&self, query: &str) -> Option<(i32, &DynamicFeatureSpec)> {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() || self.features.len() <= 1 {
            return None;
        }
        let mut best: Option<(i32, &DynamicFeatureSpec)> = None;
        for (idx, feat) in self.features.iter().enumerate() {
            // Skip primary feature[0] unless it has an exact cmd match, so generic plugin keywords
            // stay clean while secondary action commands dispatch their exact feature code.
            for cmd in &feat.cmds {
                let cl = cmd.trim().to_ascii_lowercase();
                if cl.is_empty() {
                    continue;
                }
                let score = if cl == q {
                    1120
                } else if idx > 0 && q.chars().count() >= 3 && cl.starts_with(&q) {
                    940
                } else if idx > 0 && q.chars().count() >= 4 && cl.contains(&q) {
                    820
                } else {
                    continue;
                };
                if best.is_none_or(|(b, _)| score > b) {
                    best = Some((score, feat));
                }
            }
        }
        best
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DynamicQueryItem {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub subtitle: String,
    #[serde(default)]
    pub badge: String,
    #[serde(default)]
    pub payload: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DynamicDbWrite {
    pub key: String,
    pub value: Value,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "method", rename_all = "snake_case")]
enum DynamicRequest<'a> {
    Query {
        query: &'a str,
        plugin_id: &'a str,
        local_data_dir: String,
    },
    Execute {
        id: &'a str,
        payload: &'a str,
        plugin_id: &'a str,
        local_data_dir: String,
    },
}

#[derive(Debug, Clone, Deserialize)]
pub struct DynamicResponse {
    #[serde(default)]
    pub items: Vec<DynamicQueryItem>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub copy_text: Option<String>,
    #[serde(default)]
    pub open_url: Option<String>,
    #[serde(default)]
    pub hide_window: bool,
    /// Optional `dbStorage.setItem` writes persisted into the host's cloud-ready `PluginDb`.
    #[serde(default)]
    pub db_set: Vec<DynamicDbWrite>,
    /// Optional `dbStorage.removeItem` keys.
    #[serde(default)]
    pub db_remove: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct InstalledDynamicPlugin {
    pub manifest: DynamicPluginManifest,
    pub dir: PathBuf,
    pub exe_path: PathBuf,
}

impl InstalledDynamicPlugin {
    pub fn query(&self, text: &str) -> Result<DynamicResponse, String> {
        let local_data_dir = crate::db::plugin_local_data_dir(&self.manifest.id)
            .to_string_lossy()
            .into_owned();
        self.call(&DynamicRequest::Query {
            query: text,
            plugin_id: &self.manifest.id,
            local_data_dir,
        })
    }

    pub fn execute(&self, id: &str, payload: &str) -> Result<DynamicResponse, String> {
        let local_data_dir = crate::db::plugin_local_data_dir(&self.manifest.id)
            .to_string_lossy()
            .into_owned();
        self.call(&DynamicRequest::Execute {
            id,
            payload,
            plugin_id: &self.manifest.id,
            local_data_dir,
        })
    }

    /// Spawns a standalone GUI plugin (`mode == "window"`), passing initial payload, optional
    /// matched `feature_code`, window position, and theme preferences via environment variables
    /// and a temporary handoff file.
    pub fn launch_window(
        &self,
        payload: &str,
        feature_code: Option<&str>,
        pos: Option<(f32, f32)>,
        appearance: &str,
        accent: &str,
    ) -> Result<(), String> {
        let local_dir = crate::db::plugin_local_data_dir(&self.manifest.id);
        let payload_file = if !payload.is_empty() {
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis())
                .unwrap_or(0);
            let p = local_dir.join(format!("payload_{}_{}.txt", std::process::id(), ts));
            std::fs::write(&p, payload)
                .map_err(|e| format!("写入插件载荷文件失败: {e}"))?;
            Some(p)
        } else {
            None
        };

        let mut cmd = Command::new(&self.exe_path);
        cmd.current_dir(&self.dir)
            .env("RTOOLS_PLUGIN_ID", &self.manifest.id)
            .env("RTOOLS_APPEARANCE", appearance)
            .env("RTOOLS_ACCENT", accent)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        if let Some(fc) = feature_code
            && !fc.trim().is_empty()
        {
            cmd.env("RTOOLS_FEATURE_CODE", fc.trim());
        }
        if let Some(ref pf) = payload_file {
            cmd.env("RTOOLS_PAYLOAD_FILE", pf);
        }
        if let Some((x, y)) = pos {
            cmd.env("RTOOLS_POS_X", format!("{}", x.round() as i32));
            cmd.env("RTOOLS_POS_Y", format!("{}", y.round() as i32));
        }

        cmd.spawn()
            .map_err(|e| format!("启动窗口插件 {} 失败: {e}", self.manifest.name))?;
        Ok(())
    }

    fn call(&self, req: &DynamicRequest<'_>) -> Result<DynamicResponse, String> {
        let line = serde_json::to_string(req).map_err(|e| e.to_string())?;
        let out_line = if self.manifest.is_wasm() {
            crate::wasm_plugin::run_wasm_list_call(
                &self.exe_path,
                &self.manifest.id,
                &self.manifest.permissions,
                &line,
            )?
        } else {
            let mut child = Command::new(&self.exe_path)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .map_err(|e| format!("启动插件 {} 失败: {e}", self.manifest.name))?;

            if let Some(mut stdin) = child.stdin.take() {
                let _ = writeln!(stdin, "{line}");
            }

            let stdout = child
                .stdout
                .take()
                .ok_or_else(|| "无法读取插件输出".to_string())?;
            let mut reader = BufReader::new(stdout);
            let mut buf = String::new();
            reader
                .read_line(&mut buf)
                .map_err(|e| format!("读取插件响应失败: {e}"))?;
            let _ = child.wait();
            buf
        };

        let resp = serde_json::from_str::<DynamicResponse>(out_line.trim())
            .map_err(|e| format!("解析插件响应 JSON 失败: {e}"))?;

        // Apply any cloud-synced dbStorage mutations requested by the external plugin
        if !resp.db_set.is_empty() || !resp.db_remove.is_empty() {
            let db = PluginDb::new(&self.manifest.id);
            for w in &resp.db_set {
                let _ = db.put(&w.key, w.value.clone(), None);
            }
            for k in &resp.db_remove {
                let _ = db.remove(k);
            }
        }

        Ok(resp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ebook_file_matcher_detects_local_paths() {
        assert_eq!(
            ContentMatcher::from_name("ebook_file"),
            Some(ContentMatcher::EbookFile)
        );
        assert!(ContentMatcher::EbookFile.match_score(r"D:\books\novel.txt").is_some());
        assert!(ContentMatcher::EbookFile.match_score(r#""C:\Users\me\book.epub""#).is_some());
        assert!(ContentMatcher::EbookFile.match_score(r"E:\read\story.MOBI").is_some());
        assert!(ContentMatcher::EbookFile.match_score("hello.txt").is_none());
        assert!(ContentMatcher::EbookFile.match_score(r"D:\books\photo.png").is_none());
    }

    #[test]
    fn feature_cmd_matcher_dispatches_exact_secondary_code() {
        let m = DynamicPluginManifest {
            id: "secret-reader".into(),
            name: "摸鱼阅读".into(),
            version: "1.0.0".into(),
            description: String::new(),
            author: String::new(),
            badge: String::new(),
            icon: String::new(),
            mode: "window".into(),
            min_rtools: String::new(),
            panel_protocol: None,
            permissions: vec![],
            keywords: vec!["摸鱼阅读".into()],
            matchers: vec![],
            features: vec![
                DynamicFeatureSpec {
                    code: "secret_reader".into(),
                    explain: "打开书架".into(),
                    cmds: vec!["摸鱼阅读".into()],
                },
                DynamicFeatureSpec {
                    code: "toggle-show-fish-book".into(),
                    explain: "隐藏/显示阅读器".into(),
                    cmds: vec!["toggle-show-fish-book".into(), "摸鱼老板键".into()],
                },
            ],
            entry: "secret-reader.exe".into(),
        };
        let hit = m.match_feature_cmd("toggle-show-fish-book").unwrap();
        assert_eq!(hit.1.code, "toggle-show-fish-book");
        let hit2 = m.match_feature_cmd("摸鱼老板").unwrap();
        assert_eq!(hit2.1.code, "toggle-show-fish-book");
    }
}

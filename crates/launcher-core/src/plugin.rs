use cpui::{Ui, Waker};
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use crate::win_util::CREATE_NO_WINDOW;

/// Metadata describing a plugin (used by launcher keyword matching and plugin cards).
#[derive(Debug, Clone)]
pub struct PluginMeta {
    pub id: &'static str,
    pub name: &'static str,
    pub description: &'static str,
    pub badge: &'static str,
    pub keywords: &'static [&'static str],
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
}

/// Context passed into plugin UI rendering and lifecycle callbacks.
pub struct PluginCtx {
    pub waker: Option<Waker>,
    pub dark_mode: bool,
    pub actions: PluginHostActions,
}

impl PluginCtx {
    pub fn new(waker: Option<Waker>, dark_mode: bool) -> Self {
        Self {
            waker,
            dark_mode,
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
}

/// Trait implemented by all built-in Rust + CPUI plugins.
pub trait BuiltinPlugin {
    fn meta(&self) -> PluginMeta;

    /// Called when the user enters this plugin (optionally passing initial query text).
    fn on_enter(&mut self, _initial_query: &str, _ctx: &mut PluginCtx) {}

    /// Called when the user leaves this plugin or hides the launcher window.
    fn on_exit(&mut self) {}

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
// Dynamic External Rust Plugin Protocol (JSON-RPC over stdin/stdout, 0 MB idle)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DynamicPluginManifest {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub author: String,
    pub keywords: Vec<String>,
    pub entry: String,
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

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "method", rename_all = "snake_case")]
enum DynamicRequest<'a> {
    Query { query: &'a str },
    Execute { id: &'a str, payload: &'a str },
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
}

#[derive(Debug, Clone)]
pub struct InstalledDynamicPlugin {
    pub manifest: DynamicPluginManifest,
    pub dir: PathBuf,
    pub exe_path: PathBuf,
}

impl InstalledDynamicPlugin {
    pub fn query(&self, text: &str) -> Result<DynamicResponse, String> {
        self.call(&DynamicRequest::Query { query: text })
    }

    pub fn execute(&self, id: &str, payload: &str) -> Result<DynamicResponse, String> {
        self.call(&DynamicRequest::Execute { id, payload })
    }

    fn call(&self, req: &DynamicRequest<'_>) -> Result<DynamicResponse, String> {
        let mut child = Command::new(&self.exe_path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("启动插件 {} 失败: {e}", self.manifest.name))?;

        let line = serde_json::to_string(req).map_err(|e| e.to_string())?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = writeln!(stdin, "{line}");
        }

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "无法读取插件输出".to_string())?;
        let mut reader = BufReader::new(stdout);
        let mut out_line = String::new();
        reader
            .read_line(&mut out_line)
            .map_err(|e| format!("读取插件响应失败: {e}"))?;
        let _ = child.wait();

        serde_json::from_str::<DynamicResponse>(out_line.trim())
            .map_err(|e| format!("解析插件响应 JSON 失败: {e}"))
    }
}

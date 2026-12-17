//! Persistent Declarative UI Panel Protocol (`mode: "panel"`).
//!
//! Lightweight plugins compiled WITHOUT `cpui` / `winit` / font engines (~150-350 KB)
//! communicate with the RTools host over persistent stdin/stdout NDJSON streams.
//! The host renders the declarative `PanelNode` tree natively with its single shared
//! `cpui` renderer (60/120fps local scrolling, hover, and input buffering) while keeping
//! full process isolation and permanent forward/backward JSON compatibility.

use cpui::Waker;
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::win_util::CREATE_NO_WINDOW;

pub const PANEL_PROTOCOL_VERSION: u32 = 1;

// ---------------------------------------------------------------------------
// Declarative UI Schema (Plugin -> Host)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlignMode {
    Start,
    Center,
    End,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ButtonVariant {
    #[default]
    Outline,
    Primary,
    Ghost,
    Danger,
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BadgeVariant {
    #[default]
    Default,
    Primary,
    Success,
    Danger,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NodeStyle {
    #[serde(default)]
    pub fill: bool,
    #[serde(default)]
    pub w_fill: bool,
    #[serde(default)]
    pub h_fill: bool,
    #[serde(default)]
    pub w: Option<f32>,
    #[serde(default)]
    pub h: Option<f32>,
    #[serde(default)]
    pub p: Option<f32>,
    #[serde(default)]
    pub px: Option<f32>,
    #[serde(default)]
    pub py: Option<f32>,
    #[serde(default)]
    pub gap: Option<f32>,
    #[serde(default)]
    pub items: Option<AlignMode>,
    #[serde(default)]
    pub justify: Option<AlignMode>,
    /// Semantic color (`"surface"`, `"muted"`, `"background"`, `"accent"`, `"zebra"`,
    /// `"selected"`, `"selected_text"`, `"muted_fg"`, `"fg"`) or hex `"#RRGGBB"` / `"#RRGGBBAA"`.
    #[serde(default)]
    pub bg: Option<String>,
    #[serde(default)]
    pub hover_bg: Option<String>,
    /// `"sm"`, `"md"`, `"lg"`, `"full"`
    #[serde(default)]
    pub rounded: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PanelNode {
    Row {
        #[serde(default)]
        style: NodeStyle,
        #[serde(default)]
        children: Vec<PanelNode>,
        #[serde(default)]
        click_action: Option<String>,
        #[serde(default)]
        click_value: Option<String>,
    },
    Column {
        #[serde(default)]
        style: NodeStyle,
        #[serde(default)]
        children: Vec<PanelNode>,
    },
    Flow {
        #[serde(default)]
        gap: Option<f32>,
        #[serde(default)]
        w_fill: bool,
        #[serde(default)]
        children: Vec<PanelNode>,
    },
    Scroll {
        #[serde(default = "default_true")]
        fill: bool,
        child: Box<PanelNode>,
    },
    List {
        row_height: f32,
        #[serde(default = "default_true")]
        fill: bool,
        #[serde(default)]
        items: Vec<PanelNode>,
    },
    Text {
        text: String,
        #[serde(default)]
        sm: bool,
        #[serde(default)]
        semibold: bool,
        #[serde(default)]
        medium: bool,
        #[serde(default)]
        muted: bool,
        #[serde(default)]
        mono: bool,
        #[serde(default)]
        truncate: bool,
        #[serde(default)]
        color: Option<String>,
        #[serde(default)]
        align: Option<AlignMode>,
        #[serde(default)]
        w: Option<f32>,
        #[serde(default)]
        w_fill: bool,
    },
    Badge {
        text: String,
        #[serde(default)]
        variant: BadgeVariant,
        #[serde(default)]
        close_action: Option<String>,
    },
    Button {
        id: String,
        label: String,
        #[serde(default)]
        value: Option<String>,
        #[serde(default)]
        variant: ButtonVariant,
        #[serde(default)]
        small: bool,
        #[serde(default)]
        w: Option<f32>,
        #[serde(default)]
        h: Option<f32>,
        #[serde(default)]
        w_fill: bool,
        #[serde(default)]
        bg: Option<String>,
        #[serde(default)]
        hover_bg: Option<String>,
        #[serde(default)]
        text_color: Option<String>,
        #[serde(default)]
        disabled: bool,
    },
    Checkbox {
        id: String,
        checked: bool,
        #[serde(default)]
        label: String,
        #[serde(default)]
        value: Option<String>,
    },
    Select {
        id: String,
        selected: usize,
        options: Vec<String>,
        #[serde(default = "default_true")]
        small: bool,
        #[serde(default)]
        w: Option<f32>,
    },
    TextInput {
        id: String,
        value: String,
        /// Incrementing revision forces the host's local input buffer to sync from `value`.
        #[serde(default)]
        rev: u64,
        #[serde(default)]
        placeholder: String,
        #[serde(default)]
        password: bool,
        #[serde(default)]
        revealable: bool,
        #[serde(default)]
        small: bool,
        #[serde(default)]
        w: Option<f32>,
        #[serde(default)]
        w_fill: bool,
    },
    TextArea {
        id: String,
        value: String,
        #[serde(default)]
        rev: u64,
        #[serde(default)]
        placeholder: String,
        #[serde(default)]
        mono: bool,
        #[serde(default)]
        read_only: bool,
        #[serde(default = "default_true")]
        w_fill: bool,
        #[serde(default = "default_true")]
        h_fill: bool,
    },
    FileIcon {
        path: String,
        #[serde(default)]
        is_dir: bool,
        #[serde(default = "default_icon_size")]
        size: f32,
    },
    Kbd {
        text: String,
    },
    Spinner,
    Separator {
        #[serde(default)]
        vertical: bool,
    },
    Spacer,
    /// Forward-compatibility fallback: gracefully ignore node types introduced by newer SDKs.
    #[serde(other)]
    Unknown,
}

fn default_true() -> bool {
    true
}

fn default_icon_size() -> f32 {
    20.0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PanelView {
    #[serde(default)]
    pub uses_sub_input: bool,
    #[serde(default)]
    pub sub_input_placeholder: String,
    #[serde(default)]
    pub preferred_height: Option<f32>,
    /// Keys the host should intercept before the top sub-input consumes them
    /// (e.g. `"Up"`, `"Down"`, `"PageUp"`, `"PageDown"`, `"Enter"`, `"Ctrl+Enter"`, `"Tab"`).
    #[serde(default)]
    pub capture_keys: Vec<String>,
    pub root: PanelNode,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PanelEffect {
    #[serde(default)]
    pub toast: Option<String>,
    #[serde(default)]
    pub copy_text: Option<String>,
    #[serde(default)]
    pub hide_window: bool,
    #[serde(default)]
    pub close_plugin: bool,
    #[serde(default)]
    pub toggle_theme: bool,
    #[serde(default)]
    pub set_sub_query: Option<String>,
    #[serde(default)]
    pub open_url: Option<String>,
    #[serde(default)]
    pub reveal_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PanelToHostMsg {
    Render {
        view: PanelView,
    },
    Effect {
        #[serde(flatten)]
        effect: PanelEffect,
    },
    #[serde(other)]
    Unknown,
}

// ---------------------------------------------------------------------------
// Host -> Plugin Events
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum HostToPanelMsg {
    Enter {
        query: String,
        dark_mode: bool,
    },
    QueryChange {
        query: String,
    },
    Action {
        id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        value: Option<String>,
    },
    InputChange {
        id: String,
        value: String,
    },
    Key {
        key: String,
        #[serde(default)]
        ctrl: bool,
        #[serde(default)]
        shift: bool,
        #[serde(default)]
        alt: bool,
    },
    DropFiles {
        paths: Vec<String>,
    },
    ThemeChange {
        dark_mode: bool,
    },
    Exit,
    #[serde(other)]
    Unknown,
}

// ---------------------------------------------------------------------------
// Persistent Panel Plugin Session (runs child process with async reader thread)
// ---------------------------------------------------------------------------

enum PanelBackend {
    Native {
        child: Option<Child>,
        stdin: Option<ChildStdin>,
        rx: Receiver<PanelToHostMsg>,
        reader_thread: Option<JoinHandle<()>>,
    },
    Wasm {
        runtime: crate::wasm_plugin::WasmPanelRuntime,
        pending_effects: Vec<PanelEffect>,
    },
}

pub struct PanelSession {
    pub plugin_id: String,
    pub plugin_name: String,
    backend: PanelBackend,
    pub view: Option<PanelView>,
    pub exited: bool,
    pub last_error: Option<String>,
}

impl PanelSession {
    pub fn spawn(
        plugin_id: &str,
        plugin_name: &str,
        exe_path: &Path,
        dir: &Path,
        permissions: &[String],
        initial_query: &str,
        dark_mode: bool,
        waker: Option<Waker>,
    ) -> Result<Self, String> {
        let is_wasm = exe_path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("wasm"));

        if is_wasm {
            let runtime =
                crate::wasm_plugin::WasmPanelRuntime::from_file(exe_path, plugin_id, permissions)?;
            let mut session = Self {
                plugin_id: plugin_id.to_string(),
                plugin_name: plugin_name.to_string(),
                backend: PanelBackend::Wasm {
                    runtime,
                    pending_effects: Vec::new(),
                },
                view: None,
                exited: false,
                last_error: None,
            };
            session.send(&HostToPanelMsg::Enter {
                query: initial_query.to_string(),
                dark_mode,
            });
            return Ok(session);
        }

        let local_data_dir = crate::db::plugin_local_data_dir(plugin_id)
            .to_string_lossy()
            .into_owned();

        let mut child = Command::new(exe_path)
            .current_dir(dir)
            .env("RTOOLS_PANEL_PROTOCOL", PANEL_PROTOCOL_VERSION.to_string())
            .env("RTOOLS_PLUGIN_ID", plugin_id)
            .env("RTOOLS_DARK_MODE", if dark_mode { "1" } else { "0" })
            .env("RTOOLS_LOCAL_DATA_DIR", &local_data_dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("启动轻量插件 {plugin_name} 失败: {e}"))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "无法打开插件标准输入管道".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "无法打开插件标准输出管道".to_string())?;

        let (tx, rx): (Sender<PanelToHostMsg>, Receiver<PanelToHostMsg>) = mpsc::channel();
        let reader_thread = thread::Builder::new()
            .name(format!("rtools-panel-{plugin_id}"))
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                let mut line = String::new();
                loop {
                    line.clear();
                    match reader.read_line(&mut line) {
                        Ok(0) => break, // EOF
                        Ok(_) => {
                            let trimmed = line.trim();
                            if trimmed.is_empty() {
                                continue;
                            }
                            if let Ok(msg) = serde_json::from_str::<PanelToHostMsg>(trimmed) {
                                if tx.send(msg).is_err() {
                                    break;
                                }
                                if let Some(ref w) = waker {
                                    w.wake();
                                }
                            }
                        }
                        Err(_) => break,
                    }
                }
                if let Some(ref w) = waker {
                    w.wake();
                }
            })
            .ok();

        let mut session = Self {
            plugin_id: plugin_id.to_string(),
            plugin_name: plugin_name.to_string(),
            backend: PanelBackend::Native {
                child: Some(child),
                stdin: Some(stdin),
                rx,
                reader_thread,
            },
            view: None,
            exited: false,
            last_error: None,
        };

        session.send(&HostToPanelMsg::Enter {
            query: initial_query.to_string(),
            dark_mode,
        });
        Ok(session)
    }

    pub fn send(&mut self, msg: &HostToPanelMsg) {
        if self.exited {
            return;
        }
        match &mut self.backend {
            PanelBackend::Native { stdin, .. } => {
                if let Some(stdin) = stdin
                    && let Ok(json) = serde_json::to_string(msg)
                    && (writeln!(stdin, "{json}").is_err() || stdin.flush().is_err())
                {
                    self.exited = true;
                }
            }
            PanelBackend::Wasm {
                runtime,
                pending_effects,
            } => match runtime.dispatch(msg) {
                Ok(msgs) => {
                    for m in msgs {
                        match m {
                            PanelToHostMsg::Render { view } => {
                                self.view = Some(view);
                            }
                            PanelToHostMsg::Effect { effect } => {
                                pending_effects.push(effect);
                            }
                            PanelToHostMsg::Unknown => {}
                        }
                    }
                }
                Err(e) => {
                    self.last_error = Some(e);
                    self.exited = true;
                }
            },
        }
    }

    /// Drains all messages pushed from the plugin process, updating `self.view` to the latest
    /// snapshot and returning all host effects in arrival order.
    pub fn poll(&mut self) -> Vec<PanelEffect> {
        let mut effects = Vec::new();
        match &mut self.backend {
            PanelBackend::Native { child, rx, .. } => {
                while let Ok(msg) = rx.try_recv() {
                    match msg {
                        PanelToHostMsg::Render { view } => {
                            self.view = Some(view);
                        }
                        PanelToHostMsg::Effect { effect } => {
                            effects.push(effect);
                        }
                        PanelToHostMsg::Unknown => {}
                    }
                }
                if !self.exited
                    && let Some(child) = child
                    && let Ok(Some(status)) = child.try_wait()
                {
                    self.exited = true;
                    if !status.success() && self.view.is_none() {
                        self.last_error = Some(format!(
                            "插件 {} 意外退出 ({status})",
                            self.plugin_name
                        ));
                    }
                }
            }
            PanelBackend::Wasm {
                pending_effects, ..
            } => {
                if !pending_effects.is_empty() {
                    effects.append(pending_effects);
                }
            }
        }
        effects
    }

    /// Gracefully terminates the plugin process (sending `Exit` first so plugins like
    /// `pulse-search` can cleanly disconnect named pipes before exiting).
    pub fn shutdown(&mut self) {
        if !self.exited {
            self.send(&HostToPanelMsg::Exit);
        }
        self.exited = true;
        if let PanelBackend::Native {
            child,
            stdin,
            reader_thread,
            ..
        } = &mut self.backend
        {
            stdin.take(); // Close stdin -> EOF
            if let Some(mut child) = child.take() {
                let deadline = Instant::now() + Duration::from_millis(260);
                loop {
                    match child.try_wait() {
                        Ok(Some(_)) => break,
                        Ok(None) if Instant::now() < deadline => {
                            thread::sleep(Duration::from_millis(12));
                        }
                        _ => {
                            let _ = child.kill();
                            let _ = child.wait();
                            break;
                        }
                    }
                }
            }
            if let Some(t) = reader_thread.take() {
                let _ = t.join();
            }
        }
    }
}

impl Drop for PanelSession {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_protocol_roundtrip() {
        let view = PanelView {
            uses_sub_input: true,
            sub_input_placeholder: "搜索进程...".into(),
            preferred_height: Some(580.0),
            capture_keys: vec!["Up".into(), "Down".into(), "Enter".into()],
            root: PanelNode::Column {
                style: NodeStyle {
                    fill: true,
                    ..Default::default()
                },
                children: vec![
                    PanelNode::Text {
                        text: "Hello".into(),
                        sm: false,
                        semibold: true,
                        medium: false,
                        muted: false,
                        mono: false,
                        truncate: false,
                        color: Some("#16a34a".into()),
                        align: Some(AlignMode::Start),
                        w: None,
                        w_fill: false,
                    },
                    PanelNode::Button {
                        id: "refresh".into(),
                        label: "刷新".into(),
                        value: None,
                        variant: ButtonVariant::Primary,
                        small: true,
                        w: None,
                        h: None,
                        w_fill: false,
                        bg: None,
                        hover_bg: None,
                        text_color: None,
                        disabled: false,
                    },
                ],
            },
        };
        let msg = PanelToHostMsg::Render { view };
        let json = serde_json::to_string(&msg).unwrap();
        let decoded: PanelToHostMsg = serde_json::from_str(&json).unwrap();
        assert!(matches!(decoded, PanelToHostMsg::Render { .. }));

        let ev = HostToPanelMsg::Action {
            id: "refresh".into(),
            value: Some("42".into()),
        };
        let ev_json = serde_json::to_string(&ev).unwrap();
        let ev_dec: HostToPanelMsg = serde_json::from_str(&ev_json).unwrap();
        assert!(matches!(ev_dec, HostToPanelMsg::Action { .. }));
    }

    #[test]
    fn forward_compat_ignores_unknown_panel_nodes_and_messages() {
        let future_json = r#"{
            "type": "render",
            "view": {
                "root": {
                    "type": "column",
                    "children": [
                        { "type": "future_chart_widget", "series": [1, 2, 3] },
                        { "type": "text", "text": "still renders" }
                    ]
                }
            }
        }"#;
        let decoded: PanelToHostMsg = serde_json::from_str(future_json).unwrap();
        match decoded {
            PanelToHostMsg::Render { view } => match view.root {
                PanelNode::Column { children, .. } => {
                    assert_eq!(children.len(), 2);
                    assert!(matches!(children[0], PanelNode::Unknown));
                    assert!(matches!(children[1], PanelNode::Text { .. }));
                }
                other => panic!("unexpected root: {other:?}"),
            },
            other => panic!("unexpected msg: {other:?}"),
        }

        let future_msg: PanelToHostMsg =
            serde_json::from_str(r#"{"type":"future_notification","body":"hi"}"#).unwrap();
        assert!(matches!(future_msg, PanelToHostMsg::Unknown));
    }
}

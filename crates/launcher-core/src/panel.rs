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
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender};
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
    /// Optional periodic refresh interval in milliseconds for WASM panel plugins
    /// (drives `HostToPanelMsg::Tick` on the background WASM worker thread).
    #[serde(default)]
    pub refresh_ms: Option<u64>,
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
    Tick,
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
        stdin_tx: Option<SyncSender<String>>,
        rx: Receiver<PanelToHostMsg>,
        reader_thread: Option<JoinHandle<()>>,
        writer_thread: Option<JoinHandle<()>>,
    },
    Wasm {
        tx: Option<Sender<HostToPanelMsg>>,
        rx: Receiver<WasmWorkerMsg>,
        worker_thread: Option<JoinHandle<()>>,
    },
}

enum WasmWorkerMsg {
    HostMsg(PanelToHostMsg),
    Error(String),
    Exited,
}

pub struct PanelSession {
    pub plugin_id: String,
    pub plugin_name: String,
    backend: PanelBackend,
    closing: bool,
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
            // Instantiate eagerly so invalid / unauthorized WASM modules fail fast with a toast.
            let mut runtime =
                crate::wasm_plugin::WasmPanelRuntime::from_file(exe_path, plugin_id, permissions)?;

            // Dispatch initial Enter synchronously so first-frame view is ready immediately
            // (typically ~0.3-5ms) and also works identically in headless tests without polling loops.
            let initial_msgs = runtime.dispatch(&HostToPanelMsg::Enter {
                query: initial_query.to_string(),
                dark_mode,
            })?;

            let mut initial_view: Option<PanelView> = None;
            let mut initial_refresh_ms: Option<u64> = None;
            let mut initial_effects = Vec::new();
            for m in initial_msgs {
                match m {
                    PanelToHostMsg::Render { view } => {
                        initial_refresh_ms = view.refresh_ms;
                        initial_view = Some(view);
                    }
                    PanelToHostMsg::Effect { effect } => {
                        initial_effects.push(effect);
                    }
                    PanelToHostMsg::Unknown => {}
                }
            }

            let (req_tx, req_rx) = mpsc::channel::<HostToPanelMsg>();
            let (resp_tx, resp_rx) = mpsc::channel::<WasmWorkerMsg>();
            for eff in initial_effects {
                let _ = resp_tx.send(WasmWorkerMsg::HostMsg(PanelToHostMsg::Effect {
                    effect: eff,
                }));
            }

            let worker_waker = waker.clone();
            let worker_thread = thread::Builder::new()
                .name(format!("rtools-wasm-{plugin_id}"))
                .spawn(move || {
                    let mut refresh_ms = initial_refresh_ms;
                    loop {
                        let next_msg = match refresh_ms.filter(|&ms| ms >= 100) {
                            Some(ms) => match req_rx.recv_timeout(Duration::from_millis(ms)) {
                                Ok(m) => m,
                                Err(mpsc::RecvTimeoutError::Timeout) => HostToPanelMsg::Tick,
                                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                            },
                            None => match req_rx.recv() {
                                Ok(m) => m,
                                Err(_) => break,
                            },
                        };

                        let is_exit = matches!(next_msg, HostToPanelMsg::Exit);
                        match runtime.dispatch(&next_msg) {
                            Ok(msgs) => {
                                let mut had_any = false;
                                for m in msgs {
                                    if let PanelToHostMsg::Render { ref view } = m {
                                        refresh_ms = view.refresh_ms;
                                    }
                                    if resp_tx.send(WasmWorkerMsg::HostMsg(m)).is_err() {
                                        return;
                                    }
                                    had_any = true;
                                }
                                if had_any && let Some(ref w) = worker_waker {
                                    w.wake();
                                }
                            }
                            Err(e) => {
                                let _ = resp_tx.send(WasmWorkerMsg::Error(e));
                                if let Some(ref w) = worker_waker {
                                    w.wake();
                                }
                                break;
                            }
                        }

                        if is_exit {
                            break;
                        }
                    }
                    let _ = resp_tx.send(WasmWorkerMsg::Exited);
                    if let Some(ref w) = worker_waker {
                        w.wake();
                    }
                })
                .ok();

            return Ok(Self {
                plugin_id: plugin_id.to_string(),
                plugin_name: plugin_name.to_string(),
                backend: PanelBackend::Wasm {
                    tx: Some(req_tx),
                    rx: resp_rx,
                    worker_thread,
                },
                closing: false,
                view: initial_view,
                exited: false,
                last_error: None,
            });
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

        let (stdin_tx, stdin_rx) = mpsc::sync_channel::<String>(64);
        let writer_thread = thread::Builder::new()
            .name(format!("rtools-panel-w-{plugin_id}"))
            .spawn(move || {
                let mut stdin = stdin;
                while let Ok(json) = stdin_rx.recv() {
                    if writeln!(stdin, "{json}").is_err() || stdin.flush().is_err() {
                        break;
                    }
                }
            })
            .ok();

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
                stdin_tx: Some(stdin_tx),
                rx,
                reader_thread,
                writer_thread,
            },
            closing: false,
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
            PanelBackend::Native { stdin_tx, .. } => {
                if let Some(tx) = stdin_tx
                    && let Ok(json) = serde_json::to_string(msg)
                {
                    match tx.try_send(json) {
                        Ok(()) => {}
                        Err(mpsc::TrySendError::Full(_)) => {
                            // Never block UI thread if plugin stdin is stalled
                        }
                        Err(mpsc::TrySendError::Disconnected(_)) => {
                            self.exited = true;
                        }
                    }
                }
            }
            PanelBackend::Wasm { tx, .. } => {
                if let Some(tx) = tx
                    && tx.send(msg.clone()).is_err()
                {
                    self.exited = true;
                }
            }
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
                if let Some(ch) = child.as_mut()
                    && let Ok(Some(status)) = ch.try_wait()
                {
                    *child = None;
                    self.exited = true;
                    if !self.closing && !status.success() {
                        self.last_error = Some(format!(
                            "插件 {} 意外退出 ({status})",
                            self.plugin_name
                        ));
                    }
                }
            }
            PanelBackend::Wasm { rx, .. } => {
                while let Ok(msg) = rx.try_recv() {
                    match msg {
                        WasmWorkerMsg::HostMsg(PanelToHostMsg::Render { view }) => {
                            self.view = Some(view);
                        }
                        WasmWorkerMsg::HostMsg(PanelToHostMsg::Effect { effect }) => {
                            effects.push(effect);
                        }
                        WasmWorkerMsg::HostMsg(PanelToHostMsg::Unknown) => {}
                        WasmWorkerMsg::Error(e) => {
                            self.last_error = Some(e);
                            self.exited = true;
                        }
                        WasmWorkerMsg::Exited => {
                            self.exited = true;
                        }
                    }
                }
            }
        }
        effects
    }

    /// Gracefully terminates the plugin process without ever blocking the UI thread.
    /// Sends `Exit` asynchronously and hands off child reaping / thread cleanup to a
    /// short-lived background cleanup thread.
    pub fn shutdown(&mut self) {
        if !self.exited {
            self.send(&HostToPanelMsg::Exit);
        }
        self.closing = true;
        self.exited = true;
        match &mut self.backend {
            PanelBackend::Native {
                child,
                stdin_tx,
                reader_thread,
                writer_thread,
                ..
            } => {
                let stdin_tx = stdin_tx.take();
                let child = child.take();
                let reader_thread = reader_thread.take();
                let writer_thread = writer_thread.take();
                if stdin_tx.is_some()
                    || child.is_some()
                    || reader_thread.is_some()
                    || writer_thread.is_some()
                {
                    let _ = thread::Builder::new()
                        .name("rtools-panel-cleanup".to_string())
                        .spawn(move || {
                            // Dropping stdin_tx signals the writer thread to drain Exit and close stdin (EOF).
                            drop(stdin_tx);
                            if let Some(mut child) = child {
                                let deadline = Instant::now() + Duration::from_millis(150);
                                loop {
                                    match child.try_wait() {
                                        Ok(Some(_)) => break,
                                        Ok(None) if Instant::now() < deadline => {
                                            thread::sleep(Duration::from_millis(10));
                                        }
                                        _ => {
                                            let _ = child.kill();
                                            let _ = child.wait();
                                            break;
                                        }
                                    }
                                }
                            }
                            drop(writer_thread);
                            drop(reader_thread);
                        });
                }
            }
            PanelBackend::Wasm {
                tx,
                worker_thread,
                ..
            } => {
                let tx = tx.take();
                let worker_thread = worker_thread.take();
                if tx.is_some() || worker_thread.is_some() {
                    let _ = thread::Builder::new()
                        .name("rtools-wasm-cleanup".to_string())
                        .spawn(move || {
                            drop(tx);
                            if let Some(t) = worker_thread {
                                let _ = t.join();
                            }
                        });
                }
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
            refresh_ms: None,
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

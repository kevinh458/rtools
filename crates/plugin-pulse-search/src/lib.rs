use chrono::{DateTime, Local, TimeZone};
use cpui::{Align, Color, CursorIcon, IconName, Key, Shortcut, Ui, Waker};
use launcher_core::db::PluginDb;
use launcher_core::icon_util;
use launcher_core::plugin::{BuiltinPlugin, ContentMatcher, PluginCtx, PluginMeta};
use launcher_core::win_util::{self, CREATE_NO_WINDOW};
use serde::{Deserialize, Serialize};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{CreateFileW, FILE_ATTRIBUTE_NORMAL, OPEN_EXISTING, ReadFile, WriteFile};
use windows_sys::Win32::System::Pipes::PeekNamedPipe;

const PIPE_PATH: &str = r"\\.\pipe\PulseIndex";
const SERVICE_NAME: &str = "PulseIndex";
const INDEX_MAGIC: u32 = 0x5844_4950; // 'PIDX'
const MAX_PAYLOAD_BYTES: usize = 48 * 1024 * 1024;
const UNIX_FILETIME_EPOCH: u64 = 116_444_736_000_000_000;
const PAGE_SIZE: u32 = 60;

const REQ_IDX_STATUS: u32 = 1;
const REQ_IDX_SEARCH: u32 = 2;
const REQ_IDX_CANCEL_SESSION: u32 = 8;
const RSP_IDX_STATUS: u32 = 101;
const RSP_IDX_SEARCH: u32 = 102;

#[derive(Debug, Clone)]
pub struct SearchHit {
    pub path: String,
    pub name: String,
    pub dir: String,
    pub is_dir: bool,
    pub size: u64,
    pub mtime_ms: i64,
}

#[derive(Debug, Clone)]
struct SearchQuery {
    needle: String,
    path_prefix: String,
    folders_only: bool,
    sort: u32,
    sort_desc: bool,
    limit: u32,
    offset: u32,
    rank: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ServiceState {
    Idle,
    Waking,
    Connecting,
    Indexing,
    Ready,
    Error,
}

#[derive(Debug, Clone)]
struct ServiceStatus {
    state: ServiceState,
    #[allow(dead_code)]
    ready: bool,
    count: u32,
    text: String,
}

impl Default for ServiceStatus {
    fn default() -> Self {
        Self {
            state: ServiceState::Idle,
            ready: false,
            count: 0,
            text: "休眠省电中".to_string(),
        }
    }
}

enum WorkerCmd {
    Probe { waker: Option<Waker> },
    Search { query: SearchQuery, waker: Option<Waker> },
    Cancel,
    Disconnect(String),
}

enum WorkerEvent {
    Status(ServiceStatus),
    Result {
        append: bool,
        total: u32,
        hits: Vec<SearchHit>,
        partial: bool,
        elapsed_ms: u64,
    },
    Error(String),
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PulseHistory {
    items: Vec<String>,
}

pub struct PulseSearchPlugin {
    cmd_tx: Sender<WorkerCmd>,
    evt_rx: Receiver<WorkerEvent>,
    needle: String,
    path_prefix: String,
    folders_only: bool,
    sort_mode: usize, // 0: 相关度, 1: 修改时间↓, 2: 文件大小↓, 3: 名称A-Z
    hits: Vec<SearchHit>,
    total: u32,
    partial: bool,
    elapsed_ms: u64,
    selected: usize,
    loading: bool,
    loading_more: bool,
    error_msg: Option<String>,
    status: ServiceStatus,
    history: PulseHistory,
    has_pulse_exe: bool,
    pending_debounce: Option<Instant>,
}

impl PulseSearchPlugin {
    pub fn new() -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (evt_tx, evt_rx) = mpsc::channel();
        std::thread::spawn(move || worker_loop(cmd_rx, evt_tx));

        let db = PluginDb::new("pulse-search");
        let history: PulseHistory = db.load_or_migrate("history", "pulse_history.json");
        let has_pulse_exe = find_pulse_executable().is_some();

        Self {
            cmd_tx,
            evt_rx,
            needle: String::new(),
            path_prefix: String::new(),
            folders_only: false,
            sort_mode: 0,
            hits: Vec::new(),
            total: 0,
            partial: false,
            elapsed_ms: 0,
            selected: 0,
            loading: false,
            loading_more: false,
            error_msg: None,
            status: ServiceStatus::default(),
            history,
            has_pulse_exe,
            pending_debounce: None,
        }
    }

    fn has_active_query(&self) -> bool {
        !self.needle.trim().is_empty() || !self.path_prefix.trim().is_empty()
    }

    fn sort_params(&self) -> (u32, bool) {
        match self.sort_mode {
            1 => (3, true),  // Mtime desc
            2 => (2, true),  // Size desc
            3 => (1, false), // Name asc
            _ => (0, false), // Relevance
        }
    }

    fn trigger_search(&mut self, offset: u32, waker: Option<Waker>) {
        self.pending_debounce = None;
        if !self.has_active_query() {
            let _ = self.cmd_tx.send(WorkerCmd::Cancel);
            self.hits.clear();
            self.total = 0;
            self.loading = false;
            self.loading_more = false;
            self.error_msg = None;
            return;
        }
        let is_more = offset > 0;
        self.loading = !is_more;
        self.loading_more = is_more;
        self.error_msg = None;

        let (sort, sort_desc) = self.sort_params();
        let query = SearchQuery {
            needle: self.needle.trim().to_string(),
            path_prefix: self.path_prefix.trim().to_string(),
            folders_only: self.folders_only,
            sort,
            sort_desc,
            limit: PAGE_SIZE,
            offset,
            rank: sort == 0,
        };
        let _ = self.cmd_tx.send(WorkerCmd::Search { query, waker });
    }

    fn save_history(&mut self, q: &str) {
        let q = q.trim();
        if q.chars().count() < 2 {
            return;
        }
        self.history.items.retain(|x| x != q);
        self.history.items.insert(0, q.to_string());
        self.history.items.truncate(10);
        let db = PluginDb::new("pulse-search");
        let _ = db.set_item("history", &self.history);
    }

    fn run_hit_action(&mut self, index: usize, action: &str, ui: &mut Ui<'_>, ctx: &mut PluginCtx) {
        let Some(hit) = self.hits.get(index).cloned() else {
            return;
        };
        if !self.needle.trim().is_empty() {
            let q = self.needle.trim().to_string();
            self.save_history(&q);
        }
        match action {
            "open" => {
                if let Err(e) = win_util::shell_open(&hit.path) {
                    ctx.toast(e);
                } else {
                    ctx.hide_window();
                }
            }
            "reveal" => {
                if let Err(e) = win_util::reveal_in_explorer(&hit.path) {
                    ctx.toast(e);
                } else {
                    ctx.hide_window();
                }
            }
            "pulse" => {
                let folder = if hit.is_dir { &hit.path } else { &hit.dir };
                if let Some(exe) = find_pulse_executable() {
                    let _ = win_util::spawn_detached(&exe, &[folder]);
                    ctx.hide_window();
                } else {
                    let _ = win_util::reveal_in_explorer(&hit.path);
                    ctx.hide_window();
                }
            }
            "copy_path" => {
                ui.copy_text(&hit.path);
                ctx.toast("已复制完整路径");
            }
            "copy_file" => match win_util::copy_file_to_clipboard(&hit.path) {
                Ok(()) => ctx.toast("已复制文件本体，可直接 Ctrl+V 粘贴"),
                Err(e) => ctx.toast(format!("复制文件失败: {e}")),
            },
            "terminal" => {
                if let Err(e) = win_util::open_terminal_at(&hit.path, hit.is_dir) {
                    ctx.toast(e);
                } else {
                    ctx.hide_window();
                }
            }
            "scope" => {
                self.path_prefix = if hit.is_dir { hit.path } else { hit.dir };
                self.trigger_search(0, ctx.waker.clone());
            }
            _ => {}
        }
    }
}

impl Default for PulseSearchPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl BuiltinPlugin for PulseSearchPlugin {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: "pulse-search",
            name: "Pulse 全盘搜索",
            description: "直连 PulseIndex 命名管道极速全盘搜索（退出自动断连释放内存）",
            badge: "全盘搜索",
            version: "0.2.0",
            author: "RTools",
            keywords: &["ps", "pulse", "搜文件", "全盘搜索", "找文件", "everything"],
            matchers: &[ContentMatcher::OverFallback],
            uses_sub_input: true,
            sub_input_placeholder: "输入文件名 / 拼音 / ext:pdf / size:>50mb / dm:today ...",
        }
    }

    fn on_enter(&mut self, initial_query: &str, ctx: &mut PluginCtx) {
        self.needle = initial_query.trim().to_string();
        self.hits.clear();
        self.total = 0;
        self.selected = 0;
        self.error_msg = None;
        if self.has_active_query() {
            self.trigger_search(0, ctx.waker.clone());
        } else {
            let _ = self.cmd_tx.send(WorkerCmd::Probe {
                waker: ctx.waker.clone(),
            });
        }
    }

    fn on_exit(&mut self) {
        self.pending_debounce = None;
        let _ = self.cmd_tx.send(WorkerCmd::Disconnect(
            "已断开连接（15秒后 PulseIndex 自动休眠）".to_string(),
        ));
    }

    fn on_query_change(&mut self, query: &str, ctx: &mut PluginCtx) {
        if self.needle == query {
            return;
        }
        self.needle = query.to_string();
        if !self.has_active_query() {
            self.trigger_search(0, ctx.waker.clone());
        } else {
            self.pending_debounce = Some(Instant::now() + Duration::from_millis(90));
        }
    }

    fn poll(&mut self, ctx: &mut PluginCtx) {
        if let Some(due) = self.pending_debounce
            && Instant::now() >= due
        {
            self.trigger_search(0, ctx.waker.clone());
        }

        while let Ok(evt) = self.evt_rx.try_recv() {
            match evt {
                WorkerEvent::Status(st) => {
                    self.status = st;
                }
                WorkerEvent::Result {
                    append,
                    total,
                    hits,
                    partial,
                    elapsed_ms,
                } => {
                    self.loading = false;
                    self.loading_more = false;
                    self.error_msg = None;
                    self.total = total;
                    self.partial = partial;
                    self.elapsed_ms = elapsed_ms;
                    if append {
                        self.hits.extend(hits);
                    } else {
                        self.hits = hits;
                        self.selected = 0;
                    }
                }
                WorkerEvent::Error(msg) => {
                    self.loading = false;
                    self.loading_more = false;
                    self.error_msg = Some(msg);
                }
            }
        }
    }

    fn pre_input_keys(&mut self, ui: &mut Ui<'_>, ctx: &mut PluginCtx) {
        if ui.take_key(Key::Tab) {
            self.folders_only = !self.folders_only;
            if self.has_active_query() {
                self.trigger_search(0, ctx.waker.clone());
            }
        }
        if !self.hits.is_empty() {
            if ui.take_key(Key::Down) {
                self.selected = (self.selected + 1).min(self.hits.len() - 1);
            }
            if ui.take_key(Key::Up) {
                self.selected = self.selected.saturating_sub(1);
            }
            if ui.take_key(Key::PageDown) {
                self.selected = (self.selected + 8).min(self.hits.len() - 1);
            }
            if ui.take_key(Key::PageUp) {
                self.selected = self.selected.saturating_sub(8);
            }
            if ui.shortcut_pressed(Shortcut::command(Key::Enter)) {
                ui.take_key(Key::Enter);
                self.run_hit_action(self.selected, "reveal", ui, ctx);
            } else if ui.take_key(Key::Enter) {
                self.run_hit_action(self.selected, "open", ui, ctx);
            }
        }
    }

    fn ui(&mut self, ui: &mut Ui<'_>, ctx: &mut PluginCtx) {
        if self.pending_debounce.is_some() {
            ui.request_repaint_after(Duration::from_millis(45));
        }

        // Drag-and-drop a folder to scope search inside it
        if let Some(dropped) = ui.dropped_files().first() {
            let p = dropped.to_string_lossy().into_owned();
            if dropped.is_dir() {
                self.path_prefix = p;
                self.trigger_search(0, ctx.waker.clone());
            } else if let Some(parent) = dropped.parent() {
                self.path_prefix = parent.to_string_lossy().into_owned();
                self.trigger_search(0, ctx.waker.clone());
            }
        }

        let t = ui.theme();

        // Top filter + status bar
        ui.row()
            .w_fill()
            .px(14)
            .py(8)
            .gap(8)
            .items_center()
            .bg_surface()
            .children(|ui| {
                let all_btn = ui.button("全部").small();
                let all_clicked = if !self.folders_only {
                    all_btn.primary().clicked()
                } else {
                    all_btn.outline().clicked()
                };
                if all_clicked && self.folders_only {
                    self.folders_only = false;
                    if self.has_active_query() {
                        self.trigger_search(0, ctx.waker.clone());
                    }
                }

                let dir_btn = ui.button("仅文件夹").small();
                let dir_clicked = if self.folders_only {
                    dir_btn.primary().clicked()
                } else {
                    dir_btn.outline().clicked()
                };
                if dir_clicked && !self.folders_only {
                    self.folders_only = true;
                    if self.has_active_query() {
                        self.trigger_search(0, ctx.waker.clone());
                    }
                }

                let sort_options = [
                    (0usize, "相关度"),
                    (1usize, "修改时间 ↓"),
                    (2usize, "文件大小 ↓"),
                    (3usize, "名称 A-Z"),
                ];
                let prev_sort = self.sort_mode;
                ui.select(&mut self.sort_mode, &sort_options).small().w(116);
                if self.sort_mode != prev_sort && self.has_active_query() {
                    self.trigger_search(0, ctx.waker.clone());
                }

                if !self.path_prefix.is_empty() {
                    let short = Path::new(&self.path_prefix)
                        .file_name()
                        .and_then(|s| s.to_str())
                        .unwrap_or(&self.path_prefix);
                    if ui
                        .badge(format_args!("目录: {short}"))
                        .primary()
                        .closable()
                        .closed()
                    {
                        self.path_prefix.clear();
                        self.trigger_search(0, ctx.waker.clone());
                    }
                }

                ui.spacer();

                let status_label = match self.status.state {
                    ServiceState::Ready => format!("● 已索引 {}", format_count(self.status.count)),
                    ServiceState::Waking => "◌ 唤醒 PulseIndex…".to_string(),
                    ServiceState::Connecting => "◌ 连接中…".to_string(),
                    ServiceState::Indexing => format!("◌ {}", self.status.text),
                    ServiceState::Error => "● 服务未就绪".to_string(),
                    ServiceState::Idle => "○ 休眠省电中".to_string(),
                };
                let status_color = match self.status.state {
                    ServiceState::Ready => Color::hex(0x16a34a),
                    ServiceState::Error => Color::hex(0xdc2626),
                    ServiceState::Waking | ServiceState::Connecting | ServiceState::Indexing => {
                        Color::hex(0xd97706)
                    }
                    ServiceState::Idle => t.muted_foreground,
                };
                ui.text(status_label).text_sm().text_color(status_color);

                if self.has_active_query() && (!self.hits.is_empty() || !self.loading) {
                    let plus = if self.partial { "+" } else { "" };
                    ui.badge(format_args!("{}{} 条 · {}ms", self.total, plus, self.elapsed_ms));
                }
            });

        ui.separator();

        // Main area
        if !self.has_active_query() {
            // Empty state: History + Syntax quick buttons
            ui.column().fill().p(18).gap(14).children(|ui| {
                ui.column().w_fill().gap(4).children(|ui| {
                    ui.text("在顶部输入框键入关键词开始全盘搜索")
                        .font_semibold();
                    ui.text("直连 PulseIndex 命名管道 · 退出自动断开，15 秒后服务休眠归 0 MB（可拖入文件夹限定范围）")
                        .text_sm()
                        .muted();
                });

                if !self.history.items.is_empty() {
                    ui.column().w_fill().gap(8).children(|ui| {
                        ui.row().w_fill().items_center().children(|ui| {
                            ui.text("最近搜索").text_sm().font_medium().muted();
                            ui.spacer();
                            if ui.button("清空").ghost().small().clicked() {
                                self.history.items.clear();
                                let db = PluginDb::new("pulse-search");
                                let _ = db.set_item("history", &self.history);
                            }
                        });
                        let mut picked: Option<String> = None;
                        ui.flow().w_fill().gap(6).children(|ui| {
                            for item in &self.history.items {
                                if ui.button(item).outline().small().clicked() {
                                    picked = Some(item.clone());
                                }
                            }
                        });
                        if let Some(q) = picked {
                            self.needle = q.clone();
                            ctx.set_sub_query(q);
                            self.trigger_search(0, ctx.waker.clone());
                        }
                    });
                }

                ui.column().w_fill().gap(8).children(|ui| {
                    ui.text("常用搜索语法（点击试用）")
                        .text_sm()
                        .font_medium()
                        .muted();
                    let syntaxes = [
                        ("ext:pdf ", "按扩展名筛选"),
                        ("size:>50mb ", "大于 50MB 的文件"),
                        ("dm:today ", "今天修改的文件"),
                        ("*.json", "通配符匹配"),
                        ("report !old", "空格且 / !排除"),
                        ("fapiao", "拼音全拼/首字母"),
                    ];
                    let mut picked: Option<String> = None;
                    ui.flow().w_fill().gap(8).children(|ui| {
                        for (q, desc) in syntaxes {
                            if ui
                                .button(format_args!("{q}  ({desc})"))
                                .outline()
                                .small()
                                .clicked()
                            {
                                picked = Some(q.to_string());
                            }
                        }
                    });
                    if let Some(q) = picked {
                        self.needle = q.clone();
                        ctx.set_sub_query(q);
                        self.trigger_search(0, ctx.waker.clone());
                    }
                });
            });
        } else if let Some(err) = self.error_msg.clone() {
            ui.column()
                .fill()
                .p(24)
                .gap(10)
                .items_center()
                .children(|ui| {
                    ui.text("无法连接 PulseIndex 服务").font_semibold();
                    ui.text(&err).text_sm().muted();
                    if ui.button("重新唤醒 PulseIndex").primary().clicked() {
                        self.trigger_search(0, ctx.waker.clone());
                    }
                });
        } else if self.loading && self.hits.is_empty() {
            ui.column()
                .fill()
                .p(28)
                .gap(10)
                .items_center()
                .children(|ui| {
                    ui.spinner();
                    ui.text(&self.status.text).font_medium();
                    ui.text("首次冷启动唤醒约需 1~2 秒，后续搜索毫秒级响应")
                        .text_sm()
                        .muted();
                });
        } else if self.hits.is_empty() {
            ui.column()
                .fill()
                .p(28)
                .gap(6)
                .items_center()
                .children(|ui| {
                    ui.text("未找到匹配的文件").font_semibold();
                    ui.text(if self.folders_only {
                        "当前已开启「仅文件夹」，按 Tab 可切回全部"
                    } else {
                        "可尝试更短的关键词、拼音或清除目录限定"
                    })
                    .text_sm()
                    .muted();
                });
        } else {
            // Virtual list of hits (uTools dark sleek row style with real Windows icons)
            let hits_snapshot = self.hits.clone();
            let selected = self.selected;
            let has_pulse = self.has_pulse_exe;
            let mut row_action: Option<(usize, &'static str)> = None;

            ui.list(hits_snapshot.len())
                .row_height(50)
                .fill()
                .show(|ui, i| {
                    let hit = &hits_snapshot[i];
                    let is_sel = i == selected;
                    let row_bg = if is_sel {
                        t.accent.alpha(if t.is_dark() { 0.22 } else { 0.14 })
                    } else {
                        t.background
                    };
                    let hover_bg = if is_sel {
                        row_bg
                    } else {
                        t.foreground.alpha(0.05)
                    };
                    let file_icon = icon_util::get_file_icon_fast(&hit.path, hit.is_dir);

                    let (_, row_resp) = ui
                        .row()
                        .fill()
                        .px(12)
                        .gap(10)
                        .items_center()
                        .bg(row_bg)
                        .hover(|s| s.bg(hover_bg))
                        .children_with_response(|ui| {
                            let idx_text = if i < 9 {
                                format!("{}", i + 1)
                            } else {
                                String::new()
                            };
                            ui.text(idx_text)
                                .w(16)
                                .text_sm()
                                .text_color(if is_sel { t.accent } else { t.muted_foreground })
                                .text_align(Align::Center);

                            if let Some(ref bmp) = file_icon {
                                ui.image(bmp).size(20, 20);
                            } else if hit.is_dir {
                                ui.icon(IconName::Folder)
                                    .size(18)
                                    .text_color(Color::hex(0xf59e0b));
                            } else {
                                ui.icon(IconName::File)
                                    .size(18)
                                    .text_color(Color::hex(0x94a3b8));
                            }

                            ui.column().w_fill().gap(1).children(|ui| {
                                ui.text(&hit.name)
                                    .font_medium()
                                    .text_color(if is_sel {
                                        if t.is_dark() {
                                            Color::hex(0x93c5fd)
                                        } else {
                                            Color::hex(0x1d4ed8)
                                        }
                                    } else {
                                        t.foreground
                                    })
                                    .truncate();
                                ui.text(&hit.dir).text_sm().muted().truncate();
                            });

                            ui.column().w(78).items_end().gap(1).children(|ui| {
                                ui.text(format_size(hit.size, hit.is_dir))
                                    .text_sm()
                                    .muted();
                                ui.text(format_time(hit.mtime_ms)).text_sm().muted();
                            });

                            ui.row().gap(4).items_center().children(|ui| {
                                if ui.button("定位").outline().small().clicked() {
                                    row_action = Some((i, "reveal"));
                                }
                                if ui.button("路径").outline().small().clicked() {
                                    row_action = Some((i, "copy_path"));
                                }
                                if ui.button("复制").outline().small().clicked() {
                                    row_action = Some((i, "copy_file"));
                                }
                                if is_sel && has_pulse && ui.button("Pulse").ghost().small().clicked() {
                                    row_action = Some((i, "pulse"));
                                }
                            });
                        });

                    if row_resp.hovered() {
                        ui.set_cursor(CursorIcon::Pointer);
                    }
                    if row_resp.clicked() && row_action.is_none() {
                        row_action = Some((i, "open"));
                    }
                });

            if let Some((idx, act)) = row_action {
                self.selected = idx;
                self.run_hit_action(idx, act, ui, ctx);
            }

            if (self.hits.len() as u32) < self.total && !self.loading_more {
                ui.row()
                    .w_fill()
                    .py(6)
                    .items_center()
                    .children(|ui| {
                        ui.spacer();
                        let plus = if self.partial { "+" } else { "" };
                        if ui
                            .button(format_args!(
                                "加载更多（已显示 {} / {}{}）",
                                self.hits.len(),
                                self.total,
                                plus
                            ))
                            .outline()
                            .small()
                            .clicked()
                        {
                            self.trigger_search(self.hits.len() as u32, ctx.waker.clone());
                        }
                        ui.spacer();
                    });
            }
        }

        ui.separator();
        ui.row()
            .w_fill()
            .px(14)
            .py(6)
            .gap(12)
            .items_center()
            .bg_surface()
            .children(|ui| {
                ui.kbd("Enter");
                ui.text("打开").text_sm().muted();
                ui.kbd("Ctrl+Enter");
                ui.text("定位目录").text_sm().muted();
                ui.kbd("Tab");
                ui.text("切换仅文件夹").text_sm().muted();
                ui.kbd("↑/↓");
                ui.text("选择结果").text_sm().muted();
            });
    }
}

// ---------------------------------------------------------------------------
// Background Named Pipe Client Worker (Windows \\.\pipe\PulseIndex)
// ---------------------------------------------------------------------------

struct PipeConn {
    handle: HANDLE,
}

impl PipeConn {
    fn open() -> Result<Self, u32> {
        let wide: Vec<u16> = std::ffi::OsStr::new(PIPE_PATH)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            Err(unsafe { windows_sys::Win32::Foundation::GetLastError() })
        } else {
            Ok(Self { handle })
        }
    }

    fn write_all(&self, data: &[u8]) -> bool {
        let mut written_total = 0usize;
        while written_total < data.len() {
            let mut written: u32 = 0;
            let ok = unsafe {
                WriteFile(
                    self.handle,
                    data[written_total..].as_ptr(),
                    (data.len() - written_total) as u32,
                    &mut written,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 || written == 0 {
                return false;
            }
            written_total += written as usize;
        }
        true
    }

    fn available_bytes(&self) -> Result<u32, ()> {
        let mut avail: u32 = 0;
        let ok = unsafe {
            PeekNamedPipe(
                self.handle,
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                &mut avail,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 { Err(()) } else { Ok(avail) }
    }

    fn read_chunk(&self, buf: &mut [u8]) -> Result<usize, ()> {
        let mut read_n: u32 = 0;
        let ok = unsafe {
            ReadFile(
                self.handle,
                buf.as_mut_ptr(),
                buf.len() as u32,
                &mut read_n,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 { Err(()) } else { Ok(read_n as usize) }
    }
}

impl Drop for PipeConn {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.handle);
        }
    }
}

fn worker_loop(cmd_rx: Receiver<WorkerCmd>, evt_tx: Sender<WorkerEvent>) {
    let mut conn: Option<PipeConn> = None;
    let mut rx_buf: Vec<u8> = Vec::new();
    let mut waker: Option<Waker> = None;
    let session_id: u64 = (std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(1))
        .wrapping_mul(1000)
        .wrapping_add(std::process::id() as u64);

    let mut next_req_id: u32 = 1;
    let mut active_req_id: u32 = 0;
    let mut active_req_start = Instant::now();
    let mut active_query: Option<SearchQuery> = None;
    let mut waiting_ready_replay = false;
    let mut is_ready = false;
    let mut last_activity = Instant::now();

    let emit_status = |st: ServiceStatus, tx: &Sender<WorkerEvent>, w: &Option<Waker>| {
        let _ = tx.send(WorkerEvent::Status(st));
        if let Some(wk) = w {
            wk.wake();
        }
    };

    loop {
        let timeout = if conn.is_some() {
            Duration::from_millis(16)
        } else {
            Duration::from_millis(120)
        };

        match cmd_rx.recv_timeout(timeout) {
            Ok(cmd) => match cmd {
                WorkerCmd::Probe { waker: w } => {
                    if w.is_some() {
                        waker = w;
                    }
                    if conn.is_none() {
                        match PipeConn::open() {
                            Ok(c) => {
                                c.write_all(&build_frame(REQ_IDX_STATUS, 0, &[]));
                                conn = Some(c);
                                rx_buf.clear();
                                last_activity = Instant::now();
                            }
                            Err(_) => {
                                emit_status(
                                    ServiceStatus {
                                        state: ServiceState::Idle,
                                        ready: false,
                                        count: 0,
                                        text: "休眠省电中（输入关键词自动唤醒）".to_string(),
                                    },
                                    &evt_tx,
                                    &waker,
                                );
                            }
                        }
                    }
                }
                WorkerCmd::Search { query, waker: w } => {
                    if w.is_some() {
                        waker = w;
                    }
                    active_query = Some(query.clone());
                    last_activity = Instant::now();

                    if conn.is_none() {
                        emit_status(
                            ServiceStatus {
                                state: ServiceState::Connecting,
                                ready: false,
                                count: 0,
                                text: "正在连接 PulseIndex…".to_string(),
                            },
                            &evt_tx,
                            &waker,
                        );
                        match connect_or_wake(&evt_tx, &waker) {
                            Ok(c) => {
                                c.write_all(&build_frame(REQ_IDX_STATUS, 0, &[]));
                                conn = Some(c);
                                rx_buf.clear();
                                is_ready = false;
                            }
                            Err(msg) => {
                                emit_status(
                                    ServiceStatus {
                                        state: ServiceState::Error,
                                        ready: false,
                                        count: 0,
                                        text: msg.clone(),
                                    },
                                    &evt_tx,
                                    &waker,
                                );
                                let _ = evt_tx.send(WorkerEvent::Error(msg));
                                if let Some(ref wk) = waker {
                                    wk.wake();
                                }
                                continue;
                            }
                        }
                    }

                    if let Some(ref c) = conn {
                        if !is_ready {
                            waiting_ready_replay = true;
                            c.write_all(&build_frame(REQ_IDX_STATUS, 0, &[]));
                        } else {
                            waiting_ready_replay = false;
                            let req_id = next_req_id;
                            next_req_id = next_req_id.wrapping_add(1).max(1);
                            active_req_id = req_id;
                            active_req_start = Instant::now();
                            let payload = build_search_payload(&query, session_id);
                            if !c.write_all(&build_frame(REQ_IDX_SEARCH, req_id, &payload)) {
                                conn = None;
                                is_ready = false;
                            }
                        }
                    }
                }
                WorkerCmd::Cancel => {
                    active_req_id = next_req_id;
                    next_req_id = next_req_id.wrapping_add(1).max(1);
                    active_query = None;
                    waiting_ready_replay = false;
                    if let Some(ref c) = conn {
                        c.write_all(&build_frame(
                            REQ_IDX_CANCEL_SESSION,
                            0,
                            &session_id.to_le_bytes(),
                        ));
                    }
                }
                WorkerCmd::Disconnect(reason) => {
                    waiting_ready_replay = false;
                    is_ready = false;
                    if let Some(c) = conn.take() {
                        c.write_all(&build_frame(
                            REQ_IDX_CANCEL_SESSION,
                            0,
                            &session_id.to_le_bytes(),
                        ));
                        drop(c);
                    }
                    rx_buf.clear();
                    emit_status(
                        ServiceStatus {
                            state: ServiceState::Idle,
                            ready: false,
                            count: 0,
                            text: reason,
                        },
                        &evt_tx,
                        &waker,
                    );
                }
            },
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }

        // Idle disconnect after 120s so PulseIndex frees memory
        if conn.is_some() && last_activity.elapsed() > Duration::from_secs(120) {
            if let Some(c) = conn.take() {
                c.write_all(&build_frame(
                    REQ_IDX_CANCEL_SESSION,
                    0,
                    &session_id.to_le_bytes(),
                ));
                drop(c);
            }
            rx_buf.clear();
            is_ready = false;
            emit_status(
                ServiceStatus {
                    state: ServiceState::Idle,
                    ready: false,
                    count: 0,
                    text: "空闲超时，已断开释放内存".to_string(),
                },
                &evt_tx,
                &waker,
            );
        }

        // Pump incoming pipe bytes without blocking
        if let Some(ref c) = conn {
            let mut pipe_broken = false;
            match c.available_bytes() {
                Ok(avail) if avail > 0 => {
                    let mut tmp = vec![0u8; (avail as usize).min(256 * 1024)];
                    match c.read_chunk(&mut tmp) {
                        Ok(n) if n > 0 => {
                            rx_buf.extend_from_slice(&tmp[..n]);
                            last_activity = Instant::now();
                        }
                        _ => pipe_broken = true,
                    }
                }
                Ok(_) => {}
                Err(()) => pipe_broken = true,
            }

            if pipe_broken {
                conn = None;
                rx_buf.clear();
                is_ready = false;
                emit_status(
                    ServiceStatus {
                        state: ServiceState::Idle,
                        ready: false,
                        count: 0,
                        text: "管道已断开".to_string(),
                    },
                    &evt_tx,
                    &waker,
                );
                continue;
            }

            // Parse complete PIDX frames
            while rx_buf.len() >= 16 {
                let magic = u32::from_le_bytes(rx_buf[0..4].try_into().unwrap());
                let msg_type = u32::from_le_bytes(rx_buf[4..8].try_into().unwrap());
                let req_id = u32::from_le_bytes(rx_buf[8..12].try_into().unwrap());
                let payload_len = u32::from_le_bytes(rx_buf[12..16].try_into().unwrap()) as usize;

                if magic != INDEX_MAGIC || payload_len > MAX_PAYLOAD_BYTES {
                    conn = None;
                    rx_buf.clear();
                    is_ready = false;
                    break;
                }
                if rx_buf.len() < 16 + payload_len {
                    break;
                }
                let payload = rx_buf[16..16 + payload_len].to_vec();
                rx_buf.drain(..16 + payload_len);

                if msg_type == RSP_IDX_STATUS {
                    if let Some((ready, count, text)) = parse_status_payload(&payload) {
                        is_ready = ready;
                        let st = ServiceStatus {
                            state: if ready {
                                ServiceState::Ready
                            } else {
                                ServiceState::Indexing
                            },
                            ready,
                            count,
                            text: if text.is_empty() {
                                if ready {
                                    format!("已索引 {count} 项")
                                } else {
                                    "正在加载索引…".to_string()
                                }
                            } else {
                                text
                            },
                        };
                        emit_status(st, &evt_tx, &waker);

                        if ready && waiting_ready_replay
                            && let Some(ref q) = active_query
                            && let Some(ref c_ref) = conn
                        {
                            waiting_ready_replay = false;
                            let id = next_req_id;
                            next_req_id = next_req_id.wrapping_add(1).max(1);
                            active_req_id = id;
                            active_req_start = Instant::now();
                            let pl = build_search_payload(q, session_id);
                            c_ref.write_all(&build_frame(REQ_IDX_SEARCH, id, &pl));
                        }
                    }
                } else if msg_type == RSP_IDX_SEARCH {
                    if req_id != active_req_id {
                        continue;
                    }
                    if let Some((total, hits, partial)) = parse_search_payload(&payload) {
                        let append = active_query.as_ref().is_some_and(|q| q.offset > 0);
                        let elapsed_ms = active_req_start.elapsed().as_millis() as u64;
                        let _ = evt_tx.send(WorkerEvent::Result {
                            append,
                            total,
                            hits,
                            partial,
                            elapsed_ms,
                        });
                        if let Some(ref wk) = waker {
                            wk.wake();
                        }
                    }
                }
            }
        }
    }
}

fn connect_or_wake(evt_tx: &Sender<WorkerEvent>, waker: &Option<Waker>) -> Result<PipeConn, String> {
    if let Ok(c) = PipeConn::open() {
        return Ok(c);
    }

    let _ = evt_tx.send(WorkerEvent::Status(ServiceStatus {
        state: ServiceState::Waking,
        ready: false,
        count: 0,
        text: "正在按需唤醒 PulseIndex 服务…".to_string(),
    }));
    if let Some(wk) = waker {
        wk.wake();
    }

    start_pulse_service()?;

    let deadline = Instant::now() + Duration::from_secs(12);
    while Instant::now() < deadline {
        if let Ok(c) = PipeConn::open() {
            return Ok(c);
        }
        std::thread::sleep(Duration::from_millis(160));
    }
    Err("唤醒 PulseIndex 服务超时，请检查 Pulse 索引服务是否正常".to_string())
}

fn start_pulse_service() -> Result<(), String> {
    let out = Command::new("sc.exe")
        .args(["start", SERVICE_NAME, "--enable-search"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("无法执行 sc.exe: {e}"))?;

    if out.status.success() {
        return Ok(());
    }
    let code = out.status.code().unwrap_or(-1);
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if code == 1056 || combined.contains("1056") {
        return Ok(());
    }
    if code == 1060 || combined.contains("1060") {
        return Err("未检测到 PulseIndex 服务，请先在 Pulse 设置中开启全盘索引服务".to_string());
    }
    if code == 1058 || combined.contains("1058") {
        return Err("PulseIndex 服务已被禁用，请在服务管理或 Pulse 设置中重新启用".to_string());
    }
    if code == 5 || combined.contains("拒绝访问") || combined.to_lowercase().contains("access is denied") {
        return Err("无权限启动 PulseIndex 服务，请检查 Pulse 服务安装状态".to_string());
    }
    Err(format!("唤醒 PulseIndex 服务失败（退出码 {code}）"))
}

fn encode_wstring(s: &str, out: &mut Vec<u8>) {
    let utf16: Vec<u16> = s.encode_utf16().collect();
    out.extend_from_slice(&(utf16.len() as u32).to_le_bytes());
    for unit in utf16 {
        out.extend_from_slice(&unit.to_le_bytes());
    }
}

fn read_wstring(buf: &[u8], off: &mut usize) -> Option<String> {
    if *off + 4 > buf.len() {
        return None;
    }
    let count = u32::from_le_bytes(buf[*off..*off + 4].try_into().ok()?) as usize;
    *off += 4;
    let byte_len = count.checked_mul(2)?;
    if *off + byte_len > buf.len() {
        return None;
    }
    let mut units = Vec::with_capacity(count);
    for chunk in buf[*off..*off + byte_len].chunks_exact(2) {
        units.push(u16::from_le_bytes([chunk[0], chunk[1]]));
    }
    *off += byte_len;
    Some(String::from_utf16_lossy(&units))
}

fn build_frame(msg_type: u32, req_id: u32, payload: &[u8]) -> Vec<u8> {
    let mut frame = Vec::with_capacity(16 + payload.len());
    frame.extend_from_slice(&INDEX_MAGIC.to_le_bytes());
    frame.extend_from_slice(&msg_type.to_le_bytes());
    frame.extend_from_slice(&req_id.to_le_bytes());
    frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    frame.extend_from_slice(payload);
    frame
}

fn build_search_payload(q: &SearchQuery, session_id: u64) -> Vec<u8> {
    let mut flags: u32 = 0;
    if q.rank {
        flags |= 1;
    }
    if q.folders_only {
        flags |= 2;
    }
    if q.sort_desc {
        flags |= 4;
    }

    let mut out = Vec::with_capacity(64 + q.needle.len() * 2 + q.path_prefix.len() * 2);
    out.extend_from_slice(&flags.to_le_bytes());
    out.extend_from_slice(&q.sort.to_le_bytes());
    out.extend_from_slice(&q.limit.clamp(1, 1000).to_le_bytes());
    out.extend_from_slice(&q.offset.to_le_bytes());
    encode_wstring(&q.needle, &mut out);
    encode_wstring(&q.path_prefix, &mut out);
    out.extend_from_slice(&session_id.to_le_bytes());
    out
}

fn parse_status_payload(buf: &[u8]) -> Option<(bool, u32, String)> {
    if buf.len() < 8 {
        return None;
    }
    let ready = u32::from_le_bytes(buf[0..4].try_into().ok()?) != 0;
    let count = u32::from_le_bytes(buf[4..8].try_into().ok()?);
    let mut off = 8;
    let text = read_wstring(buf, &mut off)?;
    Some((ready, count, text))
}

fn parse_search_payload(buf: &[u8]) -> Option<(u32, Vec<SearchHit>, bool)> {
    if buf.len() < 8 {
        return None;
    }
    let total = u32::from_le_bytes(buf[0..4].try_into().ok()?);
    let hit_count = u32::from_le_bytes(buf[4..8].try_into().ok()?) as usize;
    let mut off = 8;
    let mut hits = Vec::with_capacity(hit_count.min(1000));

    for _ in 0..hit_count {
        let full_path = read_wstring(buf, &mut off)?;
        let name = read_wstring(buf, &mut off)?;
        if off + 20 > buf.len() {
            return None;
        }
        let flags = u32::from_le_bytes(buf[off..off + 4].try_into().ok()?);
        off += 4;
        let size_lo = u32::from_le_bytes(buf[off..off + 4].try_into().ok()?) as u64;
        off += 4;
        let size_hi = u32::from_le_bytes(buf[off..off + 4].try_into().ok()?) as u64;
        off += 4;
        let mt_lo = u32::from_le_bytes(buf[off..off + 4].try_into().ok()?) as u64;
        off += 4;
        let mt_hi = u32::from_le_bytes(buf[off..off + 4].try_into().ok()?) as u64;
        off += 4;

        let size = (size_hi << 32) | size_lo;
        let ft = (mt_hi << 32) | mt_lo;
        let mtime_ms = if ft >= UNIX_FILETIME_EPOCH {
            ((ft - UNIX_FILETIME_EPOCH) / 10_000) as i64
        } else {
            0
        };
        let dir = Path::new(&full_path)
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();

        hits.push(SearchHit {
            path: full_path,
            name,
            dir,
            is_dir: (flags & 1) != 0,
            size,
            mtime_ms,
        });
    }

    if off + 8 <= buf.len() {
        off += 8; // revision
    }
    let partial = if off + 4 <= buf.len() {
        u32::from_le_bytes(buf[off..off + 4].try_into().ok()?) != 0
    } else {
        false
    };

    Some((total, hits, partial))
}

fn find_pulse_executable() -> Option<String> {
    let mut candidates = vec![
        r"D:\Software\Pulse\pulse.exe".to_string(),
        r"C:\Program Files\Pulse\pulse.exe".to_string(),
    ];
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        candidates.push(format!(r"{local}\Pulse\pulse.exe"));
    }
    candidates.into_iter().find(|p| Path::new(p).exists())
}

fn format_count(n: u32) -> String {
    if n >= 10_000 {
        format!("{:.1}万", n as f64 / 10_000.0)
    } else {
        n.to_string()
    }
}

fn format_size(bytes: u64, is_dir: bool) -> String {
    if is_dir {
        return "文件夹".to_string();
    }
    if bytes == 0 {
        return "0 B".to_string();
    }
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024.0 && u < units.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    if v >= 10.0 || u == 0 {
        format!("{} {}", v.round() as u64, units[u])
    } else {
        format!("{v:.1} {}", units[u])
    }
}

fn format_time(ms: i64) -> String {
    if ms <= 0 {
        return String::new();
    }
    let Some(dt) = Local.timestamp_millis_opt(ms).single() else {
        return String::new();
    };
    let now: DateTime<Local> = Local::now();
    if dt.date_naive() == now.date_naive() {
        dt.format("今天 %H:%M").to_string()
    } else if dt.format("%Y").to_string() == now.format("%Y").to_string() {
        dt.format("%m-%d %H:%M").to_string()
    } else {
        dt.format("%Y-%m-%d").to_string()
    }
}

use cpui::{
    Align, App, AppControl, Appearance, Bitmap, Color, CursorIcon, IconName, Key, Mods, Options,
    Shortcut, Ui, Waker, Window,
};
use cpui_desktop::{
    Event as HotkeyEvent, GlobalShortcuts, SingleInstance, Tray, TrayEvent, TrayItem, TrayMenu,
};
use launcher_core::app_scanner::{AppEntry, AppIndex, LaunchTarget};
use launcher_core::fuzzy::SearchTokens;
use launcher_core::icon_util;
use launcher_core::plugin::{
    BuiltinPlugin, DynamicQueryItem, InstalledDynamicPlugin, PluginCtx,
};
use launcher_core::store::{self, RemotePluginEntry, RemoteRegistry, StoreSettings};
use launcher_core::win_util;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use plugin_hosts::HostsPlugin;
use plugin_json_editor::JsonEditorPlugin;
use plugin_kill_process::KillProcessPlugin;
use plugin_pulse_search::PulseSearchPlugin;
use plugin_remote_desktop::RemoteDesktopPlugin;
use plugin_screen_recorder::ScreenRecorderPlugin;

const WINDOW_WIDTH: f32 = 800.0;
const GRID_COLS: usize = 9;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    Home,
    BuiltinPlugin(usize),
    DynamicPlugin(usize),
    Store,
}

#[derive(Clone)]
enum GridAction {
    BuiltinPlugin {
        index: usize,
        id: &'static str,
        name: String,
        initial_query: String,
        badge_tag: Option<&'static str>,
    },
    DynamicPlugin {
        index: usize,
        name: String,
    },
    App(AppEntry),
    OpenStore,
    RescanApps,
}

/// 2D navigation rows matching ZTools / uTools grid navigation.
struct NavGrid {
    app_rows: Vec<Vec<GridAction>>,
    plugin_rows: Vec<Vec<GridAction>>,
    total_apps: usize,
}

impl NavGrid {
    fn total_rows(&self) -> usize {
        self.app_rows.len() + self.plugin_rows.len()
    }

    fn row_at(&self, r: usize) -> Option<&[GridAction]> {
        if r < self.app_rows.len() {
            Some(&self.app_rows[r])
        } else {
            self.plugin_rows
                .get(r - self.app_rows.len())
                .map(|v| v.as_slice())
        }
    }

    fn get(&self, r: usize, c: usize) -> Option<&GridAction> {
        self.row_at(r).and_then(|row| row.get(c))
    }

    fn clamp(&self, r: &mut usize, c: &mut usize) {
        let rows = self.total_rows();
        if rows == 0 {
            *r = 0;
            *c = 0;
            return;
        }
        *r = (*r).min(rows - 1);
        let cols = self.row_at(*r).map_or(0, |row| row.len());
        if cols == 0 {
            *c = 0;
        } else {
            *c = (*c).min(cols - 1);
        }
    }

    fn move_right(&self, r: &mut usize, c: &mut usize) {
        self.clamp(r, c);
        let Some(row) = self.row_at(*r) else { return };
        if *c + 1 < row.len() {
            *c += 1;
        } else if *r + 1 < self.total_rows() {
            *r += 1;
            *c = 0;
        }
    }

    fn move_left(&self, r: &mut usize, c: &mut usize) {
        self.clamp(r, c);
        if *c > 0 {
            *c -= 1;
        } else if *r > 0 {
            *r -= 1;
            let prev_len = self.row_at(*r).map_or(1, |row| row.len());
            *c = prev_len.saturating_sub(1);
        }
    }

    fn move_down(&self, r: &mut usize, c: &mut usize) {
        self.clamp(r, c);
        if *r + 1 < self.total_rows() {
            *r += 1;
            let len = self.row_at(*r).map_or(1, |row| row.len());
            *c = (*c).min(len.saturating_sub(1));
        }
    }

    fn move_up(&self, r: &mut usize, c: &mut usize) {
        self.clamp(r, c);
        if *r > 0 {
            *r -= 1;
            let len = self.row_at(*r).map_or(1, |row| row.len());
            *c = (*c).min(len.saturating_sub(1));
        }
    }
}

struct DetachedPluginWindow {
    window: Window,
    plugin: Box<dyn BuiltinPlugin>,
    sub_query: String,
    pinned: bool,
    want_focus: bool,
    input_press_origin: Option<(f32, f32)>,
    toast: Option<(String, Instant)>,
}

enum StoreBgEvent {
    RegistryLoaded(Result<RemoteRegistry, String>),
    PluginInstalled(Result<InstalledDynamicPlugin, String>),
}

pub struct RToolsApp {
    instance: Option<SingleInstance>,
    shortcuts: Option<GlobalShortcuts>,
    tray: Option<Tray>,
    desktop_initialized: bool,
    logo_bitmap: Bitmap,

    // Theme & main window state
    dark_mode: bool,
    main_pinned: bool,
    menu_open: bool,
    last_window_height: f32,
    input_press_origin: Option<(f32, f32)>,

    // Core search & apps
    app_index: AppIndex,
    query: String,
    sub_query: String,
    sel_row: usize,
    sel_col: usize,
    apps_expanded: bool,

    // Built-in & external dynamic plugins
    plugins: Vec<Box<dyn BuiltinPlugin>>,
    plugin_tokens: Vec<SearchTokens>,
    dynamic_plugins: Vec<InstalledDynamicPlugin>,
    dynamic_tokens: Vec<SearchTokens>,
    dynamic_items: Vec<DynamicQueryItem>,
    dynamic_selected: usize,
    dynamic_last_query: String,

    // Detached independent plugin windows (uTools-style 窗口分离)
    detached_windows: Vec<DetachedPluginWindow>,
    next_detached_id: u64,

    // Current view in main window
    mode: ViewMode,

    // Remote plugin store state
    store_settings: StoreSettings,
    remote_registry: Option<RemoteRegistry>,
    store_loading: bool,
    store_status: String,
    store_tx: Sender<StoreBgEvent>,
    store_rx: Receiver<StoreBgEvent>,

    // Main window toast & pending focus/hide
    toast: Option<(String, Instant)>,
    want_hide_window: bool,
    want_focus_input: bool,
}

impl RToolsApp {
    pub fn new(instance: Option<SingleInstance>) -> Self {
        let plugins = create_all_builtin_plugins();
        let plugin_tokens: Vec<SearchTokens> = plugins
            .iter()
            .map(|p| {
                let m = p.meta();
                let kws: Vec<String> = m.keywords.iter().map(|s| (*s).to_string()).collect();
                SearchTokens::new(m.name, &kws)
            })
            .collect();

        let dynamic_plugins = store::load_installed_dynamic_plugins();
        let dynamic_tokens = build_dynamic_tokens(&dynamic_plugins);
        let store_settings: StoreSettings = launcher_core::load_json("store_settings.json");
        let (store_tx, store_rx) = mpsc::channel();

        Self {
            instance,
            shortcuts: None,
            tray: None,
            desktop_initialized: false,
            logo_bitmap: icon_util::generate_rtools_bitmap(48),
            dark_mode: true,
            main_pinned: false,
            menu_open: false,
            last_window_height: 440.0,
            input_press_origin: None,
            app_index: AppIndex::new(),
            query: String::new(),
            sub_query: String::new(),
            sel_row: 0,
            sel_col: 0,
            apps_expanded: false,
            plugins,
            plugin_tokens,
            dynamic_plugins,
            dynamic_tokens,
            dynamic_items: Vec::new(),
            dynamic_selected: 0,
            dynamic_last_query: String::new(),
            detached_windows: Vec::new(),
            next_detached_id: 1,
            mode: ViewMode::Home,
            store_settings,
            remote_registry: None,
            store_loading: false,
            store_status: "支持 Cloudflare R2 (r2.dev) / Cloudflare Pages / GitHub Raw + jsDelivr / Gitee 免费插件源".to_string(),
            store_tx,
            store_rx,
            toast: None,
            want_hide_window: false,
            want_focus_input: true,
        }
    }

    fn show_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now() + Duration::from_secs(3)));
    }

    fn enter_builtin(&mut self, idx: usize, initial_query: &str, waker: Option<Waker>) {
        self.leave_current_plugin();
        if idx < self.plugins.len() {
            self.mode = ViewMode::BuiltinPlugin(idx);
            self.sub_query = initial_query.to_string();
            self.menu_open = false;
            let mut ctx = PluginCtx::new(waker, self.dark_mode);
            self.plugins[idx].on_enter(initial_query, &mut ctx);
            self.apply_host_actions(ctx);
            self.want_focus_input = true;
        }
    }

    /// Detaches the active plugin into its own independent floating window AND hides the main launcher window (just like uTools!).
    fn detach_builtin(&mut self, idx: usize, ui: &mut Ui<'_>) {
        if idx >= self.plugins.len() {
            return;
        }
        let meta = self.plugins[idx].meta();
        let initial_q = self.sub_query.clone();
        let current_pos = ui.window_position();

        // Exit inside main launcher, reset to clean Home, and hide the original main window!
        self.leave_current_plugin();
        self.query.clear();
        self.sel_row = 0;
        self.sel_col = 0;
        self.want_hide_window = true;

        let Some(mut plugin) = create_builtin_plugin_by_id(meta.id) else {
            return;
        };
        let mut ctx = PluginCtx::new(Some(ui.waker()), self.dark_mode);
        plugin.on_enter(&initial_q, &mut ctx);

        let win_id = self.next_detached_id;
        self.next_detached_id += 1;
        let window = Window::named(("rtools-detached", win_id));

        let mut opts = Options::new(format!("{} - RTools", meta.name))
            .size(820, 560)
            .min_size(600, 380)
            .decorations(false)
            .icon(icon_util::get_plugin_bitmap(meta.id));
        if let Some((x, y)) = current_pos {
            opts = opts.position(x, y);
        }
        ui.open_window(window, opts);

        self.detached_windows.push(DetachedPluginWindow {
            window,
            plugin,
            sub_query: initial_q,
            pinned: false,
            want_focus: true,
            input_press_origin: None,
            toast: ctx
                .actions
                .toast
                .map(|m| (m, Instant::now() + Duration::from_secs(3))),
        });
    }

    fn enter_dynamic(&mut self, idx: usize, initial_query: &str) {
        self.leave_current_plugin();
        if idx < self.dynamic_plugins.len() {
            self.mode = ViewMode::DynamicPlugin(idx);
            self.sub_query = initial_query.to_string();
            self.menu_open = false;
            self.dynamic_last_query.clear();
            self.dynamic_items.clear();
            self.dynamic_selected = 0;
            self.run_dynamic_query(idx);
            self.want_focus_input = true;
        }
    }

    fn run_dynamic_query(&mut self, idx: usize) {
        let Some(p) = self.dynamic_plugins.get(idx) else {
            return;
        };
        self.dynamic_last_query = self.sub_query.clone();
        match p.query(&self.sub_query) {
            Ok(resp) => {
                self.dynamic_items = resp.items;
                self.dynamic_selected = 0;
                if let Some(msg) = resp.message {
                    self.show_toast(msg);
                }
            }
            Err(e) => {
                self.dynamic_items.clear();
                self.show_toast(e);
            }
        }
    }

    fn leave_current_plugin(&mut self) {
        if let ViewMode::BuiltinPlugin(idx) = self.mode
            && idx < self.plugins.len()
        {
            self.plugins[idx].on_exit();
        }
        self.mode = ViewMode::Home;
        self.sub_query.clear();
    }

    fn apply_host_actions(&mut self, ctx: PluginCtx) {
        if let Some(msg) = ctx.actions.toast {
            self.show_toast(msg);
        }
        if let Some(sq) = ctx.actions.set_sub_query {
            self.sub_query = sq;
        }
        if ctx.actions.toggle_theme {
            self.dark_mode = !self.dark_mode;
        }
        if ctx.actions.close_plugin {
            self.leave_current_plugin();
        }
        if ctx.actions.hide_window {
            self.leave_current_plugin();
            self.want_hide_window = true;
        }
    }

    fn init_desktop_integrations(&mut self, app: &mut AppControl<'_>) {
        if self.desktop_initialized {
            return;
        }
        self.desktop_initialized = true;

        if let Ok(gs) = GlobalShortcuts::new("io.rtools.launcher") {
            let alt_space = Shortcut {
                mods: Mods {
                    alt: true,
                    ..Mods::default()
                },
                key: Key::Space.into(),
            };
            let _ = gs.register(alt_space, "显示/隐藏 RTools 启动器");
            gs.wake_with(app.waker());
            self.shortcuts = Some(gs);
        }

        let icon = icon_util::generate_rtools_bitmap(32);
        if let Ok(tray) = Tray::new("io.rtools.launcher", &icon) {
            let menu = TrayMenu::new()
                .item(TrayItem::new("toggle", "显示 / 隐藏 RTools (Alt+Space)"))
                .item(TrayItem::new("store", "插件应用市场（远程下载）"))
                .item(TrayItem::new("rescan", "刷新系统应用索引"))
                .separator()
                .item(TrayItem::new("theme", "切换深色 / 浅色外观"))
                .separator()
                .item(TrayItem::new("quit", "退出 RTools"));
            tray.set_tooltip("RTools · 轻量极速桌面启动器 (Alt+Space)");
            tray.set_menu(&menu);
            tray.wake_with(app.waker());
            self.tray = Some(tray);
        }

        if let Some(ref inst) = self.instance {
            inst.wake_with(app.waker());
        }
    }

    /// Builds the 2D uTools/ZTools grid (`搜索结果` + `匹配结果`) with 9 columns per row.
    fn build_nav_grid(&self) -> NavGrid {
        let q = self.query.trim();
        let mut app_items: Vec<GridAction> = Vec::new();
        let mut plugin_scored: Vec<(i32, GridAction)> = Vec::new();

        let app_limit = if q.is_empty() { 18 } else { 72 };
        for (entry, _score) in self.app_index.search(q, app_limit) {
            app_items.push(GridAction::App(entry));
        }

        for (i, plugin) in self.plugins.iter().enumerate() {
            let meta = plugin.meta();
            if q.is_empty() {
                plugin_scored.push((
                    500 - i as i32,
                    GridAction::BuiltinPlugin {
                        index: i,
                        id: meta.id,
                        name: meta.name.to_string(),
                        initial_query: String::new(),
                        badge_tag: None,
                    },
                ));
            } else if let Some(s) = self.plugin_tokens[i].score(q) {
                plugin_scored.push((
                    s + 100,
                    GridAction::BuiltinPlugin {
                        index: i,
                        id: meta.id,
                        name: meta.name.to_string(),
                        initial_query: String::new(),
                        badge_tag: None,
                    },
                ));
            }
        }

        for (i, dp) in self.dynamic_plugins.iter().enumerate() {
            if q.is_empty() || self.dynamic_tokens[i].score(q).is_some() {
                let s = if q.is_empty() {
                    420 - i as i32
                } else {
                    self.dynamic_tokens[i].score(q).unwrap_or(0) + 90
                };
                plugin_scored.push((
                    s,
                    GridAction::DynamicPlugin {
                        index: i,
                        name: dp.manifest.name.clone(),
                    },
                ));
            }
        }

        let store_tokens = SearchTokens::new(
            "插件应用市场",
            &[
                "store".into(),
                "market".into(),
                "plugin".into(),
                "插件".into(),
                "下载".into(),
                "市场".into(),
            ],
        );
        if q.is_empty() || store_tokens.score(q).is_some() {
            plugin_scored.push((300, GridAction::OpenStore));
        }

        let rescan_tokens = SearchTokens::new(
            "刷新应用",
            &["refresh".into(), "rescan".into(), "扫描".into()],
        );
        if !q.is_empty() && rescan_tokens.score(q).is_some() {
            plugin_scored.push((280, GridAction::RescanApps));
        }

        plugin_scored.sort_by(|a, b| b.0.cmp(&a.0));
        let mut plugin_items: Vec<GridAction> = plugin_scored.into_iter().map(|(_, a)| a).collect();

        if !q.is_empty() {
            let already_pulse = plugin_items.iter().any(|x| {
                matches!(x, GridAction::BuiltinPlugin { id: "pulse-search", .. })
            });
            if !already_pulse {
                plugin_items.insert(
                    0,
                    GridAction::BuiltinPlugin {
                        index: 0,
                        id: "pulse-search",
                        name: "Pulse 全盘搜索".to_string(),
                        initial_query: q.to_string(),
                        badge_tag: None,
                    },
                );
            }
            if !plugin_items.iter().any(|x| matches!(x, GridAction::OpenStore)) {
                plugin_items.push(GridAction::OpenStore);
            }
        }

        let total_apps = app_items.len();
        let visible_app_count = if self.apps_expanded {
            total_apps
        } else {
            total_apps.min(GRID_COLS * 2)
        };
        let app_rows: Vec<Vec<GridAction>> = app_items[..visible_app_count]
            .chunks(GRID_COLS)
            .map(|c| c.to_vec())
            .collect();
        let plugin_rows: Vec<Vec<GridAction>> = plugin_items
            .chunks(GRID_COLS)
            .map(|c| c.to_vec())
            .collect();

        NavGrid {
            app_rows,
            plugin_rows,
            total_apps,
        }
    }

    fn sync_main_window_height(&mut self, ui: &mut Ui<'_>, grid: Option<&NavGrid>) {
        let target: f32 = match self.mode {
            ViewMode::Home => {
                let mut h = 58.0; // top search bar
                if self.menu_open {
                    h += 40.0;
                }
                if let Some(g) = grid {
                    if !g.app_rows.is_empty() {
                        h += 32.0 + (g.app_rows.len().min(3) as f32) * 86.0;
                    }
                    if !g.plugin_rows.is_empty() {
                        h += 34.0 + (g.plugin_rows.len().min(2) as f32) * 86.0;
                    }
                    h += 18.0;
                }
                if self.toast.is_some() {
                    h += 30.0;
                }
                h.clamp(220.0, 560.0)
            }
            ViewMode::BuiltinPlugin(_) | ViewMode::DynamicPlugin(_) | ViewMode::Store => 556.0,
        };

        if (target - self.last_window_height).abs() >= 4.0 {
            self.last_window_height = target;
            ui.set_window_size(WINDOW_WIDTH, target);
        }
    }

    fn execute_grid_action(&mut self, action: GridAction, waker: Option<Waker>) {
        match action {
            GridAction::BuiltinPlugin {
                index,
                initial_query,
                ..
            } => {
                self.enter_builtin(index, &initial_query, waker);
            }
            GridAction::DynamicPlugin { index, .. } => {
                self.enter_dynamic(index, "");
            }
            GridAction::App(entry) => {
                self.app_index.record_launch(&entry.id);
                match entry.launch() {
                    Ok(()) => {
                        self.query.clear();
                        self.apps_expanded = false;
                        self.sel_row = 0;
                        self.sel_col = 0;
                        self.want_hide_window = true;
                    }
                    Err(e) => self.show_toast(e),
                }
            }
            GridAction::OpenStore => {
                self.leave_current_plugin();
                self.mode = ViewMode::Store;
            }
            GridAction::RescanApps => {
                self.app_index.trigger_rescan(waker);
                self.show_toast("正在重新扫描系统与已安装应用…");
            }
        }
    }

    fn fetch_remote_registry(&mut self, waker: Option<Waker>) {
        let _ = launcher_core::save_json("store_settings.json", &self.store_settings);
        let url = self.store_settings.registry_url.clone();
        let tx = self.store_tx.clone();
        self.store_loading = true;
        self.store_status = format!("正在拉取插件列表: {url} ...");
        std::thread::spawn(move || {
            let res = store::fetch_registry(&url);
            let _ = tx.send(StoreBgEvent::RegistryLoaded(res));
            if let Some(w) = waker {
                w.wake();
            }
        });
    }

    fn install_remote(&mut self, entry: RemotePluginEntry, waker: Option<Waker>) {
        let mirror = self.store_settings.mirror_prefix.clone();
        let tx = self.store_tx.clone();
        self.store_loading = true;
        self.store_status = format!("正在下载并校验插件 {} ...", entry.name);
        std::thread::spawn(move || {
            let res = store::install_remote_plugin(&entry, &mirror);
            let _ = tx.send(StoreBgEvent::PluginInstalled(res));
            if let Some(w) = waker {
                w.wake();
            }
        });
    }

    fn reload_dynamic_plugins(&mut self) {
        self.dynamic_plugins = store::load_installed_dynamic_plugins();
        self.dynamic_tokens = build_dynamic_tokens(&self.dynamic_plugins);
    }

    /// Renders a single uTools-style 9-column icon tile (`82 x 82`) with pointer cursor & real icons.
    fn render_grid_tile(
        ui: &mut Ui<'_>,
        action: &GridAction,
        selected: bool,
        dark_mode: bool,
    ) -> (bool, bool) {
        let tile_bg = if selected {
            if dark_mode {
                Color::hex(0x4b4b52)
            } else {
                Color::hex(0xdbeafe)
            }
        } else {
            Color::hex(0x000000).alpha(0.0)
        };
        let hover_bg = if selected {
            tile_bg
        } else if dark_mode {
            Color::hex(0x3a3a40)
        } else {
            Color::hex(0xeceef2)
        };
        let label_color = if selected {
            if dark_mode {
                Color::hex(0xf59e0b)
            } else {
                Color::hex(0x1d4ed8)
            }
        } else if dark_mode {
            Color::hex(0xdcdce2)
        } else {
            Color::hex(0x1f2937)
        };

        let (_, resp) = ui
            .column()
            .w(82)
            .h(82)
            .px(3)
            .py(7)
            .gap(6)
            .rounded_lg()
            .bg(tile_bg)
            .hover(|s| s.bg(hover_bg))
            .items_center()
            .justify_center()
            .children_with_response(|ui| match action {
                GridAction::App(entry) => {
                    let bmp = resolve_app_bitmap(entry);
                    if let Some(ref b) = bmp {
                        ui.image(b).size(36, 36);
                    } else {
                        let fallback = icon_util::get_plugin_bitmap("store");
                        ui.image(&fallback).size(34, 34);
                    }
                    ui.text(truncate_chars(&entry.name, 7))
                        .text_sm()
                        .text_color(label_color)
                        .text_align(Align::Center)
                        .truncate();
                }
                GridAction::BuiltinPlugin {
                    id,
                    name,
                    badge_tag,
                    ..
                } => {
                    let bmp = icon_util::get_plugin_bitmap(id);
                    ui.image(&bmp).size(36, 36);
                    let label = if let Some(tag) = badge_tag {
                        format!("{} ({tag})", truncate_chars(name, 5))
                    } else {
                        truncate_chars(name, 7)
                    };
                    ui.text(label)
                        .text_sm()
                        .text_color(label_color)
                        .text_align(Align::Center)
                        .truncate();
                }
                GridAction::DynamicPlugin { name, .. } => {
                    let bmp = icon_util::get_plugin_bitmap("store");
                    ui.image(&bmp).size(36, 36);
                    ui.text(truncate_chars(name, 7))
                        .text_sm()
                        .text_color(label_color)
                        .text_align(Align::Center)
                        .truncate();
                }
                GridAction::OpenStore => {
                    let bmp = icon_util::get_plugin_bitmap("store");
                    ui.image(&bmp).size(36, 36);
                    ui.text("插件应用市场")
                        .text_sm()
                        .text_color(label_color)
                        .text_align(Align::Center)
                        .truncate();
                }
                GridAction::RescanApps => {
                    let bmp = icon_util::get_plugin_bitmap("rescan");
                    ui.image(&bmp).size(36, 36);
                    ui.text("刷新应用")
                        .text_sm()
                        .text_color(label_color)
                        .text_align(Align::Center)
                        .truncate();
                }
            });

        if resp.hovered() {
            ui.set_cursor(CursorIcon::Pointer);
        }
        (resp.clicked(), resp.hovered())
    }

    fn render_home(&mut self, ui: &mut Ui<'_>, grid: &NavGrid, waker: Option<Waker>) {
        // Optional compact utility strip when user clicks the top-right RTools icon
        if self.menu_open {
            ui.row()
                .w_fill()
                .px(16)
                .py(6)
                .gap(8)
                .items_center()
                .bg_surface()
                .children(|ui| {
                    ui.text(format_args!(
                        "RTools · 已自动索引 {} 个系统/本地应用",
                        self.app_index.count()
                    ))
                    .text_sm()
                    .muted();
                    ui.spacer();
                    if ui
                        .button("插件市场")
                        .icon(IconName::Package)
                        .outline()
                        .small()
                        .clicked()
                    {
                        self.menu_open = false;
                        self.mode = ViewMode::Store;
                    }
                    if ui
                        .button(if self.app_index.is_scanning() {
                            "扫描中…"
                        } else {
                            "刷新应用"
                        })
                        .icon(IconName::Refresh)
                        .outline()
                        .small()
                        .clicked()
                    {
                        self.app_index.trigger_rescan(waker.clone());
                        self.show_toast("正在重新扫描系统与已安装应用…");
                    }
                    if ui
                        .button(if self.dark_mode { "浅色" } else { "深色" })
                        .icon(if self.dark_mode {
                            IconName::Sun
                        } else {
                            IconName::Moon
                        })
                        .outline()
                        .small()
                        .clicked()
                    {
                        self.dark_mode = !self.dark_mode;
                    }
                    if ui
                        .button("隐藏")
                        .icon(IconName::Close)
                        .ghost()
                        .small()
                        .clicked()
                    {
                        self.menu_open = false;
                        self.want_hide_window = true;
                    }
                });
            ui.separator();
        }

        let mut clicked_action: Option<GridAction> = None;
        let dark = self.dark_mode;
        let sel_row = self.sel_row;
        let sel_col = self.sel_col;
        let query_empty = self.query.trim().is_empty();

        ui.scroll().fill().children(|ui| {
            ui.column().w_fill().px(14).py(6).gap(10).children(|ui| {
                // Section 1: 搜索结果 / 常用与应用
                if !grid.app_rows.is_empty() {
                    ui.column().w_fill().gap(4).children(|ui| {
                        ui.row().w_fill().px(4).items_center().children(|ui| {
                            ui.text(if query_empty {
                                "常用与应用"
                            } else {
                                "搜索结果"
                            })
                            .text_sm()
                            .font_semibold()
                            .muted();
                            ui.spacer();
                            if grid.total_apps > GRID_COLS * 2 {
                                let label = if self.apps_expanded {
                                    "收起".to_string()
                                } else {
                                    format!("展开 ({})", grid.total_apps)
                                };
                                let btn = ui.button(label).ghost().small().response();
                                if btn.hovered() {
                                    ui.set_cursor(CursorIcon::Pointer);
                                }
                                if btn.clicked() {
                                    self.apps_expanded = !self.apps_expanded;
                                }
                            }
                        });

                        for (r, row_items) in grid.app_rows.iter().enumerate() {
                            ui.row().w_fill().gap(4).children(|ui| {
                                for (c, item) in row_items.iter().enumerate() {
                                    let is_sel = r == sel_row && c == sel_col;
                                    let (clicked, _) = Self::render_grid_tile(ui, item, is_sel, dark);
                                    if clicked {
                                        clicked_action = Some(item.clone());
                                    }
                                }
                            });
                        }
                    });
                }

                // Section 2: 匹配结果 / 插件工具
                if !grid.plugin_rows.is_empty() {
                    ui.column().w_fill().gap(4).children(|ui| {
                        ui.row().w_fill().px(4).items_center().children(|ui| {
                            ui.text(if query_empty {
                                "插件工具"
                            } else {
                                "匹配结果"
                            })
                            .text_sm()
                            .font_semibold()
                            .muted();
                        });

                        let base_r = grid.app_rows.len();
                        for (pr, row_items) in grid.plugin_rows.iter().enumerate() {
                            let r = base_r + pr;
                            ui.row().w_fill().gap(4).children(|ui| {
                                for (c, item) in row_items.iter().enumerate() {
                                    let is_sel = r == sel_row && c == sel_col;
                                    let (clicked, _) = Self::render_grid_tile(ui, item, is_sel, dark);
                                    if clicked {
                                        clicked_action = Some(item.clone());
                                    }
                                }
                            });
                        }
                    });
                }
            });
        });

        if let Some(act) = clicked_action {
            self.execute_grid_action(act, waker);
        }
    }

    fn render_store(&mut self, ui: &mut Ui<'_>) {
        let waker = Some(ui.waker());
        let t = ui.theme();

        ui.column().fill().p(14).gap(10).children(|ui| {
            ui.row().w_fill().items_center().gap(8).children(|ui| {
                ui.text("远程插件应用市场（零服务器免费托管）").font_semibold();
                ui.badge("纯 Rust 动态插件 · 空闲 0 MB").primary();
                ui.spacer();
                if ui.button("打开插件目录").outline().small().clicked() {
                    let dir = launcher_core::plugins_dir();
                    let _ = win_util::shell_open(&dir.to_string_lossy());
                }
                if ui.button("刷新已安装").outline().small().clicked() {
                    self.reload_dynamic_plugins();
                    self.show_toast(format!(
                        "已加载 {} 个外部 Rust 插件",
                        self.dynamic_plugins.len()
                    ));
                }
            });

            ui.row().w_fill().gap(8).items_center().children(|ui| {
                ui.text("插件源:").text_sm().muted().w(52);
                ui.text_input(&mut self.store_settings.registry_url)
                    .placeholder("R2 (pub-xxx.r2.dev) / Pages (*.pages.dev) / GitHub+jsDelivr / Gitee / 本地路径")
                    .small()
                    .w_fill();
                if ui
                    .button(if self.store_loading { "拉取中…" } else { "拉取列表" })
                    .primary()
                    .small()
                    .clicked()
                    && !self.store_loading
                {
                    self.fetch_remote_registry(waker.clone());
                }
            });

            ui.row().w_fill().gap(8).items_center().children(|ui| {
                ui.text("加速前缀:").text_sm().muted().w(52);
                ui.text_input(&mut self.store_settings.mirror_prefix)
                    .placeholder("可选（使用 R2 / Pages / Gitee 留空直连即可）")
                    .small()
                    .w_fill();
                if ui.button("保存源配置").outline().small().clicked() {
                    let _ = launcher_core::save_json("store_settings.json", &self.store_settings);
                    self.show_toast("插件源配置已保存");
                }
            });

            ui.text(&self.store_status).text_sm().muted();
            ui.separator();

            if !self.dynamic_plugins.is_empty() {
                ui.text(format_args!(
                    "已安装的外部 Rust 插件 ({})",
                    self.dynamic_plugins.len()
                ))
                .font_semibold();
                let mut open_dyn: Option<usize> = None;
                let mut remove_id: Option<String> = None;
                for (i, dp) in self.dynamic_plugins.iter().enumerate() {
                    ui.row()
                        .w_fill()
                        .px(10)
                        .py(6)
                        .gap(8)
                        .items_center()
                        .bg_surface()
                        .rounded_md()
                        .children(|ui| {
                            ui.text(&dp.manifest.name).font_semibold();
                            ui.badge(format_args!("v{}", dp.manifest.version));
                            ui.text(&dp.manifest.description).text_sm().muted().w_fill();
                            if ui.button("运行").primary().small().clicked() {
                                open_dyn = Some(i);
                            }
                            if ui.button("卸载").danger().small().clicked() {
                                remove_id = Some(dp.manifest.id.clone());
                            }
                        });
                }
                if let Some(idx) = open_dyn {
                    self.enter_dynamic(idx, "");
                    return;
                }
                if let Some(id) = remove_id {
                    match store::uninstall_plugin(&id) {
                        Ok(()) => {
                            self.reload_dynamic_plugins();
                            self.show_toast(format!("已卸载插件 {id}"));
                        }
                        Err(e) => self.show_toast(e),
                    }
                }
                ui.separator();
            }

            if let Some(ref reg) = self.remote_registry {
                let entries = reg.plugins.clone();
                if entries.is_empty() {
                    ui.text("远程插件源中暂无插件条目").muted();
                } else {
                    let installed_ids: Vec<String> = self
                        .dynamic_plugins
                        .iter()
                        .map(|d| d.manifest.id.clone())
                        .collect();
                    let mut to_install: Option<RemotePluginEntry> = None;
                    let mut to_uninstall: Option<String> = None;

                    ui.list(entries.len()).row_height(56).fill().show(|ui, i| {
                        let e = &entries[i];
                        let is_installed = installed_ids.contains(&e.id);
                        let bg = if i % 2 == 1 {
                            t.background.mix(t.foreground, 0.025)
                        } else {
                            t.background
                        };
                        ui.row()
                            .fill()
                            .px(10)
                            .gap(10)
                            .items_center()
                            .bg(bg)
                            .children(|ui| {
                                ui.column().w_fill().gap(2).children(|ui| {
                                    ui.row().gap(6).items_center().children(|ui| {
                                        ui.text(&e.name).font_semibold();
                                        ui.badge(format_args!("v{}", e.version));
                                        ui.text(format_args!("by {}", e.author)).text_sm().muted();
                                        if e.size_kb > 0 {
                                            ui.text(format_args!("{} KB", e.size_kb))
                                                .text_sm()
                                                .muted();
                                        }
                                    });
                                    ui.text(&e.description).text_sm().muted();
                                });
                                if is_installed {
                                    if ui.button("重新安装").outline().small().clicked() {
                                        to_install = Some(e.clone());
                                    }
                                    if ui.button("卸载").danger().small().clicked() {
                                        to_uninstall = Some(e.id.clone());
                                    }
                                } else if ui.button("下载安装").primary().small().clicked() {
                                    to_install = Some(e.clone());
                                }
                            });
                    });

                    if let Some(entry) = to_install {
                        self.install_remote(entry, waker);
                    }
                    if let Some(id) = to_uninstall {
                        let _ = store::uninstall_plugin(&id);
                        self.reload_dynamic_plugins();
                        self.show_toast(format!("已卸载 {id}"));
                    }
                }
            } else {
                ui.column()
                    .w_fill()
                    .p(12)
                    .gap(6)
                    .bg_surface()
                    .rounded_md()
                    .children(|ui| {
                        ui.text("无需域名的 0 成本免费插件托管方案：").font_semibold();
                        ui.text("1. Cloudflare R2（开启内置 pub-xxx.r2.dev 即可免域名使用，10GB 免费存储 + 零流量费）").text_sm().muted();
                        ui.text("2. Cloudflare Pages（免域名 + 免绑卡，自带 *.pages.dev 链接，无限流量）").text_sm().muted();
                        ui.text("3. GitHub Releases + jsDelivr / Gitee Releases（免域名 + 免绑卡）").text_sm().muted();
                    });
            }
        });
    }

    fn render_dynamic_plugin(&mut self, idx: usize, ui: &mut Ui<'_>) {
        if self.sub_query != self.dynamic_last_query {
            self.run_dynamic_query(idx);
        }

        let t = ui.theme();
        if self.dynamic_items.is_empty() {
            ui.column().fill().p(28).items_center().children(|ui| {
                ui.text("在顶部输入框键入内容以调用此外部 Rust 插件").muted();
            });
            return;
        }

        let items = self.dynamic_items.clone();
        let sel = self.dynamic_selected;
        let mut clicked_idx: Option<usize> = None;

        ui.list(items.len()).row_height(46).fill().show(|ui, i| {
            let item = &items[i];
            let bg = if i == sel {
                t.accent.alpha(0.18)
            } else {
                t.background
            };
            let (_, resp) = ui
                .row()
                .fill()
                .px(14)
                .gap(8)
                .items_center()
                .bg(bg)
                .children_with_response(|ui| {
                    ui.column().w_fill().gap(1).children(|ui| {
                        ui.text(&item.title).font_medium();
                        if !item.subtitle.is_empty() {
                            ui.text(&item.subtitle).text_sm().muted();
                        }
                    });
                    if !item.badge.is_empty() {
                        ui.badge(&item.badge);
                    }
                });
            if resp.hovered() {
                ui.set_cursor(CursorIcon::Pointer);
            }
            if resp.clicked() {
                clicked_idx = Some(i);
            }
        });

        if let Some(ci) = clicked_idx
            && let Some(item) = self.dynamic_items.get(ci).cloned()
            && let Some(p) = self.dynamic_plugins.get(idx)
        {
            match p.execute(&item.id, &item.payload) {
                Ok(resp) => {
                    if let Some(c) = resp.copy_text {
                        ui.copy_text(&c);
                    }
                    if let Some(u) = resp.open_url {
                        let _ = win_util::shell_open(&u);
                    }
                    if let Some(m) = resp.message {
                        self.show_toast(m);
                    }
                    if resp.hide_window {
                        self.want_hide_window = true;
                    }
                }
                Err(e) => self.show_toast(e),
            }
        }
    }

    /// Renders a detached independent plugin window (matching uTools screenshot 1 right side!).
    fn render_detached_window(&mut self, win_idx: usize, ui: &mut Ui<'_>) {
        let dark = self.dark_mode;
        let waker = Some(ui.waker());
        let mut close_me = false;
        let mut toggle_theme_req = false;

        {
            let dw = &mut self.detached_windows[win_idx];
            if let Some((_, until)) = &dw.toast {
                if Instant::now() >= *until {
                    dw.toast = None;
                } else {
                    ui.request_repaint_after(Duration::from_millis(300));
                }
            }

            // Let plugin consume Up/Down/Enter/Tab BEFORE sub-input renders!
            {
                let mut ctx = PluginCtx::new(waker.clone(), dark);
                dw.plugin.pre_input_keys(ui, &mut ctx);
                if let Some(m) = ctx.actions.toast {
                    dw.toast = Some((m, Instant::now() + Duration::from_secs(3)));
                }
                if ctx.actions.close_plugin {
                    close_me = true;
                }
            }

            let meta = dw.plugin.meta();
            let plugin_bmp = icon_util::get_plugin_bitmap(meta.id);
            let t = ui.theme();

            ui.column()
                .fill()
                .bg(t.background)
                .bordered()
                .children(|ui| {
                    // Unified uTools detached top bar (draggable everywhere!)
                    ui.row()
                        .w_fill()
                        .h(48)
                        .px(12)
                        .gap(10)
                        .items_center()
                        .bg(t.surface)
                        .drag_window()
                        .children(|ui| {
                            ui.image(&plugin_bmp).size(26, 26);

                            if meta.uses_sub_input {
                                let prev = dw.sub_query.clone();
                                let input_w = estimate_input_width(&dw.sub_query, 180.0, 420.0);
                                let resp = ui
                                    .text_input(&mut dw.sub_query)
                                    .placeholder(meta.sub_input_placeholder)
                                    .small()
                                    .w(input_w)
                                    .response();
                                handle_input_drag(ui, &resp, &mut dw.input_press_origin);
                                if dw.want_focus {
                                    ui.focus(&resp);
                                    dw.want_focus = false;
                                }
                                if dw.sub_query != prev {
                                    let q = dw.sub_query.clone();
                                    let mut ctx = PluginCtx::new(waker.clone(), dark);
                                    dw.plugin.on_query_change(&q, &mut ctx);
                                    if let Some(m) = ctx.actions.toast {
                                        dw.toast =
                                            Some((m, Instant::now() + Duration::from_secs(3)));
                                    }
                                }
                                let (_, blank_resp) = ui
                                    .row()
                                    .w_fill()
                                    .h_fill()
                                    .drag_window()
                                    .children_with_response(|_| {});
                                if blank_resp.clicked() {
                                    dw.want_focus = true;
                                }
                            } else {
                                ui.text(meta.name).font_semibold();
                                ui.spacer();
                            }

                            let pin_btn = ui
                                .button("")
                                .icon(IconName::Pin)
                                .icon_only()
                                .small()
                                .tooltip(if dw.pinned { "取消置顶" } else { "窗口置顶" });
                            let pin_resp = if dw.pinned {
                                pin_btn.primary().response()
                            } else {
                                pin_btn.ghost().response()
                            };
                            if pin_resp.hovered() {
                                ui.set_cursor(CursorIcon::Pointer);
                            }
                            if pin_resp.clicked() {
                                dw.pinned = !dw.pinned;
                                ui.set_always_on_top(dw.pinned);
                            }

                            let min_resp = ui
                                .button("")
                                .icon(IconName::Minus)
                                .icon_only()
                                .ghost()
                                .small()
                                .tooltip("最小化")
                                .response();
                            if min_resp.hovered() {
                                ui.set_cursor(CursorIcon::Pointer);
                            }
                            if min_resp.clicked() {
                                ui.minimize_window();
                            }

                            let close_resp = ui
                                .button("")
                                .icon(IconName::Close)
                                .icon_only()
                                .ghost()
                                .small()
                                .tooltip("关闭窗口")
                                .response();
                            if close_resp.hovered() {
                                ui.set_cursor(CursorIcon::Pointer);
                            }
                            if close_resp.clicked() {
                                close_me = true;
                            }
                        });

                    ui.separator();

                    let mut ctx = PluginCtx::new(waker, dark);
                    dw.plugin.ui(ui, &mut ctx);
                    if let Some(m) = ctx.actions.toast {
                        dw.toast = Some((m, Instant::now() + Duration::from_secs(3)));
                    }
                    if let Some(sq) = ctx.actions.set_sub_query {
                        dw.sub_query = sq;
                    }
                    if ctx.actions.toggle_theme {
                        toggle_theme_req = true;
                    }
                    if ctx.actions.close_plugin {
                        close_me = true;
                    }

                    if let Some((ref msg, _)) = dw.toast {
                        ui.separator();
                        ui.row().w_fill().px(12).py(5).bg_muted().children(|ui| {
                            ui.text(msg).text_sm();
                        });
                    }
                });
        }

        if toggle_theme_req {
            self.dark_mode = !self.dark_mode;
        }
        if close_me {
            let mut removed = self.detached_windows.remove(win_idx);
            removed.plugin.on_exit();
            ui.close_window();
        }
    }
}

impl App for RToolsApp {
    fn update(&mut self, app: &mut AppControl<'_>) {
        self.init_desktop_integrations(app);
        self.app_index.poll_auto_refresh(Some(app.waker()));

        let open_windows = app.windows().to_vec();
        let mut i = 0;
        while i < self.detached_windows.len() {
            if !open_windows.contains(&self.detached_windows[i].window) {
                let mut removed = self.detached_windows.remove(i);
                removed.plugin.on_exit();
            } else {
                let mut ctx = PluginCtx::new(Some(app.waker()), self.dark_mode);
                self.detached_windows[i].plugin.poll(&mut ctx);
                if let Some(m) = ctx.actions.toast {
                    self.detached_windows[i].toast =
                        Some((m, Instant::now() + Duration::from_secs(3)));
                }
                i += 1;
            }
        }

        let mut show_and_focus = false;
        if let Some(ref inst) = self.instance {
            for _ in inst.activations() {
                show_and_focus = true;
            }
        }

        let mut toggle_window = false;
        if let Some(ref gs) = self.shortcuts {
            for evt in gs.events() {
                if matches!(evt, HotkeyEvent::Pressed(_)) {
                    toggle_window = true;
                }
            }
        }

        let mut tray_actions: Vec<String> = Vec::new();
        if let Some(ref tray) = self.tray {
            for evt in tray.events() {
                match evt {
                    TrayEvent::Clicked => toggle_window = true,
                    TrayEvent::Menu(id) => tray_actions.push(id),
                    _ => {}
                }
            }
        }

        for act in tray_actions {
            match act.as_str() {
                "toggle" => toggle_window = true,
                "store" => {
                    self.leave_current_plugin();
                    self.mode = ViewMode::Store;
                    show_and_focus = true;
                }
                "rescan" => {
                    self.app_index.trigger_rescan(Some(app.waker()));
                    self.show_toast("正在重新扫描系统与已安装应用…");
                }
                "theme" => {
                    self.dark_mode = !self.dark_mode;
                }
                "quit" => {
                    self.leave_current_plugin();
                    for dw in &mut self.detached_windows {
                        dw.plugin.on_exit();
                    }
                    app.quit();
                    return;
                }
                _ => {}
            }
        }

        if self.want_hide_window {
            self.want_hide_window = false;
            app.hide_window(Window::MAIN);
        } else if show_and_focus {
            app.show_window(Window::MAIN);
            app.focus_window(Window::MAIN);
            self.want_focus_input = true;
        } else if toggle_window {
            if app.is_window_visible(Window::MAIN) && !app.is_window_minimized(Window::MAIN) {
                self.leave_current_plugin();
                app.hide_window(Window::MAIN);
            } else {
                app.show_window(Window::MAIN);
                app.focus_window(Window::MAIN);
                self.want_focus_input = true;
            }
        }

        while let Ok(evt) = self.store_rx.try_recv() {
            self.store_loading = false;
            match evt {
                StoreBgEvent::RegistryLoaded(Ok(reg)) => {
                    let count = reg.plugins.len();
                    self.store_status = format!("✓ 已拉取远程插件列表，共 {count} 个可用插件");
                    self.remote_registry = Some(reg);
                }
                StoreBgEvent::RegistryLoaded(Err(e)) => {
                    self.store_status = format!("✗ {e}");
                }
                StoreBgEvent::PluginInstalled(Ok(dp)) => {
                    let name = dp.manifest.name.clone();
                    self.reload_dynamic_plugins();
                    self.store_status = format!("✓ 插件 {name} 安装完成，可直接搜索关键词使用");
                    self.show_toast(self.store_status.clone());
                }
                StoreBgEvent::PluginInstalled(Err(e)) => {
                    self.store_status = format!("✗ {e}");
                    self.show_toast(e);
                }
            }
        }

        if let ViewMode::BuiltinPlugin(idx) = self.mode
            && idx < self.plugins.len()
        {
            let mut ctx = PluginCtx::new(Some(app.waker()), self.dark_mode);
            self.plugins[idx].poll(&mut ctx);
            self.apply_host_actions(ctx);
        }
    }

    fn ui(&mut self, ui: &mut Ui<'_>) {
        ui.set_appearance(if self.dark_mode {
            Appearance::Dark
        } else {
            Appearance::Light
        });

        let cur_win = ui.window();
        if let Some(pos) = self.detached_windows.iter().position(|d| d.window == cur_win) {
            self.render_detached_window(pos, ui);
            return;
        }

        if let Some((_, until)) = &self.toast {
            if Instant::now() >= *until {
                self.toast = None;
            } else {
                ui.request_repaint_after(Duration::from_millis(300));
            }
        }

        let waker = Some(ui.waker());

        // Ctrl+D inside a built-in plugin -> Detach into independent window & hide original window
        if let ViewMode::BuiltinPlugin(idx) = self.mode
            && ui.shortcut_pressed(Shortcut::command('d'))
        {
            self.detach_builtin(idx, ui);
            return;
        }

        // Esc key behavior
        if ui.take_key(Key::Escape) {
            match self.mode {
                ViewMode::Home => {
                    if self.menu_open {
                        self.menu_open = false;
                    } else if !self.query.is_empty() {
                        self.query.clear();
                        self.sel_row = 0;
                        self.sel_col = 0;
                        self.apps_expanded = false;
                    } else {
                        self.want_hide_window = true;
                    }
                }
                _ => {
                    self.leave_current_plugin();
                    self.want_focus_input = true;
                }
            }
        }

        // -------------------------------------------------------------------
        // CRITICAL uTools/ZTools UX: Consume Arrow Keys & Enter BEFORE text_input
        // so Up/Down/Left/Right ALWAYS navigate results below instead of moving text cursor!
        // -------------------------------------------------------------------
        let home_grid = if matches!(self.mode, ViewMode::Home) {
            let grid = self.build_nav_grid();
            grid.clamp(&mut self.sel_row, &mut self.sel_col);
            if grid.total_rows() > 0 {
                if ui.take_key(Key::Right) {
                    grid.move_right(&mut self.sel_row, &mut self.sel_col);
                }
                if ui.take_key(Key::Left) {
                    grid.move_left(&mut self.sel_row, &mut self.sel_col);
                }
                if ui.take_key(Key::Down) {
                    grid.move_down(&mut self.sel_row, &mut self.sel_col);
                }
                if ui.take_key(Key::Up) {
                    grid.move_up(&mut self.sel_row, &mut self.sel_col);
                }
                if ui.take_key(Key::Enter)
                    && let Some(chosen) = grid.get(self.sel_row, self.sel_col).cloned()
                {
                    self.execute_grid_action(chosen, waker.clone());
                    return;
                }
            }
            Some(grid)
        } else {
            None
        };

        // Also allow active plugin (like Pulse Search) to consume Up/Down/Enter/Tab before sub-input!
        if let ViewMode::BuiltinPlugin(idx) = self.mode
            && idx < self.plugins.len()
        {
            let mut ctx = PluginCtx::new(waker.clone(), self.dark_mode);
            self.plugins[idx].pre_input_keys(ui, &mut ctx);
            self.apply_host_actions(ctx);
        } else if let ViewMode::DynamicPlugin(idx) = self.mode
            && !self.dynamic_items.is_empty()
        {
            if ui.take_key(Key::Down) {
                self.dynamic_selected = (self.dynamic_selected + 1).min(self.dynamic_items.len() - 1);
            }
            if ui.take_key(Key::Up) {
                self.dynamic_selected = self.dynamic_selected.saturating_sub(1);
            }
            if ui.take_key(Key::Enter)
                && let Some(item) = self.dynamic_items.get(self.dynamic_selected).cloned()
                && let Some(p) = self.dynamic_plugins.get(idx)
            {
                match p.execute(&item.id, &item.payload) {
                    Ok(resp) => {
                        if let Some(c) = resp.copy_text {
                            ui.copy_text(&c);
                        }
                        if let Some(u) = resp.open_url {
                            let _ = win_util::shell_open(&u);
                        }
                        if let Some(m) = resp.message {
                            self.show_toast(m);
                        }
                        if resp.hide_window {
                            self.want_hide_window = true;
                        }
                    }
                    Err(e) => self.show_toast(e),
                }
            }
        }

        // Dynamic uTools/ZTools window height adjustment
        self.sync_main_window_height(ui, home_grid.as_ref());

        let t = ui.theme();
        let mut detach_req: Option<usize> = None;

        ui.column()
            .fill()
            .bg(t.background)
            .bordered()
            .children(|ui| {
                // Top uTools-style frameless draggable command bar
                ui.row()
                    .w_fill()
                    .h(56)
                    .px(16)
                    .gap(8)
                    .items_center()
                    .bg(if matches!(self.mode, ViewMode::Home) {
                        t.background
                    } else {
                        t.surface
                    })
                    .drag_window()
                    .children(|ui| match self.mode {
                        ViewMode::Home => {
                            let prev_q = self.query.clone();
                            // Dynamic width input like ZTools/uTools so empty right area is natively draggable!
                            let input_w = estimate_input_width(&self.query, 130.0, 660.0);
                            let resp = ui
                                .text_input(&mut self.query)
                                .placeholder("Hi, RTools")
                                .large()
                                .unframed()
                                .w(input_w)
                                .response();
                            // Also support dragging directly while cursor is inside the input box!
                            handle_input_drag(ui, &resp, &mut self.input_press_origin);

                            if self.want_focus_input {
                                ui.focus(&resp);
                                self.want_focus_input = false;
                            }
                            if self.query != prev_q {
                                self.sel_row = 0;
                                self.sel_col = 0;
                                self.apps_expanded = false;
                            }

                            // Remaining empty width of search bar: drag moves whole window, click refocuses input!
                            let (_, blank_resp) = ui
                                .row()
                                .w_fill()
                                .h_fill()
                                .drag_window()
                                .children_with_response(|_| {});
                            if blank_resp.clicked() {
                                self.want_focus_input = true;
                            }

                            // Clean transparent RTools brand icon button with pointer cursor on hover!
                            let (_, logo_resp) = ui
                                .row()
                                .size(34, 34)
                                .rounded_full()
                                .items_center()
                                .justify_center()
                                .hover(|s| s.bg(t.muted))
                                .children_with_response(|ui| {
                                    ui.image(&self.logo_bitmap).size(26, 26);
                                });
                            if logo_resp.hovered() {
                                ui.set_cursor(CursorIcon::Pointer);
                            }
                            if logo_resp.clicked() {
                                self.menu_open = !self.menu_open;
                            }
                        }
                        ViewMode::BuiltinPlugin(idx) => {
                            let meta = self.plugins[idx].meta();
                            let plugin_bmp = icon_util::get_plugin_bitmap(meta.id);

                            let back_resp = ui
                                .button("")
                                .icon(IconName::ArrowLeft)
                                .icon_only()
                                .ghost()
                                .small()
                                .tooltip("返回首页 (Esc)")
                                .response();
                            if back_resp.hovered() {
                                ui.set_cursor(CursorIcon::Pointer);
                            }
                            if back_resp.clicked() {
                                self.leave_current_plugin();
                                self.want_focus_input = true;
                                return;
                            }

                            ui.image(&plugin_bmp).size(26, 26);

                            if meta.uses_sub_input {
                                let prev = self.sub_query.clone();
                                let input_w = estimate_input_width(&self.sub_query, 200.0, 400.0);
                                let resp = ui
                                    .text_input(&mut self.sub_query)
                                    .placeholder(meta.sub_input_placeholder)
                                    .small()
                                    .w(input_w)
                                    .response();
                                handle_input_drag(ui, &resp, &mut self.input_press_origin);
                                if self.want_focus_input {
                                    ui.focus(&resp);
                                    self.want_focus_input = false;
                                }
                                if self.sub_query != prev {
                                    let q = self.sub_query.clone();
                                    let mut ctx = PluginCtx::new(waker.clone(), self.dark_mode);
                                    self.plugins[idx].on_query_change(&q, &mut ctx);
                                    self.apply_host_actions(ctx);
                                }
                                let (_, blank_resp) = ui
                                    .row()
                                    .w_fill()
                                    .h_fill()
                                    .drag_window()
                                    .children_with_response(|_| {});
                                if blank_resp.clicked() {
                                    self.want_focus_input = true;
                                }
                            } else {
                                if ui.badge(meta.name).primary().closable().closed() {
                                    self.leave_current_plugin();
                                    self.want_focus_input = true;
                                    return;
                                }
                                ui.spacer();
                            }

                            // Detach plugin into independent floating window & hide main window (Ctrl+D)
                            let det_resp = ui
                                .button("")
                                .icon(IconName::ExternalLink)
                                .icon_only()
                                .ghost()
                                .small()
                                .tooltip("分离为独立窗口 (Ctrl+D)")
                                .response();
                            if det_resp.hovered() {
                                ui.set_cursor(CursorIcon::Pointer);
                            }
                            if det_resp.clicked() {
                                detach_req = Some(idx);
                            }

                            let pin_btn = ui
                                .button("")
                                .icon(IconName::Pin)
                                .icon_only()
                                .small()
                                .tooltip(if self.main_pinned { "取消置顶" } else { "窗口置顶" });
                            let pin_resp = if self.main_pinned {
                                pin_btn.primary().response()
                            } else {
                                pin_btn.ghost().response()
                            };
                            if pin_resp.hovered() {
                                ui.set_cursor(CursorIcon::Pointer);
                            }
                            if pin_resp.clicked() {
                                self.main_pinned = !self.main_pinned;
                                ui.set_always_on_top(self.main_pinned);
                            }

                            let min_resp = ui
                                .button("")
                                .icon(IconName::Minus)
                                .icon_only()
                                .ghost()
                                .small()
                                .tooltip("最小化")
                                .response();
                            if min_resp.hovered() {
                                ui.set_cursor(CursorIcon::Pointer);
                            }
                            if min_resp.clicked() {
                                ui.minimize_window();
                            }

                            let close_resp = ui
                                .button("")
                                .icon(IconName::Close)
                                .icon_only()
                                .ghost()
                                .small()
                                .tooltip("退出插件 (Esc)")
                                .response();
                            if close_resp.hovered() {
                                ui.set_cursor(CursorIcon::Pointer);
                            }
                            if close_resp.clicked() {
                                self.leave_current_plugin();
                                self.want_focus_input = true;
                            }
                        }
                        ViewMode::DynamicPlugin(idx) => {
                            let name = self.dynamic_plugins[idx].manifest.name.clone();
                            let back_resp = ui
                                .button("")
                                .icon(IconName::ArrowLeft)
                                .icon_only()
                                .ghost()
                                .small()
                                .response();
                            if back_resp.hovered() {
                                ui.set_cursor(CursorIcon::Pointer);
                            }
                            if back_resp.clicked() {
                                self.leave_current_plugin();
                                self.want_focus_input = true;
                                return;
                            }
                            if ui.badge(&name).primary().closable().closed() {
                                self.leave_current_plugin();
                                self.want_focus_input = true;
                                return;
                            }
                            let resp = ui
                                .text_input(&mut self.sub_query)
                                .placeholder("输入关键词调用外部 Rust 插件…")
                                .small()
                                .w_fill()
                                .response();
                            handle_input_drag(ui, &resp, &mut self.input_press_origin);
                            if self.want_focus_input {
                                ui.focus(&resp);
                                self.want_focus_input = false;
                            }
                            let close_resp = ui
                                .button("")
                                .icon(IconName::Close)
                                .icon_only()
                                .ghost()
                                .small()
                                .response();
                            if close_resp.hovered() {
                                ui.set_cursor(CursorIcon::Pointer);
                            }
                            if close_resp.clicked() {
                                self.leave_current_plugin();
                                self.want_focus_input = true;
                            }
                        }
                        ViewMode::Store => {
                            let back_resp = ui
                                .button("")
                                .icon(IconName::ArrowLeft)
                                .icon_only()
                                .ghost()
                                .small()
                                .response();
                            if back_resp.hovered() {
                                ui.set_cursor(CursorIcon::Pointer);
                            }
                            if back_resp.clicked() {
                                self.mode = ViewMode::Home;
                                self.want_focus_input = true;
                                return;
                            }
                            let store_bmp = icon_util::get_plugin_bitmap("store");
                            ui.image(&store_bmp).size(26, 26);
                            ui.text("RTools 插件应用市场").font_semibold();
                            ui.spacer();
                            let close_resp = ui
                                .button("")
                                .icon(IconName::Close)
                                .icon_only()
                                .ghost()
                                .small()
                                .response();
                            if close_resp.hovered() {
                                ui.set_cursor(CursorIcon::Pointer);
                            }
                            if close_resp.clicked() {
                                self.mode = ViewMode::Home;
                                self.want_focus_input = true;
                            }
                        }
                    });

                if !matches!(self.mode, ViewMode::Home) {
                    ui.separator();
                }

                // Body
                match self.mode {
                    ViewMode::Home => {
                        if let Some(ref grid) = home_grid {
                            self.render_home(ui, grid, waker);
                        }
                    }
                    ViewMode::BuiltinPlugin(idx) => {
                        if idx < self.plugins.len() {
                            let mut ctx = PluginCtx::new(waker, self.dark_mode);
                            self.plugins[idx].ui(ui, &mut ctx);
                            self.apply_host_actions(ctx);
                        }
                    }
                    ViewMode::DynamicPlugin(idx) => {
                        self.render_dynamic_plugin(idx, ui);
                    }
                    ViewMode::Store => {
                        self.render_store(ui);
                    }
                }

                if let Some((ref msg, _)) = self.toast {
                    ui.separator();
                    ui.row()
                        .w_fill()
                        .px(14)
                        .py(6)
                        .bg_muted()
                        .items_center()
                        .children(|ui| {
                            ui.text(msg).text_sm().font_medium();
                        });
                }
            });

        if let Some(idx) = detach_req {
            self.detach_builtin(idx, ui);
        }
    }
}

/// Allows dragging the entire window even when the mouse starts inside a focused `text_input`.
fn handle_input_drag(
    ui: &mut Ui<'_>,
    resp: &cpui::Response,
    press_origin: &mut Option<(f32, f32)>,
) {
    if resp.pressed() {
        if let Some(pos) = ui.pointer() {
            match *press_origin {
                None => *press_origin = Some(pos),
                Some((ox, oy)) => {
                    let dx = pos.0 - ox;
                    let dy = pos.1 - oy;
                    if dx * dx + dy * dy >= 16.0 {
                        *press_origin = None;
                        ui.drag_window();
                    }
                }
            }
        }
    } else {
        *press_origin = None;
    }
}

/// Estimates pixel width for dynamic search input sizing (like ZTools `measureRef`).
fn estimate_input_width(text: &str, min_w: f32, max_w: f32) -> f32 {
    if text.is_empty() {
        return min_w;
    }
    let mut px = 42.0f32;
    for ch in text.chars() {
        if ch.is_ascii() {
            px += 11.5;
        } else {
            px += 21.0;
        }
    }
    px.clamp(min_w, max_w)
}

/// Resolves the REAL native Windows icon for any Start Menu, UWP/Store, or System app.
fn resolve_app_bitmap(entry: &AppEntry) -> Option<Bitmap> {
    match &entry.target {
        LaunchTarget::ShellPath(p) => icon_util::get_path_icon(p),
        LaunchTarget::UwpAppId(app_id) => icon_util::get_uwp_app_icon(app_id),
        LaunchTarget::Command { exe, .. } => icon_util::get_system_app_icon(exe),
        LaunchTarget::Uri(uri) => icon_util::get_system_app_icon(uri),
    }
}

fn create_all_builtin_plugins() -> Vec<Box<dyn BuiltinPlugin>> {
    vec![
        Box::new(PulseSearchPlugin::new()),
        Box::new(RemoteDesktopPlugin::new()),
        Box::new(JsonEditorPlugin::new()),
        Box::new(ScreenRecorderPlugin::new()),
        Box::new(HostsPlugin::new()),
        Box::new(KillProcessPlugin::new()),
    ]
}

fn create_builtin_plugin_by_id(id: &str) -> Option<Box<dyn BuiltinPlugin>> {
    match id {
        "pulse-search" => Some(Box::new(PulseSearchPlugin::new())),
        "remote-desktop" => Some(Box::new(RemoteDesktopPlugin::new())),
        "json-editor" => Some(Box::new(JsonEditorPlugin::new())),
        "screen-recorder" => Some(Box::new(ScreenRecorderPlugin::new())),
        "hosts-switcher" => Some(Box::new(HostsPlugin::new())),
        "kill-process" => Some(Box::new(KillProcessPlugin::new())),
        _ => None,
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

fn build_dynamic_tokens(plugins: &[InstalledDynamicPlugin]) -> Vec<SearchTokens> {
    plugins
        .iter()
        .map(|p| SearchTokens::new(&p.manifest.name, &p.manifest.keywords))
        .collect()
}

use cpui::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use cpui::{
    Align, App, AppControl, Bitmap, Color, CursorIcon, IconName, Key, Options, Shortcut, Ui, Waker,
    Window,
};
use cpui_desktop::{
    Event as HotkeyEvent, GlobalShortcuts, SingleInstance, Tray, TrayEvent, TrayItem, TrayMenu,
};
use launcher_core::app_scanner::{AppEntry, AppIndex};
use launcher_core::fuzzy::SearchTokens;
use launcher_core::icon_util;
use launcher_core::plugin::{
    BuiltinPlugin, ContentMatcher, DynamicQueryItem, InstalledDynamicPlugin, PluginCtx,
};
use launcher_core::settings::{
    AccentPreset, AppSettings, AppearanceMode, HotkeyPreset, ShowAnimationMode, WindowPlaceMode,
};
use launcher_core::store::{self, RemotePluginEntry, RemoteRegistry, StoreSettings};
use launcher_core::win_util;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use crate::settings_ui::SettingsViewState;
use crate::{rtools_dark_theme, rtools_light_theme, to_cpui_appearance};

use plugin_hosts::HostsPlugin;
use plugin_json_editor::JsonEditorPlugin;
use plugin_kill_process::KillProcessPlugin;
use plugin_pulse_search::PulseSearchPlugin;
use plugin_remote_desktop::RemoteDesktopPlugin;
use plugin_screen_recorder::ScreenRecorderPlugin;

const WINDOW_WIDTH: f32 = 820.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    Home,
    BuiltinPlugin(usize),
    DynamicPlugin(usize),
    Store,
    Settings,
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
    OpenSettings,
    RescanApps,
}

/// 2D navigation rows matching uTools grid navigation.
#[derive(Clone, Default)]
struct NavGrid {
    primary_rows: Vec<Vec<GridAction>>,
    secondary_rows: Vec<Vec<GridAction>>,
    total_primary: usize,
}

impl NavGrid {
    fn total_rows(&self) -> usize {
        self.primary_rows.len() + self.secondary_rows.len()
    }

    fn row_at(&self, r: usize) -> Option<&[GridAction]> {
        if r < self.primary_rows.len() {
            Some(&self.primary_rows[r])
        } else {
            self.secondary_rows
                .get(r - self.primary_rows.len())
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

#[derive(PartialEq, Eq, Default)]
struct GridCacheKey {
    query: String,
    expanded: bool,
    app_version: u64,
    dynamic_version: u64,
    grid_cols: usize,
    disabled_sig: Vec<String>,
}

struct DetachedPluginWindow {
    window: Window,
    hwnd_configured: bool,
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
    BatchUpdated { updated: usize, failed: Vec<String> },
}

pub struct RToolsApp {
    instance: Option<SingleInstance>,
    hotkey_hook: Option<win_util::GlobalHotkeyHook>,
    shortcuts: Option<GlobalShortcuts>,
    registered_hotkey: HotkeyPreset,
    last_hotkey_at: Option<Instant>,
    tray: Option<Tray>,
    desktop_initialized: bool,
    logo_bitmap: Bitmap,

    // Persistent user settings & Settings UI state
    settings: AppSettings,
    settings_view: SettingsViewState,
    applied_accent: AccentPreset,
    applied_appearance: AppearanceMode,

    // Native HWND & silky show/hide state
    main_hwnd: Option<isize>,
    main_pinned: bool,
    last_window_height: f32,
    input_press_origin: Option<(f32, f32)>,
    hidden_at: Option<Instant>,
    hidden_by_blur_at: Option<Instant>,
    shown_at: Option<Instant>,
    fade_in_start: Option<Instant>,
    pending_reposition: bool,
    pending_force_focus: bool,
    was_window_focused: bool,

    // Core search & cached NavGrid
    app_index: AppIndex,
    query: String,
    sub_query: String,
    sel_row: usize,
    sel_col: usize,
    apps_expanded: bool,
    grid_cache_key: GridCacheKey,
    grid_cache: NavGrid,
    grid_cache_valid: bool,

    // Precomputed static action search tokens (zero per-frame allocation!)
    store_tokens: SearchTokens,
    settings_tokens: SearchTokens,
    rescan_tokens: SearchTokens,

    // Built-in & external dynamic plugins
    plugins: Vec<Box<dyn BuiltinPlugin>>,
    plugin_tokens: Vec<SearchTokens>,
    dynamic_plugins: Vec<InstalledDynamicPlugin>,
    dynamic_tokens: Vec<SearchTokens>,
    dynamic_version: u64,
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
    store_auto_fetched: bool,
    store_loading: bool,
    store_status: String,
    store_tx: Sender<StoreBgEvent>,
    store_rx: Receiver<StoreBgEvent>,

    // Main window toast & pending focus/hide
    toast: Option<(String, Instant)>,
    want_hide_window: bool,
    want_focus_input: bool,
    want_hotkey_reload: bool,
}

impl RToolsApp {
    pub fn new(instance: Option<SingleInstance>, mut settings: AppSettings) -> Self {
        // Sync auto_start flag with actual Windows Registry state on boot
        settings.auto_start = win_util::is_auto_start_enabled();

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
        let mut store_settings: StoreSettings = launcher_core::load_json("store_settings.json");
        if store_settings.registry_url.trim().is_empty()
            || store_settings.registry_url.contains("YOUR_GITHUB_USER")
            || store_settings.registry_url
                == "https://raw.githubusercontent.com/kevinh458/rtools-plugins/main/registry.json"
        {
            store_settings.registry_url = store::DEFAULT_REGISTRY_URL.to_string();
            let _ = launcher_core::save_json("store_settings.json", &store_settings);
        }
        let (store_tx, store_rx) = mpsc::channel();

        let store_tokens = SearchTokens::new(
            "插件应用市场",
            &[
                "store".into(),
                "market".into(),
                "plugin".into(),
                "插件".into(),
                "插件市场".into(),
                "下载".into(),
                "市场".into(),
            ],
        );
        let settings_tokens = SearchTokens::new(
            "偏好设置",
            &[
                "settings".into(),
                "config".into(),
                "preference".into(),
                "设置".into(),
                "偏好设置".into(),
                "云同步".into(),
                "快捷键".into(),
                "主题".into(),
            ],
        );
        let rescan_tokens = SearchTokens::new(
            "刷新应用索引",
            &[
                "refresh".into(),
                "rescan".into(),
                "扫描".into(),
                "刷新应用".into(),
            ],
        );

        let app_index = AppIndex::new(settings.custom_scan_dirs.clone());
        let registered_hotkey = settings.hotkey;
        let applied_accent = settings.accent;
        let applied_appearance = settings.appearance;

        Self {
            instance,
            hotkey_hook: None,
            shortcuts: None,
            registered_hotkey,
            last_hotkey_at: None,
            tray: None,
            desktop_initialized: false,
            logo_bitmap: icon_util::generate_rtools_bitmap(48),
            settings,
            settings_view: SettingsViewState::new(),
            applied_accent,
            applied_appearance,
            main_hwnd: None,
            main_pinned: false,
            last_window_height: 460.0,
            input_press_origin: None,
            hidden_at: None,
            hidden_by_blur_at: None,
            shown_at: Some(Instant::now()),
            fade_in_start: None,
            pending_reposition: false,
            pending_force_focus: true,
            was_window_focused: false,
            app_index,
            query: String::new(),
            sub_query: String::new(),
            sel_row: 0,
            sel_col: 0,
            apps_expanded: false,
            grid_cache_key: GridCacheKey::default(),
            grid_cache: NavGrid::default(),
            grid_cache_valid: false,
            store_tokens,
            settings_tokens,
            rescan_tokens,
            plugins,
            plugin_tokens,
            dynamic_plugins,
            dynamic_tokens,
            dynamic_version: 1,
            dynamic_items: Vec::new(),
            dynamic_selected: 0,
            dynamic_last_query: String::new(),
            detached_windows: Vec::new(),
            next_detached_id: 1,
            mode: ViewMode::Home,
            store_settings,
            remote_registry: None,
            store_auto_fetched: false,
            store_loading: false,
            store_status: "支持 GitHub Releases（直连超时自动尝试加速镜像）/ Cloudflare Pages / R2 插件源".to_string(),
            store_tx,
            store_rx,
            toast: None,
            want_hide_window: false,
            want_focus_input: true,
            want_hotkey_reload: false,
        }
    }

    fn is_dark_effective(&self) -> bool {
        match self.settings.appearance {
            AppearanceMode::Dark => true,
            AppearanceMode::Light => false,
            AppearanceMode::System => true,
        }
    }

    fn show_toast(&mut self, msg: impl Into<String>) {
        self.toast = Some((msg.into(), Instant::now() + Duration::from_secs(3)));
    }

    fn invalidate_grid(&mut self) {
        self.grid_cache_valid = false;
    }

    fn register_global_hotkey(&mut self, waker: Waker) {
        let (vk, alt, ctrl, shift) = self.settings.hotkey.to_win32_vk_mods();
        if let Some(ref hook) = self.hotkey_hook {
            hook.update_hotkey(vk, alt, ctrl, shift);
        } else {
            self.hotkey_hook =
                win_util::GlobalHotkeyHook::start(vk, alt, ctrl, shift, waker.clone());
        }

        // Keep Win32 RegisterHotKey as UIPI fallback when an elevated (Admin) window is focused.
        self.shortcuts = None;
        if let Ok(gs) = GlobalShortcuts::new("io.rtools.launcher") {
            let sc = self.settings.hotkey.to_shortcut();
            if let Err(err) = gs.register(sc, "显示/隐藏 RTools 启动器")
                && self.hotkey_hook.is_none()
            {
                self.show_toast(format!(
                    "全局快捷键 {} 注册失败（可能已被其他程序占用）: {err}",
                    self.settings.hotkey.label()
                ));
            }
            gs.wake_with(waker);
            self.shortcuts = Some(gs);
        }
        self.registered_hotkey = self.settings.hotkey;
    }

    fn enter_builtin(&mut self, idx: usize, initial_query: &str, waker: Option<Waker>) {
        self.leave_current_plugin();
        if idx < self.plugins.len() {
            let meta = self.plugins[idx].meta();
            self.app_index.record_launch(&format!("plugin:{}", meta.id));
            self.mode = ViewMode::BuiltinPlugin(idx);
            self.sub_query = initial_query.to_string();
            let mut ctx = PluginCtx::for_plugin(meta.id, waker, self.is_dark_effective());
            self.plugins[idx].on_enter(initial_query, &mut ctx);
            self.apply_host_actions(ctx);
            self.want_focus_input = true;
        }
    }

    /// Detaches the active plugin into its own independent floating window AND hides the main launcher window.
    fn detach_builtin(&mut self, idx: usize, ui: &mut Ui<'_>) {
        if idx >= self.plugins.len() {
            return;
        }
        let meta = self.plugins[idx].meta();
        let initial_q = self.sub_query.clone();
        let current_pos = ui.window_position();

        self.leave_current_plugin();
        self.query.clear();
        self.sel_row = 0;
        self.sel_col = 0;
        self.invalidate_grid();
        self.want_hide_window = true;

        let Some(mut plugin) = create_builtin_plugin_by_id(meta.id) else {
            return;
        };
        let mut ctx = PluginCtx::for_plugin(meta.id, Some(ui.waker()), self.is_dark_effective());
        plugin.on_enter(&initial_q, &mut ctx);

        let win_id = self.next_detached_id;
        self.next_detached_id += 1;
        let window = Window::named(("rtools-detached", win_id));

        let mut opts = Options::new(format!("{} - RTools", meta.name))
            .size(860, 590)
            .min_size(640, 420)
            .decorations(false)
            .icon(icon_util::get_plugin_bitmap(meta.id));
        if let Some((x, y)) = current_pos {
            opts = opts.position(x, y);
        }
        ui.open_window(window, opts);

        self.detached_windows.push(DetachedPluginWindow {
            window,
            hwnd_configured: false,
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
            let pid = self.dynamic_plugins[idx].manifest.id.clone();
            self.app_index.record_launch(&format!("dyn:{pid}"));
            self.mode = ViewMode::DynamicPlugin(idx);
            self.sub_query = initial_query.to_string();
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
        self.query.clear();
        self.sel_row = 0;
        self.sel_col = 0;
        self.apps_expanded = false;
        self.invalidate_grid();
    }

    fn apply_host_actions(&mut self, ctx: PluginCtx) {
        if let Some(msg) = ctx.actions.toast {
            self.show_toast(msg);
        }
        if let Some(sq) = ctx.actions.set_sub_query {
            self.sub_query = sq;
        }
        if ctx.actions.toggle_theme {
            self.settings.appearance = match self.settings.appearance {
                AppearanceMode::Light => AppearanceMode::Dark,
                _ => AppearanceMode::Light,
            };
            let _ = self.settings.save();
        }
        if ctx.actions.open_settings {
            self.leave_current_plugin();
            self.mode = ViewMode::Settings;
        }
        if ctx.actions.close_plugin {
            self.leave_current_plugin();
            self.want_focus_input = true;
        }
        if ctx.actions.hide_window {
            // Mirrors utools.hideMainWindow(): hide main window immediately without destroying
            // the active plugin state (auto-reset timeout handles returning to Home later).
            self.want_hide_window = true;
        }
    }

    fn init_desktop_integrations(&mut self, app: &mut AppControl<'_>) {
        if self.desktop_initialized {
            return;
        }
        self.desktop_initialized = true;
        self.register_global_hotkey(app.waker());

        let icon = icon_util::generate_rtools_bitmap(32);
        if let Ok(tray) = Tray::new("io.rtools.launcher", &icon) {
            let menu = TrayMenu::new()
                .item(TrayItem::new("toggle", "显示 / 隐藏 RTools"))
                .item(TrayItem::new("settings", "偏好设置与云同步…"))
                .item(TrayItem::new("store", "插件应用市场"))
                .item(TrayItem::new("rescan", "刷新系统应用索引"))
                .separator()
                .item(TrayItem::new("theme", "切换深色 / 浅色外观"))
                .separator()
                .item(TrayItem::new("quit", "退出 RTools"));
            tray.set_tooltip("RTools · 轻量极速桌面启动器");
            tray.set_menu(&menu);
            tray.wake_with(app.waker());
            self.tray = Some(tray);
        }

        if let Some(ref inst) = self.instance {
            inst.wake_with(app.waker());
        }

        // Non-blocking background check for newer RTools releases on GitHub
        self.settings_view.trigger_update_check(Some(app.waker()));
    }

    fn is_current_plugin_busy(&self) -> bool {
        matches!(self.mode, ViewMode::BuiltinPlugin(idx) if idx < self.plugins.len() && self.plugins[idx].is_busy())
    }

    fn prepare_show_main(&mut self, app: &mut AppControl<'_>) {
        // uTools-style auto-reset: if hidden longer than configured delay, clear search query
        // and auto-return to the main search box (unless active plugin has an ongoing task).
        if let Some(hidden_at) = self.hidden_at.take() {
            let delay = self.settings.clear_query_delay_secs;
            if delay != u32::MAX && hidden_at.elapsed().as_secs() >= delay as u64 {
                if !matches!(self.mode, ViewMode::Home) && !self.is_current_plugin_busy() {
                    self.leave_current_plugin();
                } else {
                    self.query.clear();
                    self.sel_row = 0;
                    self.sel_col = 0;
                    self.apps_expanded = false;
                    self.invalidate_grid();
                }
            }
        }

        if self.settings.show_animation == ShowAnimationMode::SmoothFade {
            if let Some(hwnd) = self.main_hwnd {
                win_util::set_window_alpha(hwnd, 96, false);
            }
            self.fade_in_start = Some(Instant::now());
        } else {
            self.fade_in_start = None;
        }

        self.ensure_nav_grid();
        self.want_hide_window = false;
        self.hidden_by_blur_at = None;
        self.was_window_focused = false;
        self.shown_at = Some(Instant::now());
        self.pending_reposition = true;
        self.pending_force_focus = true;
        // NOTE: Do NOT call `app.focus_window(Window::MAIN)` here!
        // winit's `focus_window()` calls `SendInput(VK_LMENU DOWN + VK_LMENU UP)`,
        // which synthetically releases the user's physically held Alt key!
        // Instead, we acquire foreground focus cleanly via `win_util::force_focus_hwnd`.
        app.show_window(Window::MAIN);
        // If already visible (e.g. unfocused behind another app), lift & focus immediately
        if let Some(hwnd) = self.main_hwnd
            && win_util::is_hwnd_visible(hwnd)
        {
            let _ = win_util::force_focus_hwnd(hwnd, self.main_pinned);
        }
        self.want_focus_input = true;
    }

    fn perform_hide_main(&mut self, app: &mut AppControl<'_>) {
        self.want_hide_window = false;
        self.pending_force_focus = false;
        self.hidden_by_blur_at = None;
        self.hidden_at = Some(Instant::now());
        self.fade_in_start = None;
        self.was_window_focused = false;
        if let Some(hwnd) = self.main_hwnd {
            win_util::set_window_alpha(hwnd, 255, true);
        }
        app.hide_window(Window::MAIN);
    }

    fn hide_main_in_ui(&mut self, ui: &mut Ui<'_>) {
        self.want_hide_window = false;
        self.pending_force_focus = false;
        self.hidden_at = Some(Instant::now());
        self.fade_in_start = None;
        self.was_window_focused = false;
        if let Some(hwnd) = self.main_hwnd {
            win_util::set_window_alpha(hwnd, 255, true);
        }
        ui.hide_window();
    }

    fn render_main_pin_button(&mut self, ui: &mut Ui<'_>) {
        let pin_btn = ui
            .button("")
            .icon(IconName::Pin)
            .icon_only()
            .small()
            .tooltip(if self.main_pinned {
                "取消置顶（恢复失焦自动隐藏）"
            } else {
                "窗口置顶（失焦不自动隐藏）"
            });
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
    }

    /// Rebuilds the cached `NavGrid` ONLY when query, app index, settings, or expansion state changes.
    fn ensure_nav_grid(&mut self) {
        let cols = self.settings.grid_cols.clamp(6, 10);
        let key = GridCacheKey {
            query: self.query.clone(),
            expanded: self.apps_expanded,
            app_version: self.app_index.version(),
            dynamic_version: self.dynamic_version,
            grid_cols: cols,
            disabled_sig: self.settings.disabled_plugins.clone(),
        };
        if self.grid_cache_valid && self.grid_cache_key == key {
            return;
        }
        self.grid_cache = self.compute_nav_grid(cols);
        self.grid_cache_key = key;
        self.grid_cache_valid = true;
    }

    /// Smart unified ranking engine (uTools-grade):
    /// - When query is non-empty: merges plugins (keyword + smart ContentMatcher), dynamic plugins,
    ///   apps, and built-in commands into ONE unified score-sorted "最佳匹配" grid so e.g. typing
    ///   `json` ALWAYS puts `JSON 编辑器` at #1, and pasting `{"a":1}` auto-detects `JSON 编辑器` at #1!
    /// - Fallback plugins (`OverFallback`, e.g. Pulse Search) stay cleanly in the secondary "更多匹配" section.
    fn compute_nav_grid(&self, cols: usize) -> NavGrid {
        let q = self.query.trim();

        if q.is_empty() {
            // Empty query: Section 1 = 常用推荐 (frequently used apps + plugins), Section 2 = 插件与工具
            let mut top_scored: Vec<(i32, GridAction)> = Vec::new();
            for (entry, score) in self.app_index.search("", 24) {
                top_scored.push((score, GridAction::App(entry)));
            }
            for (i, plugin) in self.plugins.iter().enumerate() {
                let meta = plugin.meta();
                if self.settings.is_plugin_disabled(meta.id) {
                    continue;
                }
                let usage_key = format!("plugin:{}", meta.id);
                if self.app_index.usage_count(&usage_key) > 0 {
                    let boost = self.app_index.usage_boost(&usage_key);
                    top_scored.push((
                        boost + 120,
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
            top_scored.sort_by(|a, b| b.0.cmp(&a.0));
            let primary_items: Vec<GridAction> = top_scored.into_iter().map(|(_, a)| a).collect();

            let mut secondary_items: Vec<GridAction> = Vec::new();
            for (i, plugin) in self.plugins.iter().enumerate() {
                let meta = plugin.meta();
                if self.settings.is_plugin_disabled(meta.id) {
                    continue;
                }
                secondary_items.push(GridAction::BuiltinPlugin {
                    index: i,
                    id: meta.id,
                    name: meta.name.to_string(),
                    initial_query: String::new(),
                    badge_tag: None,
                });
            }
            for (i, dp) in self.dynamic_plugins.iter().enumerate() {
                secondary_items.push(GridAction::DynamicPlugin {
                    index: i,
                    name: dp.manifest.name.clone(),
                });
            }
            secondary_items.push(GridAction::OpenStore);
            secondary_items.push(GridAction::OpenSettings);

            let total_primary = primary_items.len();
            let visible = if self.apps_expanded {
                total_primary
            } else {
                total_primary.min(cols * 2)
            };
            return NavGrid {
                primary_rows: primary_items[..visible]
                    .chunks(cols)
                    .map(|c| c.to_vec())
                    .collect(),
                secondary_rows: secondary_items.chunks(cols).map(|c| c.to_vec()).collect(),
                total_primary,
            };
        }

        // Non-empty query: UNIFIED smart scoring across plugins + apps + built-in actions!
        let mut primary_scored: Vec<(i32, GridAction)> = Vec::new();
        let mut fallback_items: Vec<GridAction> = Vec::new();
        let mut matched_plugin_ids: Vec<&'static str> = Vec::new();

        // 1. Built-in plugins (keyword match + uTools-style ContentMatcher smart detection)
        for (i, plugin) in self.plugins.iter().enumerate() {
            let meta = plugin.meta();
            if self.settings.is_plugin_disabled(meta.id) {
                continue;
            }
            let usage_boost = self.app_index.usage_boost(&format!("plugin:{}", meta.id));

            // Check explicit content matchers (JSON payload, IP:port, Hosts line)
            let mut content_best: Option<(i32, Option<&'static str>)> = None;
            let mut has_over_fallback = false;
            for matcher in meta.matchers {
                if *matcher == ContentMatcher::OverFallback {
                    has_over_fallback = true;
                    continue;
                }
                if let Some(ms) = matcher.match_score(q) {
                    let tag = match matcher {
                        ContentMatcher::JsonPayload => Some("JSON"),
                        ContentMatcher::IpOrHostPort => Some("RDP"),
                        ContentMatcher::HostsRule => Some("Hosts"),
                        ContentMatcher::OverFallback => None,
                    };
                    if content_best.is_none_or(|(best, _)| ms > best) {
                        content_best = Some((ms, tag));
                    }
                }
            }

            let kw_score = self.plugin_tokens[i].score(q);

            if let Some((cs, tag)) = content_best
                && cs >= kw_score.unwrap_or(0)
            {
                matched_plugin_ids.push(meta.id);
                primary_scored.push((
                    cs + usage_boost + 80,
                    GridAction::BuiltinPlugin {
                        index: i,
                        id: meta.id,
                        name: meta.name.to_string(),
                        initial_query: q.to_string(),
                        badge_tag: tag,
                    },
                ));
            } else if let Some(ks) = kw_score {
                matched_plugin_ids.push(meta.id);
                // Give exact/prefix plugin keywords a clear priority boost so e.g. "json" -> JSON Editor #1
                let plugin_priority = if ks >= 900 { 70 } else { 30 };
                primary_scored.push((
                    ks + usage_boost + plugin_priority,
                    GridAction::BuiltinPlugin {
                        index: i,
                        id: meta.id,
                        name: meta.name.to_string(),
                        initial_query: String::new(),
                        badge_tag: None,
                    },
                ));
            } else if has_over_fallback {
                fallback_items.push(GridAction::BuiltinPlugin {
                    index: i,
                    id: meta.id,
                    name: meta.name.to_string(),
                    initial_query: q.to_string(),
                    badge_tag: Some("搜全盘"),
                });
            }
        }

        // 2. Installed dynamic external plugins
        for (i, dp) in self.dynamic_plugins.iter().enumerate() {
            if let Some(ks) = self.dynamic_tokens[i].score(q) {
                let boost = self.app_index.usage_boost(&format!("dyn:{}", dp.manifest.id));
                primary_scored.push((
                    ks + boost + 40,
                    GridAction::DynamicPlugin {
                        index: i,
                        name: dp.manifest.name.clone(),
                    },
                ));
            }
        }

        // 3. Indexed system, Start Menu, UWP, and custom apps
        for (entry, score) in self.app_index.search(q, 54) {
            primary_scored.push((score, GridAction::App(entry)));
        }

        // 4. Built-in host commands (Settings / Store / Rescan)
        if let Some(s) = self.settings_tokens.score(q) {
            primary_scored.push((s + 35, GridAction::OpenSettings));
        }
        if let Some(s) = self.store_tokens.score(q) {
            primary_scored.push((s + 35, GridAction::OpenStore));
        }
        if let Some(s) = self.rescan_tokens.score(q) {
            primary_scored.push((s + 20, GridAction::RescanApps));
        }

        primary_scored.sort_by(|a, b| b.0.cmp(&a.0));
        let primary_items: Vec<GridAction> = primary_scored.into_iter().map(|(_, a)| a).collect();

        // Secondary fallback row: Pulse Search (if not already in primary) + Plugin Store
        if !matched_plugin_ids.contains(&"pulse-search")
            && !fallback_items
                .iter()
                .any(|x| matches!(x, GridAction::BuiltinPlugin { id: "pulse-search", .. }))
            && !self.settings.is_plugin_disabled("pulse-search")
            && let Some(idx) = self.plugins.iter().position(|p| p.meta().id == "pulse-search")
        {
            fallback_items.insert(
                0,
                GridAction::BuiltinPlugin {
                    index: idx,
                    id: "pulse-search",
                    name: "Pulse 全盘搜索".to_string(),
                    initial_query: q.to_string(),
                    badge_tag: Some("搜文件"),
                },
            );
        }
        if !primary_items
            .iter()
            .any(|x| matches!(x, GridAction::OpenStore))
        {
            fallback_items.push(GridAction::OpenStore);
        }

        let total_primary = primary_items.len();
        let visible_primary = if self.apps_expanded {
            total_primary
        } else {
            total_primary.min(cols * 2)
        };

        NavGrid {
            primary_rows: primary_items[..visible_primary]
                .chunks(cols)
                .map(|c| c.to_vec())
                .collect(),
            secondary_rows: fallback_items.chunks(cols).map(|c| c.to_vec()).collect(),
            total_primary,
        }
    }

    fn compute_target_height(&self) -> f32 {
        match self.mode {
            ViewMode::Home => {
                let mut h = 58.0;
                let g = &self.grid_cache;
                if !g.primary_rows.is_empty() {
                    h += 30.0 + (g.primary_rows.len().min(3) as f32) * 86.0;
                }
                if !g.secondary_rows.is_empty() {
                    h += 32.0 + (g.secondary_rows.len().min(2) as f32) * 86.0;
                }
                h += 16.0;
                if self.toast.is_some() {
                    h += 32.0;
                }
                h.clamp(220.0, 560.0)
            }
            ViewMode::Settings => 580.0,
            ViewMode::BuiltinPlugin(_) | ViewMode::DynamicPlugin(_) | ViewMode::Store => 576.0,
        }
    }

    fn sync_main_window_height(&mut self, ui: &mut Ui<'_>) {
        let target = self.compute_target_height();
        if (target - self.last_window_height).abs() >= 4.0 {
            self.last_window_height = target;
            ui.set_window_size(WINDOW_WIDTH, target);
        }
    }

    fn apply_window_placement(&mut self, ui: &mut Ui<'_>) {
        if !self.pending_reposition {
            return;
        }
        self.pending_reposition = false;
        match self.settings.window_place {
            WindowPlaceMode::CursorScreenCenter => {
                if let Some((mx, my, mw, mh)) = win_util::cursor_monitor_work_area() {
                    let scale = ui
                        .window_monitor()
                        .map(|m| m.scale)
                        .unwrap_or(1.0)
                        .max(1.0);
                    let log_x = mx as f32 / scale;
                    let log_y = my as f32 / scale;
                    let log_w = mw as f32 / scale;
                    let log_h = mh as f32 / scale;
                    let target_x = log_x + ((log_w - WINDOW_WIDTH) * 0.5).max(16.0);
                    let target_y = log_y + (log_h * 0.18).clamp(48.0, 220.0);
                    ui.set_window_position(target_x, target_y);
                }
            }
            WindowPlaceMode::PrimaryCenter => {
                if let Some(m) = ui.monitors().iter().find(|m| m.primary).or_else(|| ui.monitors().first()) {
                    let area = m.work_area;
                    let target_x = area.x + ((area.w - WINDOW_WIDTH) * 0.5).max(16.0);
                    let target_y = area.y + (area.h * 0.18).clamp(48.0, 220.0);
                    ui.set_window_position(target_x, target_y);
                }
            }
            WindowPlaceMode::RememberLast => {
                if let Some((lx, ly)) = self.settings.last_window_pos {
                    ui.set_window_position(lx as f32, ly as f32);
                }
            }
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
                        self.invalidate_grid();
                        self.want_hide_window = true;
                    }
                    Err(e) => self.show_toast(e),
                }
            }
            GridAction::OpenStore => {
                self.leave_current_plugin();
                self.mode = ViewMode::Store;
            }
            GridAction::OpenSettings => {
                self.leave_current_plugin();
                self.mode = ViewMode::Settings;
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
        let mirror = self.store_settings.mirror_prefix.clone();
        let tx = self.store_tx.clone();
        self.store_loading = true;
        self.store_auto_fetched = true;
        self.store_status = format!("正在拉取插件列表: {url} ...");
        std::thread::spawn(move || {
            let res = store::fetch_registry_with_mirror(&url, &mirror);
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
        self.store_status = format!("正在下载并校验插件 {} (v{}) ...", entry.name, entry.version);
        std::thread::spawn(move || {
            let res = store::install_remote_plugin(&entry, &mirror);
            let _ = tx.send(StoreBgEvent::PluginInstalled(res));
            if let Some(w) = waker {
                w.wake();
            }
        });
    }

    fn update_all_plugins(&mut self, entries: Vec<RemotePluginEntry>, waker: Option<Waker>) {
        if entries.is_empty() || self.store_loading {
            return;
        }
        let mirror = self.store_settings.mirror_prefix.clone();
        let tx = self.store_tx.clone();
        let total = entries.len();
        self.store_loading = true;
        self.store_status = format!("正在批量更新 {total} 个插件…");
        std::thread::spawn(move || {
            let mut updated = 0usize;
            let mut failed = Vec::new();
            for entry in entries {
                match store::install_remote_plugin(&entry, &mirror) {
                    Ok(_) => updated += 1,
                    Err(e) => failed.push(format!("{}: {e}", entry.name)),
                }
            }
            let _ = tx.send(StoreBgEvent::BatchUpdated { updated, failed });
            if let Some(w) = waker {
                w.wake();
            }
        });
    }

    fn reload_dynamic_plugins(&mut self) {
        self.dynamic_plugins = store::load_installed_dynamic_plugins();
        self.dynamic_tokens = build_dynamic_tokens(&self.dynamic_plugins);
        self.dynamic_version += 1;
        self.invalidate_grid();
    }

    /// Renders a single uTools-style icon tile with ZERO double-background hover flicker!
    /// - Selected tile: clean single solid selection fill, NO conflicting `.hover(...)` overlay.
    /// - Unselected tile: NO `0x000000(alpha=0)` transparent black fill (which caused dark-flash
    ///   interpolation in cpui); clean transparent `None` -> single subtle hover tint!
    fn render_grid_tile(
        ui: &mut Ui<'_>,
        action: &GridAction,
        selected: bool,
        tile_w: f32,
        waker: Option<Waker>,
    ) -> bool {
        let t = ui.theme();
        let dark = t.is_dark();

        let sel_bg = if dark {
            t.accent.alpha(0.24)
        } else {
            t.accent.alpha(0.14)
        };
        let hover_bg = if dark {
            Color::hex(0x3a3a42)
        } else {
            Color::hex(0xeaeef5)
        };
        let label_color = if selected {
            if dark {
                Color::hex(0xf8fafc)
            } else {
                t.accent
            }
        } else {
            t.foreground
        };

        let mut col = ui
            .column()
            .w(tile_w)
            .h(82)
            .px(4)
            .py(7)
            .gap(6)
            .rounded_lg()
            .items_center()
            .justify_center();

        if selected {
            col = col.bg(sel_bg).border(1.0, t.accent.alpha(0.45));
        } else {
            col = col.hover(|s| s.bg(hover_bg));
        }

        let (_, resp) = col.children_with_response(|ui| match action {
            GridAction::App(entry) => {
                if let Some(ref b) = icon_util::get_app_icon_nonblocking(&entry.target, waker) {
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
                    format!("{}·{tag}", truncate_chars(name, 4))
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
            GridAction::OpenSettings => {
                let bmp = icon_util::get_plugin_bitmap("settings");
                ui.image(&bmp).size(36, 36);
                ui.text("偏好设置")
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
        resp.clicked()
    }

    fn render_home(&mut self, ui: &mut Ui<'_>, waker: Option<Waker>) {
        let mut clicked_action: Option<GridAction> = None;
        let sel_row = self.sel_row;
        let sel_col = self.sel_col;
        let query_empty = self.query.trim().is_empty();
        let cols = self.settings.grid_cols.clamp(6, 10);
        let tile_w = ((WINDOW_WIDTH - 28.0 - (cols.saturating_sub(1) as f32) * 4.0) / cols as f32)
            .clamp(78.0, 108.0);

        let primary_rows = self.grid_cache.primary_rows.clone();
        let secondary_rows = self.grid_cache.secondary_rows.clone();
        let total_primary = self.grid_cache.total_primary;

        ui.scroll().fill().children(|ui| {
            ui.column().w_fill().px(14).py(6).gap(10).children(|ui| {
                // Section 1: 最佳匹配 / 常用推荐
                if !primary_rows.is_empty() {
                    ui.column().w_fill().gap(4).children(|ui| {
                        ui.row().w_fill().px(4).items_center().children(|ui| {
                            ui.text(if query_empty {
                                "常用推荐"
                            } else {
                                "最佳匹配"
                            })
                            .text_sm()
                            .font_semibold()
                            .muted();
                            ui.spacer();
                            if total_primary > cols * 2 {
                                let label = if self.apps_expanded {
                                    "收起".to_string()
                                } else {
                                    format!("展开全部 ({total_primary})")
                                };
                                let btn = ui.button(label).ghost().small().response();
                                if btn.hovered() {
                                    ui.set_cursor(CursorIcon::Pointer);
                                }
                                if btn.clicked() {
                                    self.apps_expanded = !self.apps_expanded;
                                    self.invalidate_grid();
                                }
                            }
                        });

                        for (r, row_items) in primary_rows.iter().enumerate() {
                            ui.row().w_fill().gap(4).children(|ui| {
                                for (c, item) in row_items.iter().enumerate() {
                                    let is_sel = r == sel_row && c == sel_col;
                                    if Self::render_grid_tile(
                                        ui,
                                        item,
                                        is_sel,
                                        tile_w,
                                        waker.clone(),
                                    ) {
                                        clicked_action = Some(item.clone());
                                    }
                                }
                            });
                        }
                    });
                }

                // Section 2: 插件与工具 / 更多匹配
                if !secondary_rows.is_empty() {
                    ui.column().w_fill().gap(4).children(|ui| {
                        ui.row().w_fill().px(4).items_center().children(|ui| {
                            ui.text(if query_empty {
                                "插件与工具"
                            } else {
                                "更多匹配"
                            })
                            .text_sm()
                            .font_semibold()
                            .muted();
                        });

                        let base_r = primary_rows.len();
                        for (pr, row_items) in secondary_rows.iter().enumerate() {
                            let r = base_r + pr;
                            ui.row().w_fill().gap(4).children(|ui| {
                                for (c, item) in row_items.iter().enumerate() {
                                    let is_sel = r == sel_row && c == sel_col;
                                    if Self::render_grid_tile(
                                        ui,
                                        item,
                                        is_sel,
                                        tile_w,
                                        waker.clone(),
                                    ) {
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

        if !self.store_auto_fetched && self.remote_registry.is_none() && !self.store_loading {
            self.fetch_remote_registry(waker.clone());
        }

        let installed_versions: std::collections::HashMap<String, String> = self
            .dynamic_plugins
            .iter()
            .map(|d| (d.manifest.id.clone(), d.manifest.version.clone()))
            .collect();
        let remote_by_id: std::collections::HashMap<String, RemotePluginEntry> = self
            .remote_registry
            .as_ref()
            .map(|r| {
                r.plugins
                    .iter()
                    .map(|p| (p.id.clone(), p.clone()))
                    .collect()
            })
            .unwrap_or_default();
        let updatable_entries: Vec<RemotePluginEntry> = self
            .remote_registry
            .as_ref()
            .map(|r| {
                r.plugins
                    .iter()
                    .filter(|e| {
                        installed_versions
                            .get(&e.id)
                            .is_some_and(|v| store::is_newer_version(v, &e.version))
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();

        let mut trigger_batch_update = false;
        let mut to_install_from_installed: Option<RemotePluginEntry> = None;

        ui.column().fill().p(14).gap(10).children(|ui| {
            ui.row().w_fill().items_center().gap(8).children(|ui| {
                ui.text("远程插件应用市场（零服务器免费托管）").font_semibold();
                ui.badge("uTools 规范 · 纯 Rust 空闲 0 MB").primary();
                ui.spacer();
                if !updatable_entries.is_empty()
                    && ui
                        .button(format!("一键更新全部 ({})", updatable_entries.len()))
                        .primary()
                        .small()
                        .clicked()
                    && !self.store_loading
                {
                    trigger_batch_update = true;
                }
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
                    .placeholder("GitHub Raw / Cloudflare Pages (*.pages.dev) / R2 / 本地路径")
                    .small()
                    .w_fill();
                if ui
                    .button(if self.store_loading { "处理中…" } else { "检查更新/刷新" })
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
                    .placeholder("可选（留空默认直连，GitHub 直连超时时自动回退内置加速镜像）")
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
                    let remote_update = remote_by_id
                        .get(&dp.manifest.id)
                        .filter(|re| store::is_newer_version(&dp.manifest.version, &re.version));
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
                            if let Some(re) = remote_update {
                                ui.badge(format_args!("新版 v{}", re.version)).primary();
                            }
                            ui.text(&dp.manifest.description).text_sm().muted().w_fill();
                            if let Some(re) = remote_update
                                && ui.button("更新").primary().small().clicked()
                                && !self.store_loading
                            {
                                to_install_from_installed = Some(re.clone());
                            }
                            if ui.button("运行").outline().small().clicked() {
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
                    let mut to_install: Option<RemotePluginEntry> = None;
                    let mut to_uninstall: Option<String> = None;

                    ui.list(entries.len()).row_height(56).fill().show(|ui, i| {
                        let e = &entries[i];
                        let installed_ver = installed_versions.get(&e.id);
                        let has_update = installed_ver
                            .is_some_and(|v| store::is_newer_version(v, &e.version));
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
                                        if let Some(cur) = installed_ver {
                                            if has_update {
                                                ui.badge(format_args!("v{cur} → v{}", e.version))
                                                    .primary();
                                            } else {
                                                ui.badge(format_args!("v{} · 已安装", e.version));
                                            }
                                        } else {
                                            ui.badge(format_args!("v{}", e.version));
                                        }
                                        ui.text(format_args!("by {}", e.author)).text_sm().muted();
                                        if e.size_kb > 0 {
                                            ui.text(format_args!("{} KB", e.size_kb))
                                                .text_sm()
                                                .muted();
                                        }
                                    });
                                    ui.text(&e.description).text_sm().muted();
                                });
                                if installed_ver.is_some() {
                                    if has_update {
                                        if ui.button("更新").primary().small().clicked()
                                            && !self.store_loading
                                        {
                                            to_install = Some(e.clone());
                                        }
                                    } else if ui.button("重新安装").outline().small().clicked()
                                        && !self.store_loading
                                    {
                                        to_install = Some(e.clone());
                                    }
                                    if ui.button("卸载").danger().small().clicked() {
                                        to_uninstall = Some(e.id.clone());
                                    }
                                } else if ui.button("下载安装").primary().small().clicked()
                                    && !self.store_loading
                                {
                                    to_install = Some(e.clone());
                                }
                            });
                    });

                    if let Some(entry) = to_install {
                        self.install_remote(entry, waker.clone());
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
                        ui.text("1. GitHub Releases（默认官方源，Actions 增量自动编译，直连失败自动回退加速镜像）").text_sm().muted();
                        ui.text("2. Cloudflare Pages（免域名 + 免绑卡，国内直连无防盗链，自带 *.pages.dev）").text_sm().muted();
                        ui.text("3. Cloudflare R2（10GB 免费存储 + 零流量费，自带 pub-xxx.r2.dev）").text_sm().muted();
                    });
            }
        });

        if trigger_batch_update {
            self.update_all_plugins(updatable_entries, waker.clone());
        } else if let Some(entry) = to_install_from_installed {
            self.install_remote(entry, waker);
        }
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

    fn render_detached_window(&mut self, win_idx: usize, ui: &mut Ui<'_>) {
        let dark = self.is_dark_effective();
        let waker = Some(ui.waker());
        let mut close_me = false;
        let mut toggle_theme_req = false;

        {
            let dw = &mut self.detached_windows[win_idx];
            if !dw.hwnd_configured
                && let Some(hwnd) = extract_hwnd(ui)
            {
                // Detached plugin windows get Win11 rounded corners & keep taskbar presence
                win_util::configure_launcher_window(hwnd, false);
                dw.hwnd_configured = true;
            }

            if let Some((_, until)) = &dw.toast {
                if Instant::now() >= *until {
                    dw.toast = None;
                } else {
                    ui.request_repaint_after(Duration::from_millis(300));
                }
            }

            let meta = dw.plugin.meta();
            {
                let mut ctx = PluginCtx::for_plugin(meta.id, waker.clone(), dark);
                dw.plugin.pre_input_keys(ui, &mut ctx);
                if let Some(m) = ctx.actions.toast {
                    dw.toast = Some((m, Instant::now() + Duration::from_secs(3)));
                }
                if ctx.actions.close_plugin {
                    close_me = true;
                }
            }

            let plugin_bmp = icon_util::get_plugin_bitmap(meta.id);
            let t = ui.theme();

            ui.column()
                .fill()
                .bg(t.background)
                .bordered()
                .children(|ui| {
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
                                if handle_input_drag(ui, &resp, &mut dw.input_press_origin) {
                                    dw.want_focus = true;
                                }
                                if dw.want_focus || !resp.focused() {
                                    ui.focus(&resp);
                                    dw.want_focus = false;
                                }
                                if dw.sub_query != prev {
                                    let q = dw.sub_query.clone();
                                    let mut ctx =
                                        PluginCtx::for_plugin(meta.id, waker.clone(), dark);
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
                                if blank_resp.pressed() || blank_resp.clicked() {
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

                    let mut ctx = PluginCtx::for_plugin(meta.id, waker, dark);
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
            self.settings.appearance = match self.settings.appearance {
                AppearanceMode::Light => AppearanceMode::Dark,
                _ => AppearanceMode::Light,
            };
            let _ = self.settings.save();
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

        if self.want_hotkey_reload || self.registered_hotkey != self.settings.hotkey {
            self.want_hotkey_reload = false;
            self.register_global_hotkey(app.waker());
        }

        if let Some(sync_msg) = self.settings_view.poll(&mut self.settings) {
            self.show_toast(sync_msg);
        }

        let open_windows = app.windows().to_vec();
        let mut i = 0;
        while i < self.detached_windows.len() {
            if !open_windows.contains(&self.detached_windows[i].window) {
                let mut removed = self.detached_windows.remove(i);
                removed.plugin.on_exit();
            } else {
                let pid = self.detached_windows[i].plugin.meta().id;
                let mut ctx =
                    PluginCtx::for_plugin(pid, Some(app.waker()), self.is_dark_effective());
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

        let mut hotkey_toggle = false;
        if let Some(ref hook) = self.hotkey_hook
            && hook.poll_triggered()
        {
            hotkey_toggle = true;
        }
        if let Some(ref gs) = self.shortcuts {
            for evt in gs.events() {
                if matches!(evt, HotkeyEvent::Pressed(_)) {
                    hotkey_toggle = true;
                }
            }
        }
        if hotkey_toggle {
            let now = Instant::now();
            if self
                .last_hotkey_at
                .is_some_and(|prev| now.duration_since(prev) < Duration::from_millis(50))
            {
                hotkey_toggle = false;
            } else {
                self.last_hotkey_at = Some(now);
            }
        }

        let mut tray_toggle = false;
        let mut tray_actions: Vec<String> = Vec::new();
        if let Some(ref tray) = self.tray {
            for evt in tray.events() {
                match evt {
                    TrayEvent::Clicked => tray_toggle = true,
                    TrayEvent::Menu(id) => tray_actions.push(id),
                    _ => {}
                }
            }
        }

        for act in tray_actions {
            match act.as_str() {
                "toggle" => tray_toggle = true,
                "settings" => {
                    self.leave_current_plugin();
                    self.mode = ViewMode::Settings;
                    show_and_focus = true;
                }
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
                    self.settings.appearance = match self.settings.appearance {
                        AppearanceMode::Light => AppearanceMode::Dark,
                        _ => AppearanceMode::Light,
                    };
                    let _ = self.settings.save();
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

        let main_visible =
            app.is_window_visible(Window::MAIN) && !app.is_window_minimized(Window::MAIN);
        let main_foreground = self
            .main_hwnd
            .is_some_and(win_util::is_hwnd_foreground);
        let just_shown = self
            .shown_at
            .is_some_and(|t| t.elapsed() < Duration::from_millis(350));

        if show_and_focus {
            self.prepare_show_main(app);
        } else if hotkey_toggle {
            // uTools-grade hotkey toggle:
            // - Hide when main window is visible AND currently foreground (or just summoned).
            // - Whenever hidden, minimized, or unfocused behind another window, 1 press immediately
            //   summons and focuses RTools (never requiring 2 presses!).
            if main_visible && (main_foreground || just_shown) {
                self.perform_hide_main(app);
            } else {
                self.prepare_show_main(app);
            }
        } else if tray_toggle {
            // Avoid immediately bouncing back open if clicking the tray icon just triggered blur-hide
            let just_blurred = self
                .hidden_by_blur_at
                .take()
                .is_some_and(|t| t.elapsed() < Duration::from_millis(350));
            if !just_blurred {
                if main_visible {
                    self.perform_hide_main(app);
                } else {
                    self.prepare_show_main(app);
                }
            }
        } else if self.want_hide_window {
            self.perform_hide_main(app);
        }

        while let Ok(evt) = self.store_rx.try_recv() {
            self.store_loading = false;
            match evt {
                StoreBgEvent::RegistryLoaded(Ok(reg)) => {
                    let count = reg.plugins.len();
                    let updatable = reg
                        .plugins
                        .iter()
                        .filter(|e| {
                            self.dynamic_plugins.iter().any(|d| {
                                d.manifest.id == e.id
                                    && store::is_newer_version(&d.manifest.version, &e.version)
                            })
                        })
                        .count();
                    self.store_status = if updatable > 0 {
                        format!("✓ 已拉取 {count} 个远程插件，其中 {updatable} 个已装插件有新版本可更新")
                    } else {
                        format!("✓ 已拉取远程插件列表，共 {count} 个可用插件")
                    };
                    self.remote_registry = Some(reg);
                }
                StoreBgEvent::RegistryLoaded(Err(e)) => {
                    self.store_status = format!("✗ {e}");
                }
                StoreBgEvent::PluginInstalled(Ok(dp)) => {
                    let name = dp.manifest.name.clone();
                    let ver = dp.manifest.version.clone();
                    self.reload_dynamic_plugins();
                    self.store_status =
                        format!("✓ 插件 {name} (v{ver}) 已安装/更新，可直接搜索关键词使用");
                    self.show_toast(self.store_status.clone());
                }
                StoreBgEvent::PluginInstalled(Err(e)) => {
                    self.store_status = format!("✗ {e}");
                    self.show_toast(e);
                }
                StoreBgEvent::BatchUpdated { updated, failed } => {
                    self.reload_dynamic_plugins();
                    if failed.is_empty() {
                        self.store_status = format!("✓ 已完成批量更新，共更新 {updated} 个插件");
                    } else {
                        self.store_status = format!(
                            "已更新 {updated} 个插件，{} 个失败：{}",
                            failed.len(),
                            failed.join("；")
                        );
                    }
                    self.show_toast(self.store_status.clone());
                }
            }
        }

        if let ViewMode::BuiltinPlugin(idx) = self.mode
            && idx < self.plugins.len()
        {
            let pid = self.plugins[idx].meta().id;
            let mut ctx = PluginCtx::for_plugin(pid, Some(app.waker()), self.is_dark_effective());
            self.plugins[idx].poll(&mut ctx);
            self.apply_host_actions(ctx);
        }

        if self.want_hide_window {
            self.perform_hide_main(app);
        }
    }

    fn ui(&mut self, ui: &mut Ui<'_>) {
        // Apply runtime theme & accent only when changed (zero redundant overhead!)
        if self.applied_accent != self.settings.accent {
            self.applied_accent = self.settings.accent;
            ui.set_themes(
                rtools_light_theme(self.settings.accent),
                rtools_dark_theme(self.settings.accent),
            );
        }
        if self.applied_appearance != self.settings.appearance {
            self.applied_appearance = self.settings.appearance;
            ui.set_appearance(to_cpui_appearance(self.settings.appearance));
        }

        let cur_win = ui.window();
        if let Some(pos) = self.detached_windows.iter().position(|d| d.window == cur_win) {
            self.render_detached_window(pos, ui);
            return;
        }

        // Configure native Win32 HWND once (Win11 rounded corners + disabled sluggish DWM transitions + WS_EX_TOOLWINDOW)
        if self.main_hwnd.is_none()
            && let Some(hwnd) = extract_hwnd(ui)
        {
            self.main_hwnd = Some(hwnd);
            win_util::configure_launcher_window(hwnd, true);
        }

        // Smooth 85ms hardware alpha fade-in if user chose SmoothFade mode
        if let Some(start) = self.fade_in_start {
            let elapsed_ms = start.elapsed().as_secs_f32() * 1000.0;
            let progress = (elapsed_ms / 85.0).clamp(0.0, 1.0);
            let eased = 1.0 - (1.0 - progress).powi(2);
            let alpha = (96.0 + 159.0 * eased).round() as u8;
            if let Some(hwnd) = self.main_hwnd {
                win_util::set_window_alpha(hwnd, alpha, progress >= 1.0);
            }
            if progress >= 1.0 {
                self.fade_in_start = None;
            } else {
                ui.request_repaint_after(Duration::from_millis(12));
            }
        }

        // Ensure reliable Win32 foreground activation AFTER cpui unhides the HWND
        // (calling SetForegroundWindow before window.set_visible(true) is ignored by Windows).
        // Retry briefly until the HWND is actually foreground AND cpui reports window focus.
        if self.pending_force_focus {
            let timed_out = self
                .shown_at
                .is_some_and(|t| t.elapsed() >= Duration::from_millis(600));
            if timed_out {
                self.pending_force_focus = false;
            } else if let Some(hwnd) = self.main_hwnd {
                if win_util::is_hwnd_visible(hwnd) {
                    let is_fg = if win_util::is_hwnd_foreground(hwnd) {
                        win_util::ensure_hwnd_keyboard_focus(hwnd);
                        true
                    } else {
                        win_util::force_focus_hwnd(hwnd, self.main_pinned)
                    };
                    if is_fg && ui.window_focused() {
                        self.pending_force_focus = false;
                        self.want_focus_input = true;
                    } else {
                        ui.request_repaint_after(Duration::from_millis(25));
                    }
                } else {
                    ui.request_repaint();
                }
            } else {
                self.pending_force_focus = false;
            }
        }

        // Remember window position if user moved it (skip while pending_reposition is queued)
        if !self.pending_reposition
            && self.settings.window_place == WindowPlaceMode::RememberLast
            && let Some((px, py)) = ui.window_position()
        {
            let pos = (px.round() as i32, py.round() as i32);
            if self.settings.last_window_pos != Some(pos) {
                self.settings.last_window_pos = Some(pos);
            }
        }

        // uTools-grade auto-hide on blur across ALL main window views (Home, embedded plugins,
        // Store, Settings) unless pinned; detached windows are independent and unaffected.
        let hwnd_fg = self.main_hwnd.is_some_and(win_util::is_hwnd_foreground);
        if !self.want_hide_window
            && hwnd_fg
            && let Some(hwnd) = self.main_hwnd
        {
            win_util::ensure_hwnd_keyboard_focus(hwnd);
        }
        let focused_now = ui.window_focused() || hwnd_fg;
        if focused_now && !self.was_window_focused {
            self.want_focus_input = true;
        }
        if self.settings.auto_hide_on_blur
            && !self.main_pinned
            && !self.pending_force_focus
            && self.was_window_focused
            && !focused_now
            && self
                .shown_at
                .is_none_or(|t| t.elapsed() >= Duration::from_millis(240))
        {
            self.was_window_focused = false;
            self.hidden_by_blur_at = Some(Instant::now());
            self.want_hide_window = true;
        } else {
            self.was_window_focused = focused_now;
        }

        if let Some((_, until)) = &self.toast {
            if Instant::now() >= *until {
                self.toast = None;
            } else {
                ui.request_repaint_after(Duration::from_millis(300));
            }
        }

        let waker = Some(ui.waker());

        if !self.want_hide_window {
            // Ctrl+, -> Quick open uTools-style Settings page
            if ui.shortcut_pressed(Shortcut::command(',')) {
                self.leave_current_plugin();
                self.mode = ViewMode::Settings;
            }

            // Ctrl+D inside a built-in plugin -> Detach into independent window & hide main window
            if let ViewMode::BuiltinPlugin(idx) = self.mode
                && ui.shortcut_pressed(Shortcut::command('d'))
            {
                self.detach_builtin(idx, ui);
            }
        }

        // Esc key behavior (uTools tiered dismiss):
        // - In plugin / Store / Settings: exit back to clean Home search bar
        // - In Home with non-empty query: clear query & reset selection
        // - In Home with empty query: immediately hide main window!
        if !self.want_hide_window && ui.take_key(Key::Escape) {
            match self.mode {
                ViewMode::Home => {
                    if !self.query.is_empty() {
                        self.query.clear();
                        self.sel_row = 0;
                        self.sel_col = 0;
                        self.apps_expanded = false;
                        self.invalidate_grid();
                        self.want_focus_input = true;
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

        // Build/fetch cached NavGrid and consume arrow keys & Enter BEFORE text_input
        if !self.want_hide_window && matches!(self.mode, ViewMode::Home) {
            // Prevent Tab from moving focus off the Home search box onto secondary buttons.
            let _ = ui.take_key(Key::Tab);
            self.ensure_nav_grid();
            self.grid_cache.clamp(&mut self.sel_row, &mut self.sel_col);
            if self.grid_cache.total_rows() > 0 {
                if ui.take_key(Key::Right) {
                    self.grid_cache
                        .move_right(&mut self.sel_row, &mut self.sel_col);
                }
                if ui.take_key(Key::Left) {
                    self.grid_cache
                        .move_left(&mut self.sel_row, &mut self.sel_col);
                }
                if ui.take_key(Key::Down) {
                    self.grid_cache
                        .move_down(&mut self.sel_row, &mut self.sel_col);
                }
                if ui.take_key(Key::Up) {
                    self.grid_cache
                        .move_up(&mut self.sel_row, &mut self.sel_col);
                }
                if ui.take_key(Key::Enter)
                    && let Some(chosen) = self.grid_cache.get(self.sel_row, self.sel_col).cloned()
                {
                    self.execute_grid_action(chosen, waker.clone());
                }
            }
        }

        // Let active plugin consume Up/Down/Enter/Tab before sub-input
        if !self.want_hide_window
            && let ViewMode::BuiltinPlugin(idx) = self.mode
            && idx < self.plugins.len()
        {
            let pid = self.plugins[idx].meta().id;
            let mut ctx = PluginCtx::for_plugin(pid, waker.clone(), self.is_dark_effective());
            self.plugins[idx].pre_input_keys(ui, &mut ctx);
            self.apply_host_actions(ctx);
        } else if !self.want_hide_window
            && let ViewMode::DynamicPlugin(idx) = self.mode
            && !self.dynamic_items.is_empty()
        {
            if ui.take_key(Key::Down) {
                self.dynamic_selected =
                    (self.dynamic_selected + 1).min(self.dynamic_items.len() - 1);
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

        // Adjust height & monitor placement cleanly without visual bounce
        if !self.want_hide_window {
            self.sync_main_window_height(ui);
            self.apply_window_placement(ui);
        }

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
                            let placeholder = if self.settings.search_placeholder.trim().is_empty() {
                                "Hi, RTools"
                            } else {
                                self.settings.search_placeholder.trim()
                            };
                            let input_w = estimate_input_width(&self.query, 150.0, 680.0);
                            let resp = ui
                                .text_input(&mut self.query)
                                .placeholder(placeholder)
                                .large()
                                .unframed()
                                .w(input_w)
                                .response();
                            if handle_input_drag(ui, &resp, &mut self.input_press_origin) {
                                self.want_focus_input = true;
                            }

                            // CRITICAL uTools UX:
                            // On the Home screen, the caret MUST ALWAYS remain inside the search box
                            // in ALL states (summon, window drag, clicking empty space, headers,
                            // scrollbars, or buttons). Do NOT gate on `ui.window_focused()` because
                            // the first frame after `show_window` runs before `WM_SETFOCUS` arrives.
                            if !self.want_hide_window
                                && (self.want_focus_input || !resp.focused())
                            {
                                ui.focus(&resp);
                                self.want_focus_input = false;
                            }

                            if self.query != prev_q {
                                self.sel_row = 0;
                                self.sel_col = 0;
                                self.apps_expanded = false;
                                self.invalidate_grid();
                            }

                            // Remaining empty width of search bar is natively draggable
                            let (_, blank_resp) = ui
                                .row()
                                .w_fill()
                                .h_fill()
                                .drag_window()
                                .children_with_response(|_| {});
                            if blank_resp.pressed() || blank_resp.clicked() {
                                self.want_focus_input = true;
                            }

                            // Right-side RTools avatar button -> opens full uTools-style Settings page!
                            let (_, logo_resp) = ui
                                .row()
                                .size(36, 36)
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
                                self.mode = ViewMode::Settings;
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
                                let input_w = estimate_input_width(&self.sub_query, 200.0, 420.0);
                                let resp = ui
                                    .text_input(&mut self.sub_query)
                                    .placeholder(meta.sub_input_placeholder)
                                    .small()
                                    .w(input_w)
                                    .response();
                                if handle_input_drag(ui, &resp, &mut self.input_press_origin) {
                                    self.want_focus_input = true;
                                }
                                // Plugins with `uses_sub_input` have no other text inputs in their
                                // body; keep the caret locked inside the top search box across
                                // window drags, list clicks, and summon transitions.
                                if !self.want_hide_window
                                    && (self.want_focus_input || !resp.focused())
                                {
                                    ui.focus(&resp);
                                    self.want_focus_input = false;
                                }
                                if self.sub_query != prev {
                                    let q = self.sub_query.clone();
                                    let mut ctx = PluginCtx::for_plugin(
                                        meta.id,
                                        waker.clone(),
                                        self.is_dark_effective(),
                                    );
                                    self.plugins[idx].on_query_change(&q, &mut ctx);
                                    self.apply_host_actions(ctx);
                                }
                                let (_, blank_resp) = ui
                                    .row()
                                    .w_fill()
                                    .h_fill()
                                    .drag_window()
                                    .children_with_response(|_| {});
                                if blank_resp.pressed() || blank_resp.clicked() {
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

                            self.render_main_pin_button(ui);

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
                            if handle_input_drag(ui, &resp, &mut self.input_press_origin) {
                                self.want_focus_input = true;
                            }
                            if !self.want_hide_window
                                && (self.want_focus_input || !resp.focused())
                            {
                                ui.focus(&resp);
                                self.want_focus_input = false;
                            }
                            self.render_main_pin_button(ui);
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
                                self.leave_current_plugin();
                                self.want_focus_input = true;
                                return;
                            }
                            let store_bmp = icon_util::get_plugin_bitmap("store");
                            ui.image(&store_bmp).size(26, 26);
                            ui.text("RTools 插件应用市场").font_semibold();
                            ui.spacer();
                            self.render_main_pin_button(ui);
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
                        ViewMode::Settings => {
                            let back_resp = ui
                                .button("")
                                .icon(IconName::ArrowLeft)
                                .icon_only()
                                .ghost()
                                .small()
                                .tooltip("返回搜索首页 (Esc)")
                                .response();
                            if back_resp.hovered() {
                                ui.set_cursor(CursorIcon::Pointer);
                            }
                            if back_resp.clicked() {
                                self.leave_current_plugin();
                                self.want_focus_input = true;
                                return;
                            }
                            ui.image(&self.logo_bitmap).size(24, 24);
                            ui.text("RTools 个人中心与偏好设置").font_semibold();
                            ui.spacer();
                            self.render_main_pin_button(ui);
                            let close_resp = ui
                                .button("")
                                .icon(IconName::Close)
                                .icon_only()
                                .ghost()
                                .small()
                                .tooltip("返回首页 (Esc)")
                                .response();
                            if close_resp.hovered() {
                                ui.set_cursor(CursorIcon::Pointer);
                            }
                            if close_resp.clicked() {
                                self.leave_current_plugin();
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
                        self.render_home(ui, waker);
                    }
                    ViewMode::BuiltinPlugin(idx) => {
                        if idx < self.plugins.len() {
                            let pid = self.plugins[idx].meta().id;
                            let mut ctx =
                                PluginCtx::for_plugin(pid, waker, self.is_dark_effective());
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
                    ViewMode::Settings => {
                        let act = self.settings_view.render(
                            ui,
                            &mut self.settings,
                            &self.logo_bitmap,
                            self.app_index.count(),
                            self.app_index.is_scanning(),
                            &self.plugins,
                            &self.dynamic_plugins,
                            &self.store_settings.mirror_prefix,
                            waker.clone(),
                        );
                        if act.hotkey_changed {
                            self.want_hotkey_reload = true;
                        }
                        if act.theme_changed {
                            // Applied automatically on next pass; trigger immediate repaint
                            ui.request_repaint();
                        }
                        if act.dirs_changed {
                            self.app_index
                                .set_custom_dirs(self.settings.custom_scan_dirs.clone(), waker.clone());
                        }
                        if act.rescan_apps {
                            self.app_index.trigger_rescan(waker.clone());
                            self.show_toast("正在重新扫描系统与已安装应用…");
                        }
                        if act.plugins_toggled {
                            self.invalidate_grid();
                        }
                        if act.open_store {
                            self.mode = ViewMode::Store;
                        }
                        if let Some(i) = act.open_builtin {
                            self.enter_builtin(i, "", waker);
                        }
                        if let Some(i) = act.open_dynamic {
                            self.enter_dynamic(i, "");
                        }
                        if let Some(m) = act.toast {
                            self.show_toast(m);
                        }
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

        // Flush any hide request triggered during this UI pass (Esc, launch app, blur,
        // detach, plugin ctx.hide_window) immediately via cpui's ui.hide_window()!
        if self.want_hide_window {
            self.hide_main_in_ui(ui);
        }
    }
}

fn extract_hwnd(ui: &Ui<'_>) -> Option<isize> {
    match ui.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        _ => None,
    }
}

fn handle_input_drag(
    ui: &mut Ui<'_>,
    resp: &cpui::Response,
    press_origin: &mut Option<(f32, f32)>,
) -> bool {
    if resp.pressed() {
        if let Some(pos) = ui.pointer() {
            match *press_origin {
                None => *press_origin = Some(pos),
                Some((ox, oy)) => {
                    let dx = (pos.0 - ox).abs();
                    let dy = (pos.1 - oy).abs();
                    if dx > 4.0 || dy > 4.0 {
                        *press_origin = None;
                        ui.drag_window();
                        return true;
                    }
                }
            }
        }
    } else {
        *press_origin = None;
    }
    false
}

fn estimate_input_width(text: &str, min_w: f32, max_w: f32) -> f32 {
    if text.is_empty() {
        return min_w;
    }
    let mut px = 44.0f32;
    for ch in text.chars() {
        if ch.is_ascii() {
            px += 11.5;
        } else {
            px += 21.0;
        }
    }
    px.clamp(min_w, max_w)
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
        .map(|p| SearchTokens::new(&p.manifest.name, &p.manifest.all_keywords()))
        .collect()
}

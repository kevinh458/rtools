use cpui::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use cpui::{
    Align, App, AppControl, Bitmap, Color, CursorIcon, IconName, Key, Monitor, Options, Shortcut,
    Ui, Waker, Window,
};
use cpui_desktop::{
    Event as HotkeyEvent, GlobalShortcuts, SingleInstance, Tray, TrayEvent, TrayItem, TrayMenu,
};
use launcher_core::app_scanner::{AppEntry, AppIndex, LaunchTarget};
use launcher_core::db::{self, CloudSyncProvider};
use launcher_core::fuzzy::SearchTokens;
use launcher_core::icon_util;
use launcher_core::panel::{HostToPanelMsg, PanelEffect, PanelSession};
use launcher_core::plugin::{ContentMatcher, DynamicQueryItem, InstalledDynamicPlugin};
use launcher_core::settings::{
    AccentPreset, AppSettings, AppearanceMode, HotkeyPreset, ShowAnimationMode, SuperPanelItem,
    SuperPanelItemKind, WindowPlaceMode,
};
use launcher_core::store::{
    self, DownloadProgress, RemotePluginEntry, RemoteRegistry, StoreSettings,
};
use launcher_core::win_util;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use crate::panel_ui::PanelUiState;
use crate::settings_ui::{SettingsTab, SettingsViewState};
use crate::store_ui::StoreUiState;
use crate::super_panel::{
    FLOAT_BALL_MENU_H, FLOAT_BALL_MENU_W, FLOAT_BALL_SIZE, FloatBallMenuState, FloatBallState,
    SUPER_PANEL_H, SUPER_PANEL_W, SuperPanelState, canonical_super_panel_item_id,
    compute_cursor_monitor_center_pos, contains_super_panel_kind, default_float_ball_pos,
    default_float_ball_pos_in_rect, float_ball_menu_window, float_ball_window,
    is_float_ball_pos_in_rect, is_float_ball_pos_visible, is_logical_rect_visible,
    super_panel_kind_eq, super_panel_window,
};
use crate::{rtools_dark_theme, rtools_light_theme, to_cpui_appearance};

const WINDOW_WIDTH: f32 = 860.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewMode {
    Home,
    DynamicPlugin(usize),
    Store,
    Settings,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HostCenterTab {
    Store,
    Settings,
}

enum DetachedContent {
    /// Lightweight persistent panel plugin (`mode: "panel"`, WASM or native IPC)
    Panel {
        plugin_id: String,
        plugin_name: String,
        plugin_dir: std::path::PathBuf,
        plugin_icon: String,
        session: PanelSession,
        panel_ui: PanelUiState,
        sub_query: String,
        last_query: String,
    },
    /// JSON-RPC list plugin (`mode: ""` / `"list"`, WASM or native)
    List {
        plugin: InstalledDynamicPlugin,
        sub_query: String,
        last_query: String,
        items: Vec<DynamicQueryItem>,
        selected: usize,
    },
    /// Built-in Host Center (Plugin Marketplace & Settings Center)
    HostCenter {
        active_tab: HostCenterTab,
    },
}

struct DetachedWindow {
    window: Window,
    opened_seen: bool,
    hwnd: Option<isize>,
    hwnd_configured: bool,
    pinned: bool,
    want_focus: bool,
    input_press_origin: Option<(f32, f32)>,
    toast: Option<(String, Instant)>,
    content: DetachedContent,
}

impl DetachedWindow {
    fn shutdown(mut self) {
        if let DetachedContent::Panel { ref mut session, .. } = self.content {
            session.shutdown();
        }
    }

    fn plugin_id(&self) -> Option<&str> {
        match &self.content {
            DetachedContent::Panel { plugin_id, .. } => Some(plugin_id.as_str()),
            DetachedContent::List { plugin, .. } => Some(plugin.manifest.id.as_str()),
            DetachedContent::HostCenter { .. } => None,
        }
    }
}

#[derive(Clone)]
enum GridAction {
    DynamicPlugin {
        index: usize,
        id: String,
        name: String,
        initial_query: String,
        feature_code: Option<String>,
        badge_tag: Option<String>,
    },
    App(AppEntry),
    OpenStore,
    OpenSettings,
    RescanApps,
}

/// 2D grid navigation rows for the launcher home screen.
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

enum TileContextAction {
    TogglePinSearch { key: String, name: String },
    TogglePinSuperPanel {
        id: String,
        title: String,
        kind: SuperPanelItemKind,
    },
    RevealLocation(AppEntry),
    LaunchAsAdmin(AppEntry),
    OpenPluginDetached {
        index: usize,
        initial_query: String,
        feature_code: Option<String>,
    },
    OpenStoreDetached,
    OpenSettingsDetached,
    AboutPlugin(String),
    OpenPluginDir(String),
}

#[derive(PartialEq, Eq, Default)]
struct GridCacheKey {
    query: String,
    clipboard_payload: Option<String>,
    expanded: bool,
    app_version: u64,
    dynamic_version: u64,
    grid_cols: usize,
    disabled_sig: Vec<String>,
    pinned_sig: Vec<String>,
}

enum StoreBgEvent {
    RegistryLoaded {
        silent: bool,
        result: Result<RemoteRegistry, String>,
    },
    Progress(DownloadProgress),
    PluginInstalled(Result<InstalledDynamicPlugin, String>),
    PluginUninstalled {
        id: String,
        result: Result<(), String>,
    },
    BatchFinished {
        action_label: &'static str,
        succeeded: usize,
        failed: Vec<String>,
    },
    LaunchError(String),
}

pub struct RToolsApp {
    instance: Option<SingleInstance>,
    hotkey_hook: Option<win_util::GlobalHotkeyHook>,
    mouse_hook: Option<win_util::GlobalMouseHook>,
    fg_hook: Option<win_util::GlobalForegroundHook>,
    shortcuts: Option<GlobalShortcuts>,
    registered_hotkey: HotkeyPreset,
    last_hotkey_at: Option<Instant>,
    tray: Option<Tray>,
    desktop_initialized: bool,
    logo_bitmap: Bitmap,
    avatar_bitmap: Bitmap,

    // Persistent user settings & Settings/Store/FloatBall/SuperPanel UI state
    settings: AppSettings,
    settings_view: SettingsViewState,
    store_ui: StoreUiState,
    float_ball: FloatBallState,
    float_ball_menu: FloatBallMenuState,
    super_panel: SuperPanelState,
    applied_accent: AccentPreset,
    applied_appearance: AppearanceMode,
    last_known_ui_dark: bool,

    // Floating Ball & Super Panel orchestration flags
    want_sync_float_ball: bool,
    want_reset_float_ball_pos: bool,
    want_open_float_ball_menu: Option<(f32, f32)>,
    want_hide_float_ball_menu: bool,
    want_open_host_tab: Option<(HostCenterTab, Option<SettingsTab>)>,
    want_restart_app: bool,
    want_sync_mouse_hook: bool,
    want_open_super_panel: Option<(i32, i32, Option<String>)>,
    want_hide_super_panel: bool,
    want_toggle_main_from_ball: bool,
    want_show_main_from_panel: bool,
    want_open_plugin_from_panel: Option<String>,
    cached_monitors: Vec<Monitor>,

    // Native HWND & silky show/hide state
    main_hwnd: Option<isize>,
    main_pinned: bool,
    last_window_height: f32,
    last_known_pos: Option<(f32, f32)>,
    last_saved_window_pos: Option<(i32, i32)>,
    input_press_origin: Option<(f32, f32)>,
    hidden_at: Option<Instant>,
    hidden_by_blur_at: Option<Instant>,
    shown_at: Option<Instant>,
    fade_in_start: Option<Instant>,
    pending_reposition: bool,
    pending_force_focus: bool,
    pending_blur_recheck_at: Option<Instant>,
    was_window_focused: bool,

    // One-shot clipboard auto-capture state
    last_consumed_clip_seq: u32,
    pending_sync_clip_seq: bool,
    clipboard_payload: Option<String>,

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

    // Precomputed static action search tokens (zero per-frame allocation)
    store_tokens: SearchTokens,
    settings_tokens: SearchTokens,
    rescan_tokens: SearchTokens,

    // External dynamic plugins (list JSON-RPC, persistent host-rendered panel, and standalone window)
    dynamic_plugins: Vec<InstalledDynamicPlugin>,
    dynamic_tokens: Vec<SearchTokens>,
    dynamic_version: u64,
    dynamic_items: Vec<DynamicQueryItem>,
    dynamic_selected: usize,
    dynamic_last_query: String,
    panel_session: Option<PanelSession>,
    panel_ui: PanelUiState,
    panel_last_query: String,
    panel_waker: Option<Waker>,

    // Independent detached windows (all panel/list plugins + Plugin Marketplace / Settings)
    detached_windows: Vec<DetachedWindow>,
    next_detached_id: u64,
    pending_open_detached: Vec<(Window, Options)>,
    pending_focus_window: Option<Window>,
    pending_close_windows: Vec<Window>,

    // Current view in main window
    mode: ViewMode,

    // Remote plugin store state
    store_settings: StoreSettings,
    remote_registry: Option<RemoteRegistry>,
    store_last_checked: Option<Instant>,
    store_idle_next_check: Instant,
    store_loading: bool,
    store_progress: Option<DownloadProgress>,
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
        settings.auto_start = win_util::is_auto_start_enabled();

        let dynamic_plugins = store::load_installed_dynamic_plugins();
        let dynamic_tokens = build_dynamic_tokens(&dynamic_plugins);
        let mut store_settings: StoreSettings = launcher_core::load_json("store_settings.json");
        if store_settings.normalize() {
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
                "管理中心".into(),
                "我的数据".into(),
                "本地启动".into(),
                "悬浮球".into(),
                "超级面板".into(),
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

        let app_index = AppIndex::new(
            settings.custom_scan_dirs.clone(),
            settings.local_launch_enabled,
            settings.local_launch_items.clone(),
        );
        let registered_hotkey = settings.hotkey;
        let applied_accent = settings.accent;
        let applied_appearance = settings.appearance;
        let last_known_ui_dark = !matches!(settings.appearance, AppearanceMode::Light);
        let last_saved_window_pos = settings.last_window_pos;
        let start_silent = std::env::args().any(|a| a == "--silent");
        // Record the clipboard sequence present at startup so stale pre-launch copies don't pop up
        let initial_clip_seq = win_util::clipboard_sequence_number();

        Self {
            instance,
            hotkey_hook: None,
            mouse_hook: None,
            fg_hook: None,
            shortcuts: None,
            registered_hotkey,
            last_hotkey_at: None,
            tray: None,
            desktop_initialized: false,
            logo_bitmap: icon_util::generate_rtools_bitmap(48),
            avatar_bitmap: icon_util::load_user_avatar_bitmap(&settings.user_avatar),
            settings,
            settings_view: SettingsViewState::new(),
            store_ui: StoreUiState::new(),
            float_ball: FloatBallState::new(),
            float_ball_menu: FloatBallMenuState::new(),
            super_panel: SuperPanelState::new(),
            applied_accent,
            applied_appearance,
            last_known_ui_dark,
            want_sync_float_ball: true,
            want_reset_float_ball_pos: false,
            want_open_float_ball_menu: None,
            want_hide_float_ball_menu: false,
            want_open_host_tab: None,
            want_restart_app: false,
            want_sync_mouse_hook: true,
            want_open_super_panel: None,
            want_hide_super_panel: false,
            want_toggle_main_from_ball: false,
            want_show_main_from_panel: false,
            want_open_plugin_from_panel: None,
            cached_monitors: Vec::new(),
            main_hwnd: None,
            main_pinned: false,
            last_window_height: 460.0,
            last_known_pos: None,
            last_saved_window_pos,
            input_press_origin: None,
            hidden_at: if start_silent { Some(Instant::now()) } else { None },
            hidden_by_blur_at: None,
            shown_at: if start_silent { None } else { Some(Instant::now()) },
            fade_in_start: None,
            pending_reposition: false,
            pending_force_focus: !start_silent,
            pending_blur_recheck_at: None,
            was_window_focused: false,
            last_consumed_clip_seq: initial_clip_seq,
            pending_sync_clip_seq: false,
            clipboard_payload: None,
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
            dynamic_plugins,
            dynamic_tokens,
            dynamic_version: 1,
            dynamic_items: Vec::new(),
            dynamic_selected: 0,
            dynamic_last_query: String::new(),
            panel_session: None,
            panel_ui: PanelUiState::new(),
            panel_last_query: String::new(),
            panel_waker: None,
            detached_windows: Vec::new(),
            next_detached_id: 1,
            pending_open_detached: Vec::new(),
            pending_focus_window: None,
            pending_close_windows: Vec::new(),
            mode: ViewMode::Home,
            store_settings,
            remote_registry: None,
            store_last_checked: None,
            store_idle_next_check: Instant::now() + Duration::from_secs(8),
            store_loading: false,
            store_progress: None,
            store_status: "支持官方源与自定义多仓库聚合，国内免代理直连下载与增量更新".to_string(),
            store_tx,
            store_rx,
            toast: None,
            want_hide_window: false,
            want_focus_input: true,
            want_hotkey_reload: false,
        }
    }

    fn appearance_env_str(&self) -> &'static str {
        match self.settings.appearance {
            AppearanceMode::Dark => "dark",
            AppearanceMode::Light => "light",
            AppearanceMode::System => "system",
        }
    }

    fn accent_env_str(&self) -> &'static str {
        match self.settings.accent {
            AccentPreset::Blue => "blue",
            AccentPreset::Emerald => "emerald",
            AccentPreset::Violet => "violet",
            AccentPreset::Amber => "amber",
            AccentPreset::Rose => "rose",
            AccentPreset::Cyan => "cyan",
        }
    }

    fn effective_dark_mode(&self) -> bool {
        match self.settings.appearance {
            AppearanceMode::Dark => true,
            AppearanceMode::Light => false,
            AppearanceMode::System => self.last_known_ui_dark,
        }
    }

    fn toggle_appearance_mode(&mut self) {
        self.settings.appearance = if self.effective_dark_mode() {
            AppearanceMode::Light
        } else {
            AppearanceMode::Dark
        };
        let _ = self.settings.save();
    }

    fn toast_duration(msg: &str) -> Duration {
        if msg.starts_with('✗') || msg.contains("失败") || msg.contains("错误") {
            Duration::from_secs(6)
        } else {
            Duration::from_secs(3)
        }
    }

    fn show_toast(&mut self, msg: impl Into<String>) {
        let m = msg.into();
        let dur = Self::toast_duration(&m);
        self.toast = Some((m, Instant::now() + dur));
    }

    fn invalidate_grid(&mut self) {
        self.grid_cache_valid = false;
    }

    /// Captures newly copied clipboard text at most ONCE per clipboard change.
    /// Once captured and dismissed/hidden, reopening RTools without a new copy will NOT re-fill it.
    fn try_capture_fresh_clipboard(&mut self) {
        if !self.settings.auto_paste_clipboard {
            return;
        }
        if !matches!(self.mode, ViewMode::Home)
            || !self.query.is_empty()
            || self.clipboard_payload.is_some()
        {
            return;
        }
        let cur_seq = win_util::clipboard_sequence_number();
        if cur_seq == 0 || cur_seq == self.last_consumed_clip_seq {
            return;
        }
        match win_util::read_clipboard_text_checked() {
            Ok(Some(text)) if !text.trim().is_empty() => {
                // Mark this clipboard revision as consumed only after reading succeeds.
                self.last_consumed_clip_seq = cur_seq;
                self.clipboard_payload = Some(text);
                self.sel_row = 0;
                self.sel_col = 0;
                self.apps_expanded = false;
                self.invalidate_grid();
            }
            Ok(_) => {
                self.last_consumed_clip_seq = cur_seq;
            }
            Err(()) => {
                // Clipboard temporarily locked by another process; retry on next show.
            }
        }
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

    fn open_dynamic_plugin(
        &mut self,
        idx: usize,
        initial_query: &str,
        feature_code: Option<&str>,
    ) {
        let Some(dp) = self.dynamic_plugins.get(idx).cloned() else {
            return;
        };
        if let Some(reason) = dp.manifest.incompatibility_reason(env!("CARGO_PKG_VERSION")) {
            self.show_toast(reason);
            return;
        }
        let pid = dp.manifest.id.clone();
        self.app_index.record_launch(&format!("dyn:{pid}"));

        if dp.manifest.is_window_mode() {
            match dp.launch_window(
                initial_query,
                feature_code,
                self.last_known_pos,
                self.appearance_env_str(),
                self.accent_env_str(),
            ) {
                Ok(()) => {
                    self.leave_current_plugin();
                    self.want_hide_window = true;
                }
                Err(e) => self.show_toast(e),
            }
            return;
        }

        // Respect per-plugin "自动分离为独立窗口" setting for panel & list plugins
        if self.settings.plugin_config(&pid).auto_detach {
            self.open_dynamic_plugin_detached(
                idx,
                initial_query,
                feature_code,
                self.last_known_pos,
                true,
                self.panel_waker.clone(),
            );
            return;
        }

        if dp.manifest.is_panel_mode() {
            self.leave_current_plugin();
            let dark_mode = self.effective_dark_mode();
            match PanelSession::spawn(
                &dp.manifest.id,
                &dp.manifest.name,
                &dp.exe_path,
                &dp.dir,
                &dp.manifest.permissions,
                initial_query,
                dark_mode,
                self.panel_waker.clone(),
            ) {
                Ok(sess) => {
                    self.mode = ViewMode::DynamicPlugin(idx);
                    self.sub_query = initial_query.to_string();
                    self.panel_last_query = initial_query.to_string();
                    self.panel_ui.reset_with_dark_mode(dark_mode);
                    self.panel_session = Some(sess);
                    self.want_focus_input = true;
                }
                Err(e) => self.show_toast(e),
            }
            return;
        }

        self.leave_current_plugin();
        self.mode = ViewMode::DynamicPlugin(idx);
        self.sub_query = initial_query.to_string();
        self.dynamic_last_query.clear();
        self.dynamic_items.clear();
        self.dynamic_selected = 0;
        self.run_dynamic_query(idx);
        self.want_focus_input = true;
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
        if let Some(mut sess) = self.panel_session.take() {
            sess.shutdown();
        }
        self.panel_ui.reset();
        self.panel_last_query.clear();
        self.mode = ViewMode::Home;
        self.sub_query.clear();
        self.query.clear();
        self.clipboard_payload = None;
        self.sel_row = 0;
        self.sel_col = 0;
        self.apps_expanded = false;
        self.invalidate_grid();
    }

    fn alloc_detached_window(&mut self) -> Window {
        let id = self.next_detached_id;
        self.next_detached_id += 1;
        Window::named(("rtools-detached", id))
    }

    fn detached_spawn_pos(&self, base_pos: Option<(f32, f32)>) -> Option<(f32, f32)> {
        let (x, y) = base_pos.or(self.last_known_pos)?;
        if self.detached_windows.is_empty() {
            Some((x, y))
        } else {
            let offset = ((self.detached_windows.len() as f32) * 26.0) % 130.0;
            Some((x + offset, y + offset))
        }
    }

    fn close_detached_by_plugin_id(&mut self, plugin_id: &str) {
        let mut i = 0;
        while i < self.detached_windows.len() {
            if self.detached_windows[i].plugin_id() == Some(plugin_id) {
                let removed = self.detached_windows.remove(i);
                self.pending_close_windows.push(removed.window);
                removed.shutdown();
            } else {
                i += 1;
            }
        }
    }

    /// Stops any host-managed sessions (main window or detached windows) for `plugin_id`.
    fn stop_plugin_instances(&mut self, plugin_id: &str) {
        self.close_detached_by_plugin_id(plugin_id);
        if let ViewMode::DynamicPlugin(idx) = self.mode
            && self
                .dynamic_plugins
                .get(idx)
                .is_some_and(|dp| dp.manifest.id == plugin_id)
        {
            self.leave_current_plugin();
        }
    }

    /// Switches to Store or Settings; if a detached HostCenter window is already open,
    /// activates that tab in the detached window and focuses it instead of duplicating.
    /// Returns `true` if handled by an existing detached window.
    fn enter_host_center(&mut self, tab: HostCenterTab, waker: Option<Waker>) -> bool {
        if let Some(dw) = self.detached_windows.iter_mut().find(|d| {
            matches!(d.content, DetachedContent::HostCenter { .. })
        }) {
            dw.content = DetachedContent::HostCenter { active_tab: tab };
            dw.want_focus = true;
            let win = dw.window;
            self.pending_focus_window = Some(win);
            self.leave_current_plugin();
            self.want_hide_window = true;
            if let Some(w) = waker {
                w.wake();
            }
            return true;
        }
        self.leave_current_plugin();
        self.mode = match tab {
            HostCenterTab::Store => ViewMode::Store,
            HostCenterTab::Settings => ViewMode::Settings,
        };
        false
    }

    /// Opens Plugin Marketplace or Settings Center directly in an independent detached window.
    fn open_host_center_detached(
        &mut self,
        tab: HostCenterTab,
        base_pos: Option<(f32, f32)>,
        hide_main: bool,
        waker: Option<Waker>,
    ) {
        if let Some(dw) = self.detached_windows.iter_mut().find(|d| {
            matches!(d.content, DetachedContent::HostCenter { .. })
        }) {
            dw.content = DetachedContent::HostCenter { active_tab: tab };
            dw.want_focus = true;
            let win = dw.window;
            self.pending_focus_window = Some(win);
            if hide_main {
                self.leave_current_plugin();
                self.want_hide_window = true;
            }
            if let Some(w) = waker {
                w.wake();
            }
            return;
        }

        let spawn_pos = self.detached_spawn_pos(base_pos);
        if hide_main {
            self.leave_current_plugin();
            self.want_hide_window = true;
        }

        let (title, icon_key) = match tab {
            HostCenterTab::Store => ("插件应用市场 - RTools", "store"),
            HostCenterTab::Settings => ("管理中心 - RTools", "settings"),
        };
        let window = self.alloc_detached_window();
        let mut opts = Options::new(title)
            .size(920, 640)
            .min_size(720, 480)
            .decorations(false)
            .resizable(true)
            .icon(icon_util::get_plugin_bitmap(icon_key));
        if let Some((x, y)) = spawn_pos {
            opts = opts.position(x, y);
        } else {
            opts = opts.centered();
        }
        self.pending_open_detached.push((window, opts));
        self.detached_windows.push(DetachedWindow {
            window,
            opened_seen: false,
            hwnd: None,
            hwnd_configured: false,
            pinned: false,
            want_focus: true,
            input_press_origin: None,
            toast: None,
            content: DetachedContent::HostCenter { active_tab: tab },
        });
        if let Some(w) = waker {
            w.wake();
        }
    }

    /// Launches any external plugin (`window`, `panel`, or `list`) directly in its own
    /// independent floating window.
    fn open_dynamic_plugin_detached(
        &mut self,
        idx: usize,
        initial_query: &str,
        feature_code: Option<&str>,
        base_pos: Option<(f32, f32)>,
        hide_main: bool,
        waker: Option<Waker>,
    ) {
        let Some(dp) = self.dynamic_plugins.get(idx).cloned() else {
            return;
        };
        if let Some(reason) = dp.manifest.incompatibility_reason(env!("CARGO_PKG_VERSION")) {
            self.show_toast(reason);
            return;
        }
        let pid = dp.manifest.id.clone();
        self.app_index.record_launch(&format!("dyn:{pid}"));

        if dp.manifest.is_window_mode() {
            match dp.launch_window(
                initial_query,
                feature_code,
                base_pos.or(self.last_known_pos),
                self.appearance_env_str(),
                self.accent_env_str(),
            ) {
                Ok(()) => {
                    if hide_main {
                        self.leave_current_plugin();
                        self.want_hide_window = true;
                    }
                }
                Err(e) => self.show_toast(e),
            }
            return;
        }

        let spawn_pos = self.detached_spawn_pos(base_pos);
        let icon = icon_util::get_plugin_bitmap_for(
            &dp.manifest.id,
            Some(&dp.dir),
            Some(&dp.manifest.icon),
        );

        if dp.manifest.is_panel_mode() {
            let dark_mode = self.effective_dark_mode();
            match PanelSession::spawn(
                &dp.manifest.id,
                &dp.manifest.name,
                &dp.exe_path,
                &dp.dir,
                &dp.manifest.permissions,
                initial_query,
                dark_mode,
                waker.clone().or_else(|| self.panel_waker.clone()),
            ) {
                Ok(session) => {
                    if hide_main {
                        self.leave_current_plugin();
                        self.want_hide_window = true;
                    }
                    let window = self.alloc_detached_window();
                    let mut opts = Options::new(format!("{} - RTools", dp.manifest.name))
                        .size(WINDOW_WIDTH, 600.0)
                        .min_size(640, 380)
                        .decorations(false)
                        .resizable(true)
                        .icon(icon);
                    if let Some((x, y)) = spawn_pos {
                        opts = opts.position(x, y);
                    } else {
                        opts = opts.centered();
                    }
                    self.pending_open_detached.push((window, opts));
                    self.detached_windows.push(DetachedWindow {
                        window,
                        opened_seen: false,
                        hwnd: None,
                        hwnd_configured: false,
                        pinned: false,
                        want_focus: true,
                        input_press_origin: None,
                        toast: None,
                        content: DetachedContent::Panel {
                            plugin_id: dp.manifest.id,
                            plugin_name: dp.manifest.name,
                            plugin_dir: dp.dir,
                            plugin_icon: dp.manifest.icon,
                            session,
                            panel_ui: PanelUiState::new_with_dark_mode(dark_mode),
                            sub_query: initial_query.to_string(),
                            last_query: initial_query.to_string(),
                        },
                    });
                    if let Some(w) = waker.or_else(|| self.panel_waker.clone()) {
                        w.wake();
                    }
                }
                Err(e) => self.show_toast(e),
            }
            return;
        }

        // JSON-RPC list plugin detached window
        let mut items = Vec::new();
        let mut toast = None;
        match dp.query(initial_query) {
            Ok(resp) => {
                items = resp.items;
                if let Some(m) = resp.message {
                    toast = Some((m, Instant::now() + Duration::from_secs(3)));
                }
            }
            Err(e) => {
                toast = Some((e, Instant::now() + Duration::from_secs(3)));
            }
        }
        if hide_main {
            self.leave_current_plugin();
            self.want_hide_window = true;
        }
        let window = self.alloc_detached_window();
        let mut opts = Options::new(format!("{} - RTools", dp.manifest.name))
            .size(760, 520)
            .min_size(560, 340)
            .decorations(false)
            .resizable(true)
            .icon(icon);
        if let Some((x, y)) = spawn_pos {
            opts = opts.position(x, y);
        } else {
            opts = opts.centered();
        }
        self.pending_open_detached.push((window, opts));
        self.detached_windows.push(DetachedWindow {
            window,
            opened_seen: false,
            hwnd: None,
            hwnd_configured: false,
            pinned: false,
            want_focus: true,
            input_press_origin: None,
            toast,
            content: DetachedContent::List {
                plugin: dp,
                sub_query: initial_query.to_string(),
                last_query: initial_query.to_string(),
                items,
                selected: 0,
            },
        });
        if let Some(w) = waker.or_else(|| self.panel_waker.clone()) {
            w.wake();
        }
    }

    /// Detaches the active view in the main window (any Panel/List plugin, Plugin Marketplace,
    /// or Settings Center) into its own independent floating window and hides the main window,
    /// preserving live session state with zero restart.
    fn detach_current_view(&mut self, current_pos: Option<(f32, f32)>, waker: Option<Waker>) {
        match self.mode {
            ViewMode::Home => {}
            ViewMode::Store => {
                self.open_host_center_detached(HostCenterTab::Store, current_pos, true, waker);
            }
            ViewMode::Settings => {
                self.open_host_center_detached(HostCenterTab::Settings, current_pos, true, waker);
            }
            ViewMode::DynamicPlugin(idx) => {
                let Some(dp) = self.dynamic_plugins.get(idx).cloned() else {
                    return;
                };
                let spawn_pos = self.detached_spawn_pos(current_pos);
                let icon = icon_util::get_plugin_bitmap_for(
                    &dp.manifest.id,
                    Some(&dp.dir),
                    Some(&dp.manifest.icon),
                );
                let sub_query = self.sub_query.clone();

                if let Some(session) = self.panel_session.take() {
                    // Move live PanelSession + PanelUiState directly with zero state loss
                    let pref_h = session
                        .view
                        .as_ref()
                        .and_then(|v| v.preferred_height)
                        .map(|h| h.clamp(420.0, 680.0))
                        .unwrap_or(600.0);
                    let panel_ui = std::mem::take(&mut self.panel_ui);
                    let last_query = std::mem::take(&mut self.panel_last_query);

                    self.leave_current_plugin();
                    self.want_hide_window = true;

                    let window = self.alloc_detached_window();
                    let mut opts = Options::new(format!("{} - RTools", dp.manifest.name))
                        .size(WINDOW_WIDTH, pref_h)
                        .min_size(640, 380)
                        .decorations(false)
                        .resizable(true)
                        .icon(icon);
                    if let Some((x, y)) = spawn_pos {
                        opts = opts.position(x, y);
                    } else {
                        opts = opts.centered();
                    }
                    self.pending_open_detached.push((window, opts));
                    self.detached_windows.push(DetachedWindow {
                        window,
                        opened_seen: false,
                        hwnd: None,
                        hwnd_configured: false,
                        pinned: false,
                        want_focus: true,
                        input_press_origin: None,
                        toast: None,
                        content: DetachedContent::Panel {
                            plugin_id: dp.manifest.id,
                            plugin_name: dp.manifest.name,
                            plugin_dir: dp.dir,
                            plugin_icon: dp.manifest.icon,
                            session,
                            panel_ui,
                            sub_query,
                            last_query,
                        },
                    });
                    if let Some(w) = waker.or_else(|| self.panel_waker.clone()) {
                        w.wake();
                    }
                } else {
                    // Move live List plugin items & query
                    let items = std::mem::take(&mut self.dynamic_items);
                    let last_query = std::mem::take(&mut self.dynamic_last_query);
                    let selected = self.dynamic_selected;

                    self.leave_current_plugin();
                    self.want_hide_window = true;

                    let window = self.alloc_detached_window();
                    let mut opts = Options::new(format!("{} - RTools", dp.manifest.name))
                        .size(760, 520)
                        .min_size(560, 340)
                        .decorations(false)
                        .resizable(true)
                        .icon(icon);
                    if let Some((x, y)) = spawn_pos {
                        opts = opts.position(x, y);
                    } else {
                        opts = opts.centered();
                    }
                    self.pending_open_detached.push((window, opts));
                    self.detached_windows.push(DetachedWindow {
                        window,
                        opened_seen: false,
                        hwnd: None,
                        hwnd_configured: false,
                        pinned: false,
                        want_focus: true,
                        input_press_origin: None,
                        toast: None,
                        content: DetachedContent::List {
                            plugin: dp,
                            sub_query,
                            last_query,
                            items,
                            selected,
                        },
                    });
                    if let Some(w) = waker.or_else(|| self.panel_waker.clone()) {
                        w.wake();
                    }
                }
            }
        }
    }

    fn is_main_focused(&self, ui_focused: Option<bool>) -> bool {
        if let Some(hwnd) = self.main_hwnd {
            win_util::is_hwnd_or_owned_foreground(hwnd)
        } else {
            ui_focused.unwrap_or(false)
        }
    }

    /// Evaluates auto-hide-on-blur for `Window::MAIN`.
    /// Returns `Some(wait)` if blur was observed during the brief post-show grace window so
    /// the caller can re-check once the grace period elapses (never swallowing the blur!).
    fn check_main_blur_auto_hide(
        &mut self,
        ui_focused: Option<bool>,
        fg_changed: bool,
    ) -> Option<Duration> {
        let focused_now = self.is_main_focused(ui_focused);
        if focused_now {
            if !self.was_window_focused {
                self.want_focus_input = true;
            }
            self.was_window_focused = true;
            return None;
        }

        if self.want_hide_window
            || !self.settings.auto_hide_on_blur
            || self.main_pinned
            || self.pending_force_focus
        {
            return None;
        }

        const BLUR_GRACE: Duration = Duration::from_millis(120);
        let elapsed = self.shown_at.map(|t| t.elapsed());

        if self.was_window_focused {
            match elapsed {
                Some(e) if e < BLUR_GRACE => {
                    // Keep `was_window_focused = true` so we hide immediately after grace expires!
                    return Some(BLUR_GRACE.saturating_sub(e) + Duration::from_millis(15));
                }
                _ => {
                    self.was_window_focused = false;
                    self.hidden_by_blur_at = Some(Instant::now());
                    self.want_hide_window = true;
                    return None;
                }
            }
        }

        // Fallback: even if focus never latched after show, hide if the user explicitly switched
        // foreground to another window (e.g. clicked desktop background) after initial settle.
        if fg_changed && elapsed.is_some_and(|e| e >= Duration::from_millis(450)) {
            self.hidden_by_blur_at = Some(Instant::now());
            self.want_hide_window = true;
        }
        None
    }

    fn sync_mouse_hook(&mut self, waker: Waker) {
        let mode = if self.settings.super_panel.enabled {
            self.settings.super_panel.trigger.to_hook_mode()
        } else {
            0
        };
        let ms = self.settings.super_panel.long_press_ms;
        let blocked = self.settings.super_panel.blocked_apps.clone();
        if let Some(ref hook) = self.mouse_hook {
            hook.update_config(mode, ms, blocked);
        } else if mode != 0 {
            self.mouse_hook = win_util::GlobalMouseHook::start(mode, ms, blocked, waker);
        }
    }

    fn resolve_safe_float_ball_pos(&self) -> Option<(f32, f32)> {
        if !self.cached_monitors.is_empty() {
            if let Some(pos) = self.settings.float_ball_pos
                && is_float_ball_pos_visible(pos, &self.cached_monitors)
            {
                return Some(pos);
            }
            return default_float_ball_pos(&self.cached_monitors);
        }

        // Cold-start fallback before the main window has rendered its first frame:
        // convert physical Win32 work area to logical pixels using desktop DPI scale.
        let (wx, wy, ww, wh) = win_util::cursor_monitor_work_area_logical()?;
        if let Some(pos) = self.settings.float_ball_pos
            && is_float_ball_pos_in_rect(pos, wx, wy, ww, wh)
        {
            return Some(pos);
        }
        Some(default_float_ball_pos_in_rect(wx, wy, ww, wh))
    }

    fn sync_float_ball_window(&mut self, app: &mut AppControl<'_>) {
        let fb = float_ball_window();
        let is_open = app.windows().contains(&fb);
        if self.settings.float_ball_enabled {
            if !is_open {
                self.float_ball = FloatBallState::new();
                let mut opts = Options::new("RTools 悬浮球")
                    .size(FLOAT_BALL_SIZE, FLOAT_BALL_SIZE)
                    .decorations(false)
                    .transparent(true)
                    .always_on_top(true)
                    .skip_taskbar(true)
                    .resizable(false)
                    .focused(false);
                if let Some((x, y)) = self.resolve_safe_float_ball_pos() {
                    opts = opts.position(x, y);
                }
                app.open_window(fb, opts);
            } else if !app.is_window_visible(fb) {
                app.show_window(fb);
            }
        } else if is_open {
            app.close_window(fb);
            let fbm = float_ball_menu_window();
            if app.windows().contains(&fbm) {
                app.close_window(fbm);
            }
        }
    }

    fn open_float_ball_menu_at(&mut self, app: &mut AppControl<'_>, bx: f32, by: f32) {
        let fbm = float_ball_menu_window();
        self.float_ball_menu.prepare_show((bx, by));
        if !app.windows().contains(&fbm) {
            let opts = Options::new("RTools 悬浮球菜单")
                .size(FLOAT_BALL_MENU_W, FLOAT_BALL_MENU_H)
                .decorations(false)
                .always_on_top(true)
                .skip_taskbar(true)
                .resizable(false);
            app.open_window(fbm, opts);
        } else {
            app.show_window(fbm);
            app.focus_window(fbm);
        }
    }

    fn restart_self(&mut self, app: &mut AppControl<'_>) {
        self.run_exit_cleanup();
        // Drop single-instance guard before spawning the replacement process so handoff succeeds cleanly
        self.instance = None;
        if let Ok(exe) = std::env::current_exe() {
            let _ = std::process::Command::new(exe)
                .arg("--restart-wait")
                .spawn();
        }
        app.quit();
    }

    fn open_super_panel_at(
        &mut self,
        app: &mut AppControl<'_>,
        screen_x: i32,
        screen_y: i32,
        fg_process: Option<String>,
    ) {
        let sp = super_panel_window();
        self.super_panel.prepare_show(screen_x, screen_y, fg_process);
        if !app.windows().contains(&sp) {
            let opts = Options::new("RTools 超级面板")
                .size(SUPER_PANEL_W, SUPER_PANEL_H)
                .decorations(false)
                .always_on_top(true)
                .skip_taskbar(true)
                .resizable(false);
            app.open_window(sp, opts);
        } else {
            app.show_window(sp);
            app.focus_window(sp);
        }
    }

    fn init_desktop_integrations(&mut self, app: &mut AppControl<'_>) {
        if self.desktop_initialized {
            return;
        }
        self.desktop_initialized = true;
        self.register_global_hotkey(app.waker());
        self.sync_mouse_hook(app.waker());
        self.fg_hook = win_util::GlobalForegroundHook::start(app.waker());
        self.sync_float_ball_window(app);
        self.want_sync_float_ball = false;
        self.want_sync_mouse_hook = false;

        // Auto-start plugins marked with "跟随主程序同时启动运行"
        let appearance = self.appearance_env_str();
        let accent = self.accent_env_str();
        for dp in &self.dynamic_plugins {
            if !self.settings.is_plugin_disabled(&dp.manifest.id)
                && self.settings.plugin_config(&dp.manifest.id).auto_start_with_app
                && dp.manifest.is_window_mode()
            {
                let _ = dp.launch_window("", None, None, appearance, accent);
            }
        }

        let icon = icon_util::generate_rtools_bitmap(32);
        if let Ok(tray) = Tray::new("io.rtools.launcher", &icon) {
            let menu = TrayMenu::new()
                .item(TrayItem::new("toggle", "显示 / 隐藏 RTools"))
                .item(TrayItem::new("super_panel", "打开超级面板"))
                .item(TrayItem::new("float_ball", "显示 / 隐藏悬浮球"))
                .separator()
                .item(TrayItem::new("settings", "管理中心与偏好设置…"))
                .item(TrayItem::new("store", "插件应用市场"))
                .item(TrayItem::new("rescan", "刷新系统应用索引"))
                .separator()
                .item(TrayItem::new("theme", "切换深色 / 浅色外观"))
                .separator()
                .item(TrayItem::new("restart", "重启 RTools"))
                .item(TrayItem::new("quit", "退出 RTools"));
            tray.set_tooltip("RTools · 轻量极速桌面启动器");
            tray.set_menu(&menu);
            tray.wake_with(app.waker());
            self.tray = Some(tray);
        }

        if let Some(ref inst) = self.instance {
            inst.wake_with(app.waker());
        }

        // Schedule non-blocking background update check shortly after boot (avoids cold-boot Wi-Fi race)
        if self.settings.auto_check_update {
            self.settings_view.next_auto_update_check = Instant::now() + Duration::from_secs(6);
        }

        // Auto cloud sync on startup when enabled
        if self.settings.cloud_sync.auto_sync
            && self.settings.cloud_sync.provider != CloudSyncProvider::Disabled
        {
            self.settings_view
                .trigger_cloud_sync(&self.settings, Some(app.waker()));
        }

        // Lightweight background wakeup timer so automatic host & plugin update checks run reliably even while hidden in tray
        let idle_waker = app.waker();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(6));
            idle_waker.wake();
            std::thread::sleep(Duration::from_secs(3));
            idle_waker.wake();
            loop {
                std::thread::sleep(Duration::from_secs(5 * 60));
                idle_waker.wake();
            }
        });
    }

    fn prepare_show_main(&mut self, app: &mut AppControl<'_>) {
        // Auto-reset: if hidden longer than configured delay, clear search query
        // and auto-return to the main search box.
        if let Some(hidden_at) = self.hidden_at.take() {
            let delay = self.settings.clear_query_delay_secs;
            if delay != u32::MAX && hidden_at.elapsed().as_secs() >= delay as u64 {
                if !matches!(self.mode, ViewMode::Home) {
                    self.leave_current_plugin();
                } else {
                    self.query.clear();
                    self.clipboard_payload = None;
                    self.sel_row = 0;
                    self.sel_col = 0;
                    self.apps_expanded = false;
                    self.invalidate_grid();
                }
            }
        }

        // Check for newly copied clipboard content (one-shot per clipboard change)
        self.try_capture_fresh_clipboard();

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
        app.show_window(Window::MAIN);
        app.focus_window(Window::MAIN);
        if let Some(hwnd) = self.main_hwnd
            && win_util::is_hwnd_visible(hwnd)
        {
            let _ = win_util::force_focus_hwnd(hwnd, self.main_pinned);
        }
        self.want_focus_input = true;
    }

    fn clear_ephemeral_clipboard_on_hide(&mut self) {
        if self.clipboard_payload.is_some() {
            self.clipboard_payload = None;
            self.sel_row = 0;
            self.sel_col = 0;
            self.invalidate_grid();
        }
    }

    fn persist_window_pos_if_dirty(&mut self) {
        if self.settings.window_place == WindowPlaceMode::RememberLast
            && self.settings.last_window_pos != self.last_saved_window_pos
        {
            self.last_saved_window_pos = self.settings.last_window_pos;
            let _ = self.settings.save();
        }
    }

    fn apply_kill_on_exit_if_needed(&mut self) {
        if let ViewMode::DynamicPlugin(idx) = self.mode
            && let Some(dp) = self.dynamic_plugins.get(idx)
            && self.settings.plugin_config(&dp.manifest.id).kill_on_exit
        {
            self.leave_current_plugin();
        }
    }

    fn perform_hide_main(&mut self, app: &mut AppControl<'_>, from_blur: bool) {
        self.want_hide_window = false;
        self.pending_force_focus = false;
        self.pending_blur_recheck_at = None;
        if !from_blur {
            self.hidden_by_blur_at = None;
        }
        self.hidden_at = Some(Instant::now());
        self.fade_in_start = None;
        self.was_window_focused = false;
        self.clear_ephemeral_clipboard_on_hide();
        self.apply_kill_on_exit_if_needed();
        if let Some(hwnd) = self.main_hwnd {
            win_util::hide_hwnd_now(hwnd);
            win_util::set_window_alpha(hwnd, 255, true);
        }
        app.hide_window(Window::MAIN);
        self.persist_window_pos_if_dirty();
    }

    fn hide_main_in_ui(&mut self, ui: &mut Ui<'_>) {
        self.want_hide_window = false;
        self.pending_force_focus = false;
        self.pending_blur_recheck_at = None;
        self.hidden_at = Some(Instant::now());
        self.fade_in_start = None;
        self.was_window_focused = false;
        self.clear_ephemeral_clipboard_on_hide();
        self.apply_kill_on_exit_if_needed();
        if let Some(hwnd) = self.main_hwnd {
            win_util::hide_hwnd_now(hwnd);
            win_util::set_window_alpha(hwnd, 255, true);
        }
        ui.hide_window();
        self.persist_window_pos_if_dirty();
    }

    fn run_exit_cleanup(&mut self) {
        self.persist_window_pos_if_dirty();
        if self.settings.cloud_sync.auto_sync
            && self.settings.cloud_sync.provider != CloudSyncProvider::Disabled
        {
            let _ = self.settings.save();
            let cfg = self.settings.cloud_sync.clone();
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(db::run_cloud_sync(&cfg));
            });
            let _ = rx.recv_timeout(Duration::from_millis(2500));
        }
    }

    fn render_main_detach_button(&mut self, ui: &mut Ui<'_>, waker: Option<Waker>) {
        let detach_resp = ui
            .button("")
            .icon(IconName::ExternalLink)
            .icon_only()
            .ghost()
            .small()
            .tooltip("分离为独立窗口 (Ctrl+D)")
            .response();
        if detach_resp.hovered() {
            ui.set_cursor(CursorIcon::Pointer);
        }
        if detach_resp.clicked() {
            self.detach_current_view(ui.window_position(), waker);
        }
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

    /// Rebuilds the cached `NavGrid` ONLY when query, clipboard payload, app index, settings, or expansion changes.
    fn ensure_nav_grid(&mut self) {
        let cols = self.settings.grid_cols.clamp(6, 10);
        let key = GridCacheKey {
            query: self.query.clone(),
            clipboard_payload: self.clipboard_payload.clone(),
            expanded: self.apps_expanded,
            app_version: self.app_index.version(),
            dynamic_version: self.dynamic_version,
            grid_cols: cols,
            disabled_sig: self.settings.disabled_plugins.clone(),
            pinned_sig: self.settings.pinned_items.clone(),
        };
        if self.grid_cache_valid && self.grid_cache_key == key {
            return;
        }
        self.grid_cache = self.compute_nav_grid(cols);
        self.grid_cache_key = key;
        self.grid_cache_valid = true;
    }

    /// Smart unified ranking engine:
    /// - Supports BOTH auto-captured clipboard chip (`clipboard_payload`) + optional filter (`query`),
    ///   AND direct typed/pasted input in `query`.
    /// - Evaluates every enabled external plugin's `ContentMatcher`s (`json_payload`, `ip_or_host_port`,
    ///   `hosts_rule`, `over_fallback`) and keyword tokens.
    fn compute_nav_grid(&self, cols: usize) -> NavGrid {
        let q = self.query.trim();
        let clip_opt = self.clipboard_payload.as_deref().map(str::trim).filter(|s| !s.is_empty());

        if q.is_empty() && clip_opt.is_none() {
            // Empty query & no clipboard chip: Section 1 = 常用推荐 (pinned first), Section 2 = 插件与工具
            let mut top_scored: Vec<(i32, GridAction)> = Vec::new();
            let mut seen_app_ids: std::collections::HashSet<String> =
                std::collections::HashSet::new();

            for (entry, score) in self.app_index.search("", 24) {
                let pin_key = format!("app:{}", entry.id);
                let pin_bonus = self
                    .settings
                    .pinned_items
                    .iter()
                    .position(|k| k == &pin_key)
                    .map(|idx| 6000 - (idx as i32 * 10))
                    .unwrap_or(0);
                seen_app_ids.insert(entry.id.clone());
                top_scored.push((score + pin_bonus, GridAction::App(entry)));
            }
            // Include pinned apps even if they have 0 launch count so far
            for (idx, pin_key) in self.settings.pinned_items.iter().enumerate() {
                if let Some(app_id) = pin_key.strip_prefix("app:")
                    && !seen_app_ids.contains(app_id)
                    && let Some(entry) = self.app_index.get_by_id(app_id)
                {
                    seen_app_ids.insert(entry.id.clone());
                    top_scored.push((6000 - (idx as i32 * 10), GridAction::App(entry)));
                }
            }

            for (i, dp) in self.dynamic_plugins.iter().enumerate() {
                if self.settings.is_plugin_disabled(&dp.manifest.id) {
                    continue;
                }
                let pin_key = format!("plugin:{}", dp.manifest.id);
                let pin_pos = self
                    .settings
                    .pinned_items
                    .iter()
                    .position(|k| k == &pin_key);
                let usage_key = format!("dyn:{}", dp.manifest.id);
                if pin_pos.is_some() || self.app_index.usage_count(&usage_key) > 0 {
                    let boost = self.app_index.usage_boost(&usage_key);
                    let pin_bonus = pin_pos.map(|idx| 6000 - (idx as i32 * 10)).unwrap_or(0);
                    top_scored.push((
                        boost + 120 + pin_bonus,
                        GridAction::DynamicPlugin {
                            index: i,
                            id: dp.manifest.id.clone(),
                            name: dp.manifest.name.clone(),
                            initial_query: String::new(),
                            feature_code: None,
                            badge_tag: None,
                        },
                    ));
                }
            }
            top_scored.sort_by(|a, b| b.0.cmp(&a.0));
            let primary_items: Vec<GridAction> = top_scored.into_iter().map(|(_, a)| a).collect();

            let mut secondary_items: Vec<GridAction> = Vec::new();
            for (i, dp) in self.dynamic_plugins.iter().enumerate() {
                if self.settings.is_plugin_disabled(&dp.manifest.id) {
                    continue;
                }
                secondary_items.push(GridAction::DynamicPlugin {
                    index: i,
                    id: dp.manifest.id.clone(),
                    name: dp.manifest.name.clone(),
                    initial_query: String::new(),
                    feature_code: None,
                    badge_tag: None,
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

        // Clipboard chip active (with optional `q` filter) OR non-empty typed `q`
        let payload_source = clip_opt.unwrap_or(q);
        let mut primary_scored: Vec<(i32, GridAction)> = Vec::new();
        let mut fallback_items: Vec<GridAction> = Vec::new();
        let mut matched_plugin_ids: Vec<String> = Vec::new();

        for (i, dp) in self.dynamic_plugins.iter().enumerate() {
            if self.settings.is_plugin_disabled(&dp.manifest.id) {
                continue;
            }
            let usage_boost = self.app_index.usage_boost(&format!("dyn:{}", dp.manifest.id));
            let matchers = dp.manifest.parsed_matchers();

            let mut content_best: Option<(i32, Option<&'static str>)> = None;
            let mut has_over_fallback = false;
            for matcher in &matchers {
                if *matcher == ContentMatcher::OverFallback {
                    has_over_fallback = true;
                    continue;
                }
                if let Some(ms) = matcher.match_score(payload_source) {
                    if content_best.is_none_or(|(best, _)| ms > best) {
                        content_best = Some((ms, matcher.badge_tag()));
                    }
                }
            }

            let filter_kw_score = if q.is_empty() {
                None
            } else {
                self.dynamic_tokens[i].score(q)
            };

            if let Some(clip) = clip_opt {
                // Clipboard-chip mode:
                // - If user hasn't typed a filter query, show all content-matched plugins in Primary
                //   and OverFallback plugins in Secondary.
                // - If user typed a filter query (e.g. "json" or "pulse"), filter by keyword score
                //   while still forwarding `clip` as `initial_query`!
                if !q.is_empty() {
                    if let Some(ks) = filter_kw_score {
                        matched_plugin_ids.push(dp.manifest.id.clone());
                        let tag = content_best.and_then(|(_, t)| t.map(str::to_string));
                        let fcode = dp
                            .manifest
                            .match_feature_cmd(q)
                            .map(|(_, f)| f.code.clone());
                        primary_scored.push((
                            ks + usage_boost + 90,
                            GridAction::DynamicPlugin {
                                index: i,
                                id: dp.manifest.id.clone(),
                                name: dp.manifest.name.clone(),
                                initial_query: clip.to_string(),
                                feature_code: fcode,
                                badge_tag: tag,
                            },
                        ));
                    }
                } else if let Some((cs, tag)) = content_best {
                    matched_plugin_ids.push(dp.manifest.id.clone());
                    primary_scored.push((
                        cs + usage_boost + 80,
                        GridAction::DynamicPlugin {
                            index: i,
                            id: dp.manifest.id.clone(),
                            name: dp.manifest.name.clone(),
                            initial_query: clip.to_string(),
                            feature_code: None,
                            badge_tag: tag.map(str::to_string),
                        },
                    ));
                } else if has_over_fallback {
                    fallback_items.push(GridAction::DynamicPlugin {
                        index: i,
                        id: dp.manifest.id.clone(),
                        name: dp.manifest.name.clone(),
                        initial_query: clip.to_string(),
                        feature_code: None,
                        badge_tag: Some("搜全盘".to_string()),
                    });
                }
            } else {
                // Normal typed/pasted query mode
                let feat_hit = dp.manifest.match_feature_cmd(q);
                if let Some((cs, tag)) = content_best
                    && cs >= filter_kw_score.unwrap_or(0)
                {
                    matched_plugin_ids.push(dp.manifest.id.clone());
                    primary_scored.push((
                        cs + usage_boost + 80,
                        GridAction::DynamicPlugin {
                            index: i,
                            id: dp.manifest.id.clone(),
                            name: dp.manifest.name.clone(),
                            initial_query: q.to_string(),
                            feature_code: None,
                            badge_tag: tag.map(str::to_string),
                        },
                    ));
                } else if let Some((fs, feat)) = feat_hit {
                    matched_plugin_ids.push(dp.manifest.id.clone());
                    let short_tag = if feat.explain.trim().is_empty() {
                        None
                    } else {
                        Some(truncate_chars(feat.explain.trim(), 6))
                    };
                    primary_scored.push((
                        fs + usage_boost + 85,
                        GridAction::DynamicPlugin {
                            index: i,
                            id: dp.manifest.id.clone(),
                            name: dp.manifest.name.clone(),
                            initial_query: String::new(),
                            feature_code: Some(feat.code.clone()),
                            badge_tag: short_tag,
                        },
                    ));
                } else if let Some(ks) = filter_kw_score {
                    matched_plugin_ids.push(dp.manifest.id.clone());
                    let plugin_priority = if ks >= 900 { 70 } else { 30 };
                    primary_scored.push((
                        ks + usage_boost + plugin_priority,
                        GridAction::DynamicPlugin {
                            index: i,
                            id: dp.manifest.id.clone(),
                            name: dp.manifest.name.clone(),
                            initial_query: String::new(),
                            feature_code: None,
                            badge_tag: None,
                        },
                    ));
                } else if has_over_fallback {
                    fallback_items.push(GridAction::DynamicPlugin {
                        index: i,
                        id: dp.manifest.id.clone(),
                        name: dp.manifest.name.clone(),
                        initial_query: q.to_string(),
                        feature_code: None,
                        badge_tag: Some("搜全盘".to_string()),
                    });
                }
            }
        }

        // Apps search: run on typed `q`, or on short single-line clipboard text
        let app_query = if !q.is_empty() {
            Some(q)
        } else if let Some(clip) = clip_opt
            && !clip.contains('\n')
            && clip.chars().count() <= 48
        {
            Some(clip)
        } else {
            None
        };
        if let Some(aq) = app_query {
            for (entry, score) in self.app_index.search(aq, 54) {
                primary_scored.push((score, GridAction::App(entry)));
            }
        }

        // Built-in host commands (Settings / Store / Rescan)
        if !q.is_empty() {
            if let Some(s) = self.settings_tokens.score(q) {
                primary_scored.push((s + 35, GridAction::OpenSettings));
            }
            if let Some(s) = self.store_tokens.score(q) {
                primary_scored.push((s + 35, GridAction::OpenStore));
            }
            if let Some(s) = self.rescan_tokens.score(q) {
                primary_scored.push((s + 20, GridAction::RescanApps));
            }
        }

        primary_scored.sort_by(|a, b| b.0.cmp(&a.0));
        let primary_items: Vec<GridAction> = primary_scored.into_iter().map(|(_, a)| a).collect();

        // Always keep Plugin Store handy in secondary row when not already in primary
        if !primary_items
            .iter()
            .any(|x| matches!(x, GridAction::OpenStore))
        {
            fallback_items.push(GridAction::OpenStore);
        }

        let _ = matched_plugin_ids;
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
            ViewMode::Settings => 600.0,
            ViewMode::Store => 600.0,
            ViewMode::DynamicPlugin(_) => self
                .panel_session
                .as_ref()
                .and_then(|s| s.view.as_ref())
                .and_then(|v| v.preferred_height)
                .map(|h| h.clamp(360.0, 660.0))
                .unwrap_or(576.0),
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
                if let Some((cx, cy)) = win_util::cursor_pos()
                    && let Some((target_x, target_y)) = compute_cursor_monitor_center_pos(
                        cx,
                        cy,
                        WINDOW_WIDTH,
                        &win_util::list_display_monitors(),
                        ui.monitors(),
                    )
                {
                    ui.set_window_position(target_x, target_y);
                    self.last_known_pos = Some((target_x, target_y));
                } else if let Some((mx, my, mw, mh)) = win_util::cursor_monitor_work_area() {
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
                    self.last_known_pos = Some((target_x, target_y));
                }
            }
            WindowPlaceMode::PrimaryCenter => {
                if let Some(m) = ui
                    .monitors()
                    .iter()
                    .find(|m| m.primary)
                    .or_else(|| ui.monitors().first())
                {
                    let area = m.work_area;
                    let target_x = area.x + ((area.w - WINDOW_WIDTH) * 0.5).max(16.0);
                    let target_y = area.y + (area.h * 0.18).clamp(48.0, 220.0);
                    ui.set_window_position(target_x, target_y);
                    self.last_known_pos = Some((target_x, target_y));
                }
            }
            WindowPlaceMode::RememberLast => {
                let monitors = ui.monitors();
                if let Some((lx, ly)) = self.settings.last_window_pos
                    && (monitors.is_empty()
                        || is_logical_rect_visible(
                            lx as f32,
                            ly as f32,
                            WINDOW_WIDTH,
                            self.last_window_height,
                            monitors,
                        ))
                {
                    ui.set_window_position(lx as f32, ly as f32);
                    self.last_known_pos = Some((lx as f32, ly as f32));
                } else if let Some(m) = monitors
                    .iter()
                    .find(|m| m.primary)
                    .or_else(|| monitors.first())
                {
                    let area = m.work_area;
                    let target_x = area.x + ((area.w - WINDOW_WIDTH) * 0.5).max(16.0);
                    let target_y = area.y + (area.h * 0.18).clamp(48.0, 220.0);
                    ui.set_window_position(target_x, target_y);
                    self.last_known_pos = Some((target_x, target_y));
                }
            }
        }
    }

    fn spawn_async_app_action<F>(&self, waker: Option<Waker>, action: F)
    where
        F: FnOnce() -> Result<(), String> + Send + 'static,
    {
        let tx = self.store_tx.clone();
        let wake = waker.or_else(|| self.panel_waker.clone());
        std::thread::spawn(move || {
            if let Err(e) = action() {
                let _ = tx.send(StoreBgEvent::LaunchError(e));
                if let Some(w) = wake {
                    w.wake();
                }
            }
        });
    }

    fn execute_grid_action(&mut self, action: GridAction, waker: Option<Waker>) {
        match action {
            GridAction::DynamicPlugin {
                index,
                initial_query,
                feature_code,
                ..
            } => {
                self.open_dynamic_plugin(index, &initial_query, feature_code.as_deref());
            }
            GridAction::App(entry) => {
                self.app_index.record_launch(&entry.id);
                self.query.clear();
                self.clipboard_payload = None;
                self.apps_expanded = false;
                self.sel_row = 0;
                self.sel_col = 0;
                self.invalidate_grid();
                win_util::allow_set_foreground_any();
                if let Some(hwnd) = self.main_hwnd {
                    win_util::hide_hwnd_now(hwnd);
                }
                self.want_hide_window = true;
                self.spawn_async_app_action(waker, move || entry.launch());
            }
            GridAction::OpenStore => {
                self.enter_host_center(HostCenterTab::Store, waker);
            }
            GridAction::OpenSettings => {
                self.enter_host_center(HostCenterTab::Settings, waker);
            }
            GridAction::RescanApps => {
                self.app_index.trigger_rescan(waker);
                self.show_toast("正在重新扫描系统与已安装应用…");
            }
        }
    }

    fn updatable_plugin_count(&self) -> usize {
        let Some(ref reg) = self.remote_registry else {
            return 0;
        };
        reg.plugins
            .iter()
            .filter(|e| {
                self.dynamic_plugins.iter().any(|d| {
                    d.manifest.id == e.id && store::is_newer_version(&d.manifest.version, &e.version)
                })
            })
            .count()
    }

    fn fetch_remote_registry(&mut self, waker: Option<Waker>, silent: bool) {
        if self.store_loading {
            return;
        }
        let _ = launcher_core::save_json("store_settings.json", &self.store_settings);
        let sources = self.store_settings.enabled_sources();
        let mirror = self.store_settings.mirror_prefix.clone();
        let tx = self.store_tx.clone();
        self.store_loading = true;
        self.store_last_checked = Some(Instant::now());
        self.store_idle_next_check = Instant::now() + Duration::from_secs(30 * 60);
        if !silent {
            self.store_status = format!("正在检查 {} 个插件仓库更新…", sources.len());
        }
        std::thread::spawn(move || {
            let res = store::fetch_multi_registries(&sources, &mirror);
            let _ = tx.send(StoreBgEvent::RegistryLoaded {
                silent,
                result: res,
            });
            if let Some(w) = waker {
                w.wake();
            }
        });
    }

    fn install_remote(&mut self, entry: RemotePluginEntry, waker: Option<Waker>) {
        if self.store_loading {
            return;
        }
        let mirror = self.store_settings.mirror_prefix.clone();
        let tx = self.store_tx.clone();
        let label = format!("正在下载 {} (v{})", entry.name, entry.version);
        self.store_loading = true;
        self.store_status = format!("{label}…");
        self.store_progress = Some(DownloadProgress {
            label: label.clone(),
            downloaded: 0,
            total: if entry.size_kb > 0 {
                Some(entry.size_kb * 1024)
            } else {
                None
            },
            step_index: 1,
            step_total: 1,
        });
        std::thread::spawn(move || {
            let progress_tx = tx.clone();
            let progress_waker = waker.clone();
            let res = store::install_remote_plugin_with_progress(
                &entry,
                &mirror,
                move |downloaded, total| {
                    let _ = progress_tx.send(StoreBgEvent::Progress(DownloadProgress {
                        label: label.clone(),
                        downloaded,
                        total,
                        step_index: 1,
                        step_total: 1,
                    }));
                    if let Some(ref w) = progress_waker {
                        w.wake();
                    }
                },
            );
            let _ = tx.send(StoreBgEvent::PluginInstalled(res));
            if let Some(w) = waker {
                w.wake();
            }
        });
    }

    fn batch_install_plugins(
        &mut self,
        entries: Vec<RemotePluginEntry>,
        action_label: &'static str,
        waker: Option<Waker>,
    ) {
        if entries.is_empty() || self.store_loading {
            return;
        }
        let mirror = self.store_settings.mirror_prefix.clone();
        let tx = self.store_tx.clone();
        let total = entries.len();
        self.store_loading = true;
        self.store_status = format!("正在批量{action_label} {total} 个插件…");
        self.store_progress = Some(DownloadProgress {
            label: format!("准备{action_label} {total} 个插件"),
            downloaded: 0,
            total: None,
            step_index: 1,
            step_total: total,
        });
        std::thread::spawn(move || {
            let mut succeeded = 0usize;
            let mut failed = Vec::new();
            for (idx, entry) in entries.into_iter().enumerate() {
                let step = idx + 1;
                let label = format!("正在{action_label} {} (v{})", entry.name, entry.version);
                let progress_tx = tx.clone();
                let progress_waker = waker.clone();
                match store::install_remote_plugin_with_progress(
                    &entry,
                    &mirror,
                    move |downloaded, total_bytes| {
                        let _ = progress_tx.send(StoreBgEvent::Progress(DownloadProgress {
                            label: label.clone(),
                            downloaded,
                            total: total_bytes,
                            step_index: step,
                            step_total: total,
                        }));
                        if let Some(ref w) = progress_waker {
                            w.wake();
                        }
                    },
                ) {
                    Ok(_) => succeeded += 1,
                    Err(e) => failed.push(format!("{}: {e}", entry.name)),
                }
            }
            let _ = tx.send(StoreBgEvent::BatchFinished {
                action_label,
                succeeded,
                failed,
            });
            if let Some(w) = waker {
                w.wake();
            }
        });
    }

    fn reload_dynamic_plugins(&mut self) {
        let active_dyn_id = match self.mode {
            ViewMode::DynamicPlugin(idx) => self
                .dynamic_plugins
                .get(idx)
                .map(|dp| dp.manifest.id.clone()),
            _ => None,
        };
        self.dynamic_plugins = store::load_installed_dynamic_plugins();
        self.dynamic_tokens = build_dynamic_tokens(&self.dynamic_plugins);
        self.dynamic_version += 1;
        // Re-bind active main-window dynamic plugin index after reload to prevent stale/OOB index
        if let Some(pid) = active_dyn_id {
            if let Some(new_idx) = self
                .dynamic_plugins
                .iter()
                .position(|d| d.manifest.id == pid)
            {
                self.mode = ViewMode::DynamicPlugin(new_idx);
            } else {
                self.leave_current_plugin();
            }
        }
        // Refresh cached plugin metadata in any detached List windows after hot-update
        for dw in &mut self.detached_windows {
            if let DetachedContent::List { plugin, .. } = &mut dw.content
                && let Some(fresh) = self
                    .dynamic_plugins
                    .iter()
                    .find(|d| d.manifest.id == plugin.manifest.id)
                    .cloned()
            {
                *plugin = fresh;
            }
        }
        self.invalidate_grid();
    }

    #[allow(clippy::too_many_arguments)]
    fn render_grid_tile(
        ui: &mut Ui<'_>,
        action: &GridAction,
        settings: &AppSettings,
        dynamic_plugins: &[InstalledDynamicPlugin],
        updatable_plugins: usize,
        selected: bool,
        tile_w: f32,
        waker: Option<Waker>,
        ctx_action: &mut Option<TileContextAction>,
    ) -> bool {
        let t = ui.theme();
        let dark = t.is_dark();

        let sel_bg = if dark {
            t.accent.alpha(0.24)
        } else {
            t.accent.alpha(0.14)
        };
        let hover_bg = if dark {
            Color::hex(0x313440)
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

        let pin_key = match action {
            GridAction::App(e) => Some(format!("app:{}", e.id)),
            GridAction::DynamicPlugin { id, .. } => Some(format!("plugin:{id}")),
            _ => None,
        };
        let is_pinned = pin_key.as_deref().is_some_and(|k| settings.is_pinned(k));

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
                let text = if is_pinned {
                    format!("★ {}", truncate_chars(&entry.name, 6))
                } else {
                    truncate_chars(&entry.name, 7)
                };
                ui.text(text)
                    .text_sm()
                    .text_color(label_color)
                    .text_align(Align::Center)
                    .truncate();
            }
            GridAction::DynamicPlugin {
                index,
                id,
                name,
                badge_tag,
                ..
            } => {
                let bmp = if let Some(dp) = dynamic_plugins.get(*index) {
                    icon_util::get_plugin_bitmap_for(
                        &dp.manifest.id,
                        Some(&dp.dir),
                        Some(&dp.manifest.icon),
                    )
                } else {
                    icon_util::get_plugin_bitmap(id)
                };
                ui.image(&bmp).size(36, 36);
                let label = if let Some(tag) = badge_tag {
                    format!("{}·{tag}", truncate_chars(name, 4))
                } else if is_pinned {
                    format!("★ {}", truncate_chars(name, 6))
                } else {
                    truncate_chars(name, 7)
                };
                ui.text(label)
                    .text_sm()
                    .text_color(label_color)
                    .text_align(Align::Center)
                    .truncate();
            }
            GridAction::OpenStore => {
                let bmp = icon_util::get_plugin_bitmap("store");
                ui.image(&bmp).size(36, 36);
                let label = if updatable_plugins > 0 {
                    format!("应用市场({updatable_plugins})")
                } else {
                    "插件应用市场".to_string()
                };
                ui.text(label)
                    .text_sm()
                    .text_color(if updatable_plugins > 0 && !selected {
                        t.accent
                    } else {
                        label_color
                    })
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

        // Native right-click context menu for apps and plugins
        match action {
            GridAction::App(entry) => {
                let pin_k = format!("app:{}", entry.id);
                let sp_kind = match &entry.target {
                    LaunchTarget::ShellPath(p) => Some(SuperPanelItemKind::LocalFile(p.clone())),
                    LaunchTarget::Command { exe, .. } => {
                        Some(SuperPanelItemKind::LocalFile(exe.clone()))
                    }
                    _ => None,
                };
                let sp_id = sp_kind
                    .as_ref()
                    .map(canonical_super_panel_item_id)
                    .unwrap_or_else(|| format!("sp:app:{}", entry.id));
                let in_sp = sp_kind
                    .as_ref()
                    .is_some_and(|k| contains_super_panel_kind(&settings.super_panel.items, k));

                ui.context_menu(&resp).children(|ui| {
                    let pin_label = if is_pinned {
                        "取消固定到\"搜索框\""
                    } else {
                        "固定到\"搜索框\""
                    };
                    if ui.menu_item(pin_label).icon(IconName::Pin).clicked() {
                        *ctx_action = Some(TileContextAction::TogglePinSearch {
                            key: pin_k.clone(),
                            name: entry.name.clone(),
                        });
                    }
                    if let Some(ref kind) = sp_kind {
                        let sp_label = if in_sp {
                            "从\"超级面板\"移除"
                        } else {
                            "固定到\"超级面板\""
                        };
                        if ui.menu_item(sp_label).icon(IconName::Star).clicked() {
                            *ctx_action = Some(TileContextAction::TogglePinSuperPanel {
                                id: sp_id.clone(),
                                title: entry.name.clone(),
                                kind: kind.clone(),
                            });
                        }
                    }
                    if entry.supports_reveal_location() || entry.supports_admin_launch() {
                        ui.menu_separator();
                    }
                    if entry.supports_reveal_location()
                        && ui
                            .menu_item("打开文件位置")
                            .icon(IconName::FolderOpen)
                            .clicked()
                    {
                        *ctx_action = Some(TileContextAction::RevealLocation(entry.clone()));
                    }
                    if entry.supports_admin_launch()
                        && ui
                            .menu_item("以管理员身份打开")
                            .icon(IconName::Shield)
                            .clicked()
                    {
                        *ctx_action = Some(TileContextAction::LaunchAsAdmin(entry.clone()));
                    }
                });
            }
            GridAction::DynamicPlugin {
                index,
                id,
                name,
                initial_query,
                feature_code,
                ..
            } => {
                let pin_k = format!("plugin:{id}");
                let sp_kind = SuperPanelItemKind::Plugin(id.clone());
                let sp_id = canonical_super_panel_item_id(&sp_kind);
                let in_sp = contains_super_panel_kind(&settings.super_panel.items, &sp_kind);

                ui.context_menu(&resp).children(|ui| {
                    if ui
                        .menu_item("在独立窗口中打开")
                        .icon(IconName::ExternalLink)
                        .clicked()
                    {
                        *ctx_action = Some(TileContextAction::OpenPluginDetached {
                            index: *index,
                            initial_query: initial_query.clone(),
                            feature_code: feature_code.clone(),
                        });
                    }
                    ui.menu_separator();
                    let pin_label = if is_pinned {
                        "取消固定到\"搜索框\""
                    } else {
                        "固定到\"搜索框\""
                    };
                    if ui.menu_item(pin_label).icon(IconName::Pin).clicked() {
                        *ctx_action = Some(TileContextAction::TogglePinSearch {
                            key: pin_k.clone(),
                            name: name.clone(),
                        });
                    }
                    let sp_label = if in_sp {
                        "从\"超级面板\"移除"
                    } else {
                        "固定到\"超级面板\""
                    };
                    if ui.menu_item(sp_label).icon(IconName::Star).clicked() {
                        *ctx_action = Some(TileContextAction::TogglePinSuperPanel {
                            id: sp_id.clone(),
                            title: name.clone(),
                            kind: SuperPanelItemKind::Plugin(id.clone()),
                        });
                    }
                    ui.menu_separator();
                    if ui.menu_item("关于插件应用").icon(IconName::Info).clicked() {
                        *ctx_action = Some(TileContextAction::AboutPlugin(id.clone()));
                    }
                    if ui
                        .menu_item("打开插件目录")
                        .icon(IconName::FolderOpen)
                        .clicked()
                    {
                        *ctx_action = Some(TileContextAction::OpenPluginDir(id.clone()));
                    }
                });
            }
            GridAction::OpenStore => {
                ui.context_menu(&resp).children(|ui| {
                    if ui
                        .menu_item("在独立窗口中打开")
                        .icon(IconName::ExternalLink)
                        .clicked()
                    {
                        *ctx_action = Some(TileContextAction::OpenStoreDetached);
                    }
                });
            }
            GridAction::OpenSettings => {
                ui.context_menu(&resp).children(|ui| {
                    if ui
                        .menu_item("在独立窗口中打开")
                        .icon(IconName::ExternalLink)
                        .clicked()
                    {
                        *ctx_action = Some(TileContextAction::OpenSettingsDetached);
                    }
                });
            }
            _ => {}
        }

        if resp.hovered() {
            ui.set_cursor(CursorIcon::Pointer);
        }
        resp.clicked()
    }

    fn apply_tile_context_action(&mut self, action: TileContextAction) {
        match action {
            TileContextAction::TogglePinSearch { key, name } => {
                let pinned = self.settings.toggle_pin(&key);
                let _ = self.settings.save();
                self.invalidate_grid();
                self.show_toast(if pinned {
                    format!("已将「{name}」固定到搜索框常用推荐")
                } else {
                    format!("已取消固定「{name}」")
                });
            }
            TileContextAction::TogglePinSuperPanel { id, title, kind } => {
                if let Some(pos) = self
                    .settings
                    .super_panel
                    .items
                    .iter()
                    .position(|it| super_panel_kind_eq(&it.kind, &kind) || it.id == id)
                {
                    self.settings.super_panel.items.remove(pos);
                    let _ = self.settings.save();
                    self.show_toast(format!("已从超级面板移除「{title}」"));
                } else {
                    self.settings.super_panel.items.push(SuperPanelItem {
                        id: canonical_super_panel_item_id(&kind),
                        title: title.clone(),
                        kind,
                    });
                    let _ = self.settings.save();
                    self.show_toast(format!("已将「{title}」固定到超级面板"));
                }
            }
            TileContextAction::RevealLocation(entry) => {
                if !entry.supports_reveal_location() {
                    self.show_toast("系统内置 UWP / URI 项无独立本地文件路径");
                } else {
                    win_util::allow_set_foreground_any();
                    if let Some(hwnd) = self.main_hwnd {
                        win_util::hide_hwnd_now(hwnd);
                    }
                    self.want_hide_window = true;
                    self.spawn_async_app_action(None, move || entry.reveal_location());
                }
            }
            TileContextAction::LaunchAsAdmin(entry) => {
                if !entry.supports_admin_launch() {
                    self.show_toast("此类型系统应用不支持以管理员身份单独启动");
                } else {
                    self.app_index.record_launch(&entry.id);
                    self.query.clear();
                    self.clipboard_payload = None;
                    self.apps_expanded = false;
                    self.sel_row = 0;
                    self.sel_col = 0;
                    self.invalidate_grid();
                    win_util::allow_set_foreground_any();
                    if let Some(hwnd) = self.main_hwnd {
                        win_util::hide_hwnd_now(hwnd);
                    }
                    self.want_hide_window = true;
                    self.spawn_async_app_action(None, move || entry.launch_as_admin());
                }
            }
            TileContextAction::OpenPluginDetached {
                index,
                initial_query,
                feature_code,
            } => {
                self.open_dynamic_plugin_detached(
                    index,
                    &initial_query,
                    feature_code.as_deref(),
                    self.last_known_pos,
                    true,
                    self.panel_waker.clone(),
                );
            }
            TileContextAction::OpenStoreDetached => {
                self.open_host_center_detached(
                    HostCenterTab::Store,
                    self.last_known_pos,
                    true,
                    self.panel_waker.clone(),
                );
            }
            TileContextAction::OpenSettingsDetached => {
                self.open_host_center_detached(
                    HostCenterTab::Settings,
                    self.last_known_pos,
                    true,
                    self.panel_waker.clone(),
                );
            }
            TileContextAction::AboutPlugin(pid) => {
                self.store_ui.select_plugin(pid);
                self.enter_host_center(HostCenterTab::Store, self.panel_waker.clone());
            }
            TileContextAction::OpenPluginDir(pid) => {
                if let Some(dp) = self.dynamic_plugins.iter().find(|d| d.manifest.id == pid) {
                    let _ = win_util::shell_open(&dp.dir.to_string_lossy());
                } else {
                    let _ = win_util::shell_open(&launcher_core::plugins_dir().to_string_lossy());
                }
            }
        }
    }

    fn render_home(&mut self, ui: &mut Ui<'_>, waker: Option<Waker>) {
        let mut clicked_action: Option<GridAction> = None;
        let mut ctx_action: Option<TileContextAction> = None;
        let sel_row = self.sel_row;
        let sel_col = self.sel_col;
        let has_input = !self.query.trim().is_empty() || self.clipboard_payload.is_some();
        let cols = self.settings.grid_cols.clamp(6, 10);
        let tile_w = ((WINDOW_WIDTH - 28.0 - (cols.saturating_sub(1) as f32) * 4.0) / cols as f32)
            .clamp(78.0, 108.0);
        let updatable_plugins = self.updatable_plugin_count();

        let primary_rows = self.grid_cache.primary_rows.clone();
        let secondary_rows = self.grid_cache.secondary_rows.clone();
        let total_primary = self.grid_cache.total_primary;

        ui.scroll().fill().children(|ui| {
            ui.column().w_fill().px(14).py(6).gap(10).children(|ui| {
                // Section 1: 匹配结果 / 常用推荐
                if !primary_rows.is_empty() {
                    ui.column().w_fill().gap(4).children(|ui| {
                        ui.row().w_fill().px(4).items_center().children(|ui| {
                            ui.text(if has_input { "匹配结果" } else { "常用推荐" })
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
                                        &self.settings,
                                        &self.dynamic_plugins,
                                        updatable_plugins,
                                        is_sel,
                                        tile_w,
                                        waker.clone(),
                                        &mut ctx_action,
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
                            ui.text(if has_input {
                                "更多匹配"
                            } else {
                                "插件与工具"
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
                                        &self.settings,
                                        &self.dynamic_plugins,
                                        updatable_plugins,
                                        is_sel,
                                        tile_w,
                                        waker.clone(),
                                        &mut ctx_action,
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

        if let Some(ca) = ctx_action {
            self.apply_tile_context_action(ca);
        } else if let Some(act) = clicked_action {
            self.execute_grid_action(act, waker);
        }
    }

    fn show_toast_in(&mut self, detached_win: Option<Window>, msg: impl Into<String>) {
        let m = msg.into();
        let dur = Self::toast_duration(&m);
        if let Some(win) = detached_win
            && let Some(dw) = self.detached_windows.iter_mut().find(|d| d.window == win)
        {
            dw.toast = Some((m, Instant::now() + dur));
            return;
        }
        self.show_toast(m);
    }

    fn render_store_body(&mut self, ui: &mut Ui<'_>, detached_win: Option<Window>) {
        let waker = Some(ui.waker());
        // Auto-check updates whenever opening Plugin Marketplace (with 60s cooldown)
        let should_auto_check = !self.store_loading
            && (self.remote_registry.is_none()
                || self
                    .store_last_checked
                    .is_none_or(|t| t.elapsed() >= Duration::from_secs(60)));
        if should_auto_check {
            self.fetch_remote_registry(waker.clone(), false);
        }

        let act = self.store_ui.render(
            ui,
            &mut self.settings,
            &self.avatar_bitmap,
            self.settings_view.has_app_update(),
            &self.dynamic_plugins,
            self.remote_registry.as_ref(),
            &mut self.store_settings,
            self.store_loading,
            &self.store_status,
            self.store_progress.as_ref(),
        );

        if act.fetch_registry {
            self.fetch_remote_registry(waker.clone(), false);
        }
        if act.save_store_settings {
            let _ = launcher_core::save_json("store_settings.json", &self.store_settings);
            self.show_toast_in(detached_win, "插件源配置已保存");
        }
        if act.reload_installed {
            self.reload_dynamic_plugins();
            self.show_toast_in(
                detached_win,
                format!("已加载 {} 个外部 Rust 插件", self.dynamic_plugins.len()),
            );
        }
        if let Some(entry) = act.install_entry {
            self.install_remote(entry, waker.clone());
        }
        if let Some(id) = act.uninstall_id
            && !self.store_loading
        {
            // Shut down any open main/detached sessions for this plugin first, then uninstall
            // in a background thread so process termination/wait never stalls the UI thread.
            self.stop_plugin_instances(&id);
            self.store_loading = true;
            self.store_status = format!("正在卸载插件 {id}…");
            let tx = self.store_tx.clone();
            let wake = waker.clone();
            let pid = id.clone();
            std::thread::spawn(move || {
                let res = store::uninstall_plugin(&pid);
                let _ = tx.send(StoreBgEvent::PluginUninstalled {
                    id: pid,
                    result: res,
                });
                if let Some(w) = wake {
                    w.wake();
                }
            });
        }
        if !act.batch_install.is_empty() {
            self.batch_install_plugins(act.batch_install, "安装", waker.clone());
        } else if !act.batch_update.is_empty() {
            self.batch_install_plugins(act.batch_update, "更新", waker.clone());
        }
        if let Some((idx, init_q)) = act.open_dynamic {
            if detached_win.is_some() {
                if let Some(dp) = self.dynamic_plugins.get(idx) {
                    let pid = dp.manifest.id.clone();
                    if dp.manifest.is_window_mode() || self.settings.plugin_config(&pid).auto_detach
                    {
                        self.open_dynamic_plugin_detached(
                            idx,
                            &init_q,
                            None,
                            ui.window_position(),
                            false,
                            waker.clone(),
                        );
                    } else {
                        self.open_dynamic_plugin(idx, &init_q, None);
                        if matches!(self.mode, ViewMode::DynamicPlugin(_)) {
                            self.want_show_main_from_panel = true;
                            ui.waker().wake();
                        }
                    }
                }
            } else {
                self.open_dynamic_plugin(idx, &init_q, None);
            }
            return;
        }
        if act.open_settings {
            self.settings_view.active_tab = SettingsTab::General;
            if let Some(win) = detached_win
                && let Some(dw) = self.detached_windows.iter_mut().find(|d| d.window == win)
            {
                dw.content = DetachedContent::HostCenter {
                    active_tab: HostCenterTab::Settings,
                };
            } else {
                self.mode = ViewMode::Settings;
            }
        } else if act.open_my_data {
            self.settings_view.active_tab = SettingsTab::MyData;
            self.settings_view.stats_dirty = true;
            if let Some(win) = detached_win
                && let Some(dw) = self.detached_windows.iter_mut().find(|d| d.window == win)
            {
                dw.content = DetachedContent::HostCenter {
                    active_tab: HostCenterTab::Settings,
                };
            } else {
                self.mode = ViewMode::Settings;
            }
        }
        if act.settings_changed {
            self.invalidate_grid();
        }
        if let Some(m) = act.toast {
            self.show_toast_in(detached_win, m);
        }
    }

    fn render_settings_body(
        &mut self,
        ui: &mut Ui<'_>,
        waker: Option<Waker>,
        detached_win: Option<Window>,
    ) {
        let act = self.settings_view.render(
            ui,
            &mut self.settings,
            &self.logo_bitmap,
            &self.avatar_bitmap,
            self.app_index.count(),
            self.app_index.is_scanning(),
            &self.dynamic_plugins,
            &self.store_settings.mirror_prefix,
            waker.clone(),
        );
        if act.avatar_reset {
            self.avatar_bitmap = icon_util::load_user_avatar_bitmap("");
            ui.request_repaint();
        }
        if act.hotkey_changed {
            self.want_hotkey_reload = true;
        }
        if act.theme_changed {
            ui.request_repaint();
        }
        if act.dirs_changed {
            self.app_index
                .set_custom_dirs(self.settings.custom_scan_dirs.clone(), waker.clone());
        }
        if act.local_launch_changed {
            self.app_index.set_local_launch(
                self.settings.local_launch_enabled,
                self.settings.local_launch_items.clone(),
                waker.clone(),
            );
            self.invalidate_grid();
        }
        if act.float_ball_changed {
            self.want_sync_float_ball = true;
            ui.waker().wake();
        }
        if act.reset_float_ball_pos {
            self.want_reset_float_ball_pos = true;
            ui.waker().wake();
        }
        if act.super_panel_changed {
            self.want_sync_mouse_hook = true;
            ui.waker().wake();
        }
        if act.preview_super_panel {
            let (cx, cy) = win_util::cursor_pos().unwrap_or((600, 400));
            self.want_open_super_panel = Some((cx, cy, None));
            ui.waker().wake();
        }
        if act.rescan_apps {
            self.app_index.trigger_rescan(waker.clone());
            self.show_toast_in(detached_win, "正在重新扫描系统与已安装应用…");
        }
        if act.plugins_toggled {
            self.invalidate_grid();
        }
        if let Some(pid) = act.open_store_plugin {
            self.store_ui.select_plugin(pid);
            if let Some(win) = detached_win
                && let Some(dw) = self.detached_windows.iter_mut().find(|d| d.window == win)
            {
                dw.content = DetachedContent::HostCenter {
                    active_tab: HostCenterTab::Store,
                };
            } else {
                self.mode = ViewMode::Store;
            }
        } else if act.open_store {
            self.store_ui.selected_plugin_id = None;
            if let Some(win) = detached_win
                && let Some(dw) = self.detached_windows.iter_mut().find(|d| d.window == win)
            {
                dw.content = DetachedContent::HostCenter {
                    active_tab: HostCenterTab::Store,
                };
            } else {
                self.mode = ViewMode::Store;
            }
        }
        if let Some(i) = act.open_dynamic {
            if detached_win.is_some() {
                if let Some(dp) = self.dynamic_plugins.get(i) {
                    let pid = dp.manifest.id.clone();
                    if dp.manifest.is_window_mode() || self.settings.plugin_config(&pid).auto_detach
                    {
                        self.open_dynamic_plugin_detached(
                            i,
                            "",
                            None,
                            ui.window_position(),
                            false,
                            waker.clone(),
                        );
                    } else {
                        self.open_dynamic_plugin(i, "", None);
                        if matches!(self.mode, ViewMode::DynamicPlugin(_)) {
                            self.want_show_main_from_panel = true;
                            ui.waker().wake();
                        }
                    }
                }
            } else {
                self.open_dynamic_plugin(i, "", None);
            }
        }
        if act.copied_text {
            self.pending_sync_clip_seq = true;
            ui.waker().wake();
        }
        if let Some(m) = act.toast {
            self.show_toast_in(detached_win, m);
        }
    }

    fn apply_panel_effects(&mut self, effects: Vec<PanelEffect>, ui: &mut Ui<'_>) {
        for eff in effects {
            if let Some(msg) = eff.toast {
                self.show_toast(msg);
            }
            if let Some(text) = eff.copy_text {
                ui.copy_text(&text);
                self.pending_sync_clip_seq = true;
                ui.waker().wake();
            }
            if let Some(url) = eff.open_url
                && let Err(e) = win_util::shell_open_url_safe(&url)
            {
                self.show_toast(e);
            }
            if let Some(path) = eff.reveal_path {
                let _ = win_util::reveal_in_explorer(&path);
            }
            if let Some(sq) = eff.set_sub_query {
                self.sub_query = sq.clone();
                self.panel_last_query = sq;
            }
            if eff.toggle_theme {
                self.toggle_appearance_mode();
            }
            if eff.close_plugin {
                self.leave_current_plugin();
                self.want_focus_input = true;
            }
            if eff.hide_window {
                self.want_hide_window = true;
            }
        }
    }

    fn render_dynamic_plugin(&mut self, idx: usize, ui: &mut Ui<'_>) {
        if self.panel_session.is_some() {
            if self.sub_query != self.panel_last_query {
                self.panel_last_query = self.sub_query.clone();
                if let Some(ref mut sess) = self.panel_session {
                    sess.send(&HostToPanelMsg::QueryChange {
                        query: self.sub_query.clone(),
                    });
                }
            }

            let view_opt = self.panel_session.as_ref().and_then(|s| s.view.clone());
            let err_opt = self
                .panel_session
                .as_ref()
                .and_then(|s| s.last_error.clone());

            if let Some(view) = view_opt {
                let mut outgoing = Vec::new();
                self.panel_ui.render(ui, &view, &mut outgoing);
                if let Some(ref mut sess) = self.panel_session {
                    for msg in outgoing {
                        sess.send(&msg);
                    }
                }
            } else if let Some(err) = err_opt {
                ui.column().fill().p(28).gap(8).items_center().children(|ui| {
                    ui.text("轻量插件运行异常").font_semibold();
                    ui.text(err).text_sm().muted();
                });
            } else {
                ui.column().fill().p(32).gap(10).items_center().children(|ui| {
                    ui.spinner();
                    ui.text("正在加载轻量插件…").text_sm().muted();
                });
            }
            return;
        }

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
                        self.pending_sync_clip_seq = true;
                        ui.waker().wake();
                    }
                    if let Some(u) = resp.open_url
                        && let Err(e) = win_util::shell_open_url_safe(&u)
                    {
                        self.show_toast(e);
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
        // Keep theme & appearance synced across all detached windows even while main window is hidden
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

        let waker = Some(ui.waker());
        let mut close_me = false;
        let mut toggle_theme_req = false;
        let cur_win = match self.detached_windows.get(win_idx) {
            Some(dw) => dw.window,
            None => return,
        };

        // First-frame Win32 polish: Win11 rounded corners while KEEPING taskbar presence
        if let Some(dw) = self.detached_windows.get_mut(win_idx) {
            if !dw.hwnd_configured
                && let Some(hwnd) = extract_hwnd(ui)
            {
                dw.hwnd = Some(hwnd);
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
        } else {
            return;
        }

        // Branch 1: Detached HostCenter (Plugin Marketplace & Settings Center)
        let host_tab = match self.detached_windows[win_idx].content {
            DetachedContent::HostCenter { active_tab } => Some(active_tab),
            _ => None,
        };
        if let Some(mut active_tab) = host_tab {
            let t = ui.theme();
            let pill_bg = if t.is_dark() {
                Color::hex(0x303036)
            } else {
                t.muted
            };
            let active_pill = if t.is_dark() {
                Color::hex(0x45454e)
            } else {
                t.background
            };
            let upd_plugins = self.updatable_plugin_count();
            let plugin_total = self
                .remote_registry
                .as_ref()
                .map_or(self.dynamic_plugins.len(), |r| r.plugins.len());
            let mut pinned = self.detached_windows[win_idx].pinned;
            let mut input_press_origin = self.detached_windows[win_idx].input_press_origin;
            let mut want_focus = self.detached_windows[win_idx].want_focus;
            let is_maximized = ui.window_maximized();

            ui.column()
                .fill()
                .bg(t.background)
                .bordered()
                .children(|ui| {
                    // Frameless draggable top bar
                    ui.row()
                        .w_fill()
                        .h(52)
                        .px(14)
                        .gap(8)
                        .items_center()
                        .bg(t.surface)
                        .drag_window()
                        .children(|ui| {
                            // Switcher capsule: [管理中心 | 插件应用市场]
                            ui.row()
                                .h(34)
                                .px(4)
                                .gap(2)
                                .rounded_full()
                                .bg(pill_bg)
                                .items_center()
                                .children(|ui| {
                                    let is_settings = active_tab == HostCenterTab::Settings;
                                    let mut mgmt_row = ui
                                        .row()
                                        .h(28)
                                        .px(10)
                                        .gap(6)
                                        .rounded_full()
                                        .items_center();
                                    if is_settings {
                                        mgmt_row = mgmt_row.bg(active_pill);
                                    } else {
                                        mgmt_row = mgmt_row.hover(|s| s.bg(active_pill.alpha(0.7)));
                                    }
                                    let (_, mgmt_resp) =
                                        mgmt_row.children_with_response(|ui| {
                                            ui.image(&self.logo_bitmap).size(18, 18);
                                            if is_settings {
                                                ui.text("管理中心").text_sm().font_semibold();
                                            } else {
                                                ui.text("管理中心").text_sm().font_medium();
                                            }
                                        });
                                    if mgmt_resp.hovered() {
                                        ui.set_cursor(CursorIcon::Pointer);
                                    }
                                    if mgmt_resp.clicked() {
                                        active_tab = HostCenterTab::Settings;
                                    }

                                    let is_store = active_tab == HostCenterTab::Store;
                                    let mut store_row = ui
                                        .row()
                                        .h(28)
                                        .px(10)
                                        .gap(6)
                                        .rounded_full()
                                        .items_center();
                                    if is_store {
                                        store_row = store_row.bg(active_pill);
                                    } else {
                                        store_row =
                                            store_row.hover(|s| s.bg(active_pill.alpha(0.7)));
                                    }
                                    let (_, store_resp) =
                                        store_row.children_with_response(|ui| {
                                            if is_store {
                                                ui.text("插件应用市场").text_sm().font_semibold();
                                            } else {
                                                ui.text("插件应用市场").text_sm().muted();
                                            }
                                            if upd_plugins > 0 {
                                                ui.badge(format_args!("{upd_plugins}")).primary();
                                            }
                                        });
                                    if store_resp.hovered() {
                                        ui.set_cursor(CursorIcon::Pointer);
                                    }
                                    if store_resp.clicked() {
                                        active_tab = HostCenterTab::Store;
                                    }
                                });

                            if active_tab == HostCenterTab::Store {
                                let search_ph = format!("搜索 {plugin_total} 款插件应用...");
                                let prev_sq = self.store_ui.search_query.clone();
                                let input_w =
                                    estimate_input_width(&self.store_ui.search_query, 190.0, 360.0);
                                let resp = ui
                                    .text_input(&mut self.store_ui.search_query)
                                    .placeholder(search_ph)
                                    .unframed()
                                    .w(input_w)
                                    .response();
                                handle_input_drag(ui, &resp, &mut input_press_origin);
                                if want_focus {
                                    ui.focus(&resp);
                                    want_focus = false;
                                }
                                if self.store_ui.search_query != prev_sq
                                    && !self.store_ui.search_query.trim().is_empty()
                                {
                                    self.store_ui.selected_plugin_id = None;
                                }
                            } else {
                                want_focus = false;
                            }

                            // Dedicated blank drag handle filling remaining title bar width
                            ui.row().w_fill().h_fill().drag_window().children(|_| {});

                            render_detached_window_controls(
                                ui,
                                &mut pinned,
                                is_maximized,
                                &mut close_me,
                            );
                        });

                    ui.separator();

                    match active_tab {
                        HostCenterTab::Store => {
                            self.render_store_body(ui, Some(cur_win));
                        }
                        HostCenterTab::Settings => {
                            self.render_settings_body(ui, waker.clone(), Some(cur_win));
                        }
                    }

                    let toast_msg = self
                        .detached_windows
                        .iter()
                        .find(|d| d.window == cur_win)
                        .and_then(|d| d.toast.as_ref().map(|(m, _)| m.clone()));
                    if let Some(ref msg) = toast_msg {
                        let is_err = msg.starts_with('✗') || msg.contains("失败") || msg.contains("错误");
                        ui.separator();
                        ui.row().w_fill().px(14).py(6).bg_muted().children(|ui| {
                            if is_err {
                                ui.text(msg).text_sm().font_medium().text_color(t.danger);
                            } else {
                                ui.text(msg).text_sm().font_medium();
                            }
                        });
                    }
                });

            if let Some(pos) = self.detached_windows.iter().position(|d| d.window == cur_win) {
                let dw = &mut self.detached_windows[pos];
                dw.pinned = pinned;
                dw.input_press_origin = input_press_origin;
                dw.want_focus = want_focus;
                if let DetachedContent::HostCenter { active_tab: cur } = dw.content
                    && cur != active_tab
                    && active_tab != host_tab.unwrap()
                {
                    dw.content = DetachedContent::HostCenter { active_tab };
                }
                if close_me {
                    let removed = self.detached_windows.remove(pos);
                    removed.shutdown();
                    ui.close_window();
                }
            }
            return;
        }

        // Branch 2: Detached Panel / List plugin
        let mut copied_clip = false;
        {
            let dw = &mut self.detached_windows[win_idx];

            // Pre-frame polling & keyboard capture
            match &mut dw.content {
                DetachedContent::Panel {
                    session,
                    sub_query,
                    last_query,
                    ..
                } => {
                    let effects = session.poll();
                    for eff in effects {
                        if let Some(msg) = eff.toast {
                            dw.toast = Some((msg, Instant::now() + Duration::from_secs(3)));
                        }
                        if let Some(text) = eff.copy_text {
                            ui.copy_text(&text);
                            copied_clip = true;
                        }
                        if let Some(url) = eff.open_url
                            && let Err(e) = win_util::shell_open_url_safe(&url)
                        {
                            dw.toast = Some((e, Instant::now() + Self::toast_duration("✗")));
                        }
                        if let Some(path) = eff.reveal_path {
                            let _ = win_util::reveal_in_explorer(&path);
                        }
                        if let Some(sq) = eff.set_sub_query {
                            *sub_query = sq.clone();
                            *last_query = sq;
                        }
                        if eff.toggle_theme {
                            toggle_theme_req = true;
                        }
                        if eff.close_plugin {
                            close_me = true;
                        }
                    }
                    if let Some(view) = session.view.clone()
                        && !view.capture_keys.is_empty()
                    {
                        let mut key_msgs = Vec::new();
                        PanelUiState::capture_pre_input_keys(ui, &view, &mut key_msgs);
                        for m in key_msgs {
                            session.send(&m);
                        }
                    }
                }
                DetachedContent::List {
                    plugin,
                    items,
                    selected,
                    ..
                } => {
                    if !items.is_empty() {
                        if ui.take_key(Key::Down) {
                            *selected = (*selected + 1).min(items.len() - 1);
                        }
                        if ui.take_key(Key::Up) {
                            *selected = selected.saturating_sub(1);
                        }
                        if ui.take_key(Key::Enter)
                            && let Some(item) = items.get(*selected).cloned()
                        {
                            match plugin.execute(&item.id, &item.payload) {
                                Ok(resp) => {
                                    if let Some(c) = resp.copy_text {
                                        ui.copy_text(&c);
                                        copied_clip = true;
                                    }
                                    if let Some(u) = resp.open_url
                                        && let Err(e) = win_util::shell_open_url_safe(&u)
                                    {
                                        dw.toast = Some((
                                            e,
                                            Instant::now() + Self::toast_duration("✗"),
                                        ));
                                    }
                                    if let Some(m) = resp.message {
                                        dw.toast =
                                            Some((m, Instant::now() + Duration::from_secs(3)));
                                    }
                                }
                                Err(e) => {
                                    dw.toast = Some((e, Instant::now() + Duration::from_secs(3)));
                                }
                            }
                        }
                    }
                }
                DetachedContent::HostCenter { .. } => unreachable!(),
            }

            let t = ui.theme();
            let is_maximized = ui.window_maximized();

            ui.column()
                .fill()
                .bg(t.background)
                .bordered()
                .children(|ui| {
                    // Frameless draggable title bar
                    ui.row()
                        .w_fill()
                        .h(48)
                        .px(12)
                        .gap(10)
                        .items_center()
                        .bg(t.surface)
                        .drag_window()
                        .children(|ui| {
                            match &mut dw.content {
                                DetachedContent::Panel {
                                    plugin_id,
                                    plugin_name,
                                    plugin_dir,
                                    plugin_icon,
                                    session,
                                    sub_query,
                                    ..
                                } => {
                                    let bmp = icon_util::get_plugin_bitmap_for(
                                        plugin_id,
                                        Some(plugin_dir),
                                        Some(plugin_icon),
                                    );
                                    ui.image(&bmp).size(24, 24);
                                    ui.text(plugin_name.as_str()).font_semibold();

                                    let uses_sub = session
                                        .view
                                        .as_ref()
                                        .is_some_and(|v| v.uses_sub_input);
                                    if uses_sub {
                                        let ph = session
                                            .view
                                            .as_ref()
                                            .map(|v| v.sub_input_placeholder.clone())
                                            .filter(|s| !s.is_empty())
                                            .unwrap_or_else(|| "输入关键词过滤…".to_string());
                                        let input_w =
                                            estimate_input_width(sub_query, 170.0, 360.0);
                                        let resp = ui
                                            .text_input(sub_query)
                                            .placeholder(ph)
                                            .small()
                                            .w(input_w)
                                            .response();
                                        handle_input_drag(ui, &resp, &mut dw.input_press_origin);
                                        if dw.want_focus {
                                            ui.focus(&resp);
                                            dw.want_focus = false;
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
                                        dw.want_focus = false;
                                        ui.row().w_fill().h_fill().drag_window().children(|_| {});
                                    }
                                }
                                DetachedContent::List {
                                    plugin, sub_query, ..
                                } => {
                                    let bmp = icon_util::get_plugin_bitmap_for(
                                        &plugin.manifest.id,
                                        Some(&plugin.dir),
                                        Some(&plugin.manifest.icon),
                                    );
                                    ui.image(&bmp).size(24, 24);
                                    ui.text(&plugin.manifest.name).font_semibold();
                                    let input_w = estimate_input_width(sub_query, 180.0, 380.0);
                                    let resp = ui
                                        .text_input(sub_query)
                                        .placeholder("输入关键词过滤…")
                                        .small()
                                        .w(input_w)
                                        .response();
                                    handle_input_drag(ui, &resp, &mut dw.input_press_origin);
                                    if dw.want_focus {
                                        ui.focus(&resp);
                                        dw.want_focus = false;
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
                                }
                                DetachedContent::HostCenter { .. } => unreachable!(),
                            }

                            render_detached_window_controls(
                                ui,
                                &mut dw.pinned,
                                is_maximized,
                                &mut close_me,
                            );
                        });

                    ui.separator();

                    // Plugin body
                    match &mut dw.content {
                        DetachedContent::Panel {
                            session,
                            panel_ui,
                            sub_query,
                            last_query,
                            ..
                        } => {
                            if *sub_query != *last_query {
                                *last_query = sub_query.clone();
                                session.send(&HostToPanelMsg::QueryChange {
                                    query: sub_query.clone(),
                                });
                            }
                            let view_opt = session.view.clone();
                            let err_opt = session.last_error.clone();
                            if let Some(view) = view_opt {
                                let mut outgoing = Vec::new();
                                panel_ui.render(ui, &view, &mut outgoing);
                                for msg in outgoing {
                                    session.send(&msg);
                                }
                            } else if let Some(err) = err_opt {
                                ui.column()
                                    .fill()
                                    .p(28)
                                    .gap(8)
                                    .items_center()
                                    .children(|ui| {
                                        ui.text("轻量插件运行异常").font_semibold();
                                        ui.text(err).text_sm().muted();
                                    });
                            } else {
                                ui.column()
                                    .fill()
                                    .p(32)
                                    .gap(10)
                                    .items_center()
                                    .children(|ui| {
                                        ui.spinner();
                                        ui.text("正在加载轻量插件…").text_sm().muted();
                                    });
                            }
                        }
                        DetachedContent::List {
                            plugin,
                            sub_query,
                            last_query,
                            items,
                            selected,
                        } => {
                            if *sub_query != *last_query {
                                *last_query = sub_query.clone();
                                match plugin.query(sub_query) {
                                    Ok(resp) => {
                                        *items = resp.items;
                                        *selected = 0;
                                        if let Some(m) = resp.message {
                                            dw.toast =
                                                Some((m, Instant::now() + Duration::from_secs(3)));
                                        }
                                    }
                                    Err(e) => {
                                        items.clear();
                                        dw.toast =
                                            Some((e, Instant::now() + Duration::from_secs(3)));
                                    }
                                }
                            }

                            if items.is_empty() {
                                ui.column().fill().p(28).items_center().children(|ui| {
                                    ui.text("在顶部输入框键入内容以调用此插件").muted();
                                });
                            } else {
                                let items_snap = items.clone();
                                let sel = *selected;
                                let mut clicked_idx: Option<usize> = None;
                                ui.list(items_snap.len())
                                    .row_height(46)
                                    .fill()
                                    .show(|ui, i| {
                                        let item = &items_snap[i];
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
                                    && let Some(item) = items.get(ci).cloned()
                                {
                                    match plugin.execute(&item.id, &item.payload) {
                                        Ok(resp) => {
                                            if let Some(c) = resp.copy_text {
                                                ui.copy_text(&c);
                                                copied_clip = true;
                                            }
                                            if let Some(u) = resp.open_url
                                                && let Err(e) = win_util::shell_open_url_safe(&u)
                                            {
                                                dw.toast = Some((
                                                    e,
                                                    Instant::now() + Self::toast_duration("✗"),
                                                ));
                                            }
                                            if let Some(m) = resp.message {
                                                dw.toast = Some((
                                                    m,
                                                    Instant::now() + Duration::from_secs(3),
                                                ));
                                            }
                                        }
                                        Err(e) => {
                                            dw.toast =
                                                Some((e, Instant::now() + Duration::from_secs(3)));
                                        }
                                    }
                                }
                            }
                        }
                        DetachedContent::HostCenter { .. } => unreachable!(),
                    }

                    if let Some((ref msg, _)) = dw.toast {
                        ui.separator();
                        ui.row().w_fill().px(14).py(6).bg_muted().children(|ui| {
                            ui.text(msg).text_sm().font_medium();
                        });
                    }
                });
        }

        if copied_clip {
            self.pending_sync_clip_seq = true;
            ui.waker().wake();
        }
        if toggle_theme_req {
            self.toggle_appearance_mode();
        }
        if close_me {
            let removed = self.detached_windows.remove(win_idx);
            removed.shutdown();
            ui.close_window();
        }
    }
}

fn render_detached_window_controls(
    ui: &mut Ui<'_>,
    pinned: &mut bool,
    is_maximized: bool,
    close_me: &mut bool,
) {
    let pin_btn = ui
        .button("")
        .icon(IconName::Pin)
        .icon_only()
        .small()
        .tooltip(if *pinned { "取消置顶" } else { "窗口置顶" });
    let pin_resp = if *pinned {
        pin_btn.primary().response()
    } else {
        pin_btn.ghost().response()
    };
    if pin_resp.hovered() {
        ui.set_cursor(CursorIcon::Pointer);
    }
    if pin_resp.clicked() {
        *pinned = !*pinned;
        ui.set_always_on_top(*pinned);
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

    let max_resp = ui
        .button("")
        .icon(if is_maximized {
            IconName::WindowRestore
        } else {
            IconName::WindowMaximize
        })
        .icon_only()
        .ghost()
        .small()
        .tooltip(if is_maximized { "还原窗口" } else { "最大化" })
        .response();
    if max_resp.hovered() {
        ui.set_cursor(CursorIcon::Pointer);
    }
    if max_resp.clicked() {
        ui.set_window_maximized(!is_maximized);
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
        *close_me = true;
    }
}

impl App for RToolsApp {
    fn close_requested(&mut self, window: Window) -> bool {
        if window == float_ball_window() {
            self.settings.float_ball_enabled = false;
            let _ = self.settings.save();
            return true;
        }
        if window == super_panel_window() {
            return true;
        }
        if let Some(pos) = self.detached_windows.iter().position(|d| d.window == window) {
            let removed = self.detached_windows.remove(pos);
            removed.shutdown();
            return true;
        }
        if window == Window::MAIN {
            self.run_exit_cleanup();
        }
        true
    }

    fn update(&mut self, app: &mut AppControl<'_>) {
        if self.pending_sync_clip_seq {
            self.pending_sync_clip_seq = false;
            self.last_consumed_clip_seq = win_util::clipboard_sequence_number();
        }
        self.init_desktop_integrations(app);
        self.app_index.poll_auto_refresh(Some(app.waker()));

        if self.want_hotkey_reload || self.registered_hotkey != self.settings.hotkey {
            self.want_hotkey_reload = false;
            self.register_global_hotkey(app.waker());
        }
        if self.want_sync_mouse_hook {
            self.want_sync_mouse_hook = false;
            self.sync_mouse_hook(app.waker());
        }
        if self.want_sync_float_ball {
            self.want_sync_float_ball = false;
            self.sync_float_ball_window(app);
        }
        if self.want_reset_float_ball_pos {
            self.want_reset_float_ball_pos = false;
            self.settings.float_ball_pos = None;
            let _ = self.settings.save();
            self.float_ball.request_reset_position();
            if self.settings.float_ball_enabled {
                let fb = float_ball_window();
                if app.windows().contains(&fb) {
                    // Close and re-open on the immediate follow-up `update` so the window
                    // immediately relocates and repaints even if it was off-screen and idle.
                    app.close_window(fb);
                    self.want_sync_float_ball = true;
                } else {
                    self.sync_float_ball_window(app);
                }
            }
        }

        // Poll global mouse hook for Super Panel activation
        if let Some(ref hook) = self.mouse_hook
            && let Some(evt) = hook.poll_triggered()
        {
            self.want_open_super_panel = Some((evt.screen_x, evt.screen_y, evt.fg_process));
        }

        if let Some((sx, sy, fg)) = self.want_open_super_panel.take() {
            self.open_super_panel_at(app, sx, sy, fg);
        }
        if self.want_hide_super_panel {
            self.want_hide_super_panel = false;
            let sp = super_panel_window();
            if app.windows().contains(&sp) {
                app.hide_window(sp);
            }
        }
        if let Some((bx, by)) = self.want_open_float_ball_menu.take() {
            self.open_float_ball_menu_at(app, bx, by);
        }
        if self.want_hide_float_ball_menu {
            self.want_hide_float_ball_menu = false;
            let fbm = float_ball_menu_window();
            if app.windows().contains(&fbm) {
                app.hide_window(fbm);
            }
        }
        if self.want_restart_app {
            self.want_restart_app = false;
            self.restart_self(app);
            return;
        }
        self.panel_waker = Some(app.waker());
        if let Some(pid) = self.want_open_plugin_from_panel.take()
            && let Some(idx) = self
                .dynamic_plugins
                .iter()
                .position(|d| d.manifest.id == pid)
        {
            self.open_dynamic_plugin(idx, "", None);
            if matches!(self.mode, ViewMode::DynamicPlugin(_)) {
                self.want_show_main_from_panel = true;
            }
        }

        // Flush pending detached window opens / closes / focus requests
        for (win, opts) in self.pending_open_detached.drain(..) {
            app.open_window(win, opts);
            app.focus_window(win);
        }
        for win in self.pending_close_windows.drain(..) {
            if app.windows().contains(&win) {
                app.close_window(win);
            }
        }
        if let Some(win) = self.pending_focus_window.take()
            && app.windows().contains(&win)
        {
            app.show_window(win);
            app.focus_window(win);
            if let Some(dw) = self.detached_windows.iter().find(|d| d.window == win)
                && let Some(hwnd) = dw.hwnd
            {
                let _ = win_util::force_focus_hwnd(hwnd, dw.pinned);
            }
        }

        // Prune detached windows closed externally (e.g. Alt+F4 / taskbar close).
        // Only prune once the window has actually appeared in `app.windows()`, since
        // `app.open_window(...)` creates the OS window after `update()` returns.
        let open_windows = app.windows().to_vec();
        let mut dw_idx = 0;
        while dw_idx < self.detached_windows.len() {
            let win = self.detached_windows[dw_idx].window;
            if open_windows.contains(&win) {
                self.detached_windows[dw_idx].opened_seen = true;
                dw_idx += 1;
            } else if self.detached_windows[dw_idx].opened_seen {
                let removed = self.detached_windows.remove(dw_idx);
                removed.shutdown();
            } else {
                dw_idx += 1;
            }
        }

        if let Some(sync_msg) = self.settings_view.poll(&mut self.settings) {
            let host_dw = self
                .detached_windows
                .iter()
                .find(|d| matches!(d.content, DetachedContent::HostCenter { .. }))
                .map(|d| d.window);
            self.show_toast_in(host_dw, sync_msg);
        }
        if let Some(new_avatar) = self.settings_view.take_updated_avatar() {
            self.avatar_bitmap = new_avatar;
        }
        if self.settings_view.want_quit_for_update {
            self.run_exit_cleanup();
            app.quit();
            return;
        }

        // Background automatic host software update check (initial check 6s after boot, retries in 5m on error, then every 30m)
        if self.settings.auto_check_update
            && !self.settings_view.update_checking
            && !self.settings_view.update_downloading
            && Instant::now() >= self.settings_view.next_auto_update_check
        {
            self.settings_view
                .trigger_update_check_ex(true, Some(app.waker()));
        }

        // Background idle automatic plugin update check (initial check 8s after boot, then every 30 min when idle)
        let main_hidden = !app.is_window_visible(Window::MAIN) || app.is_window_minimized(Window::MAIN);
        if !self.store_loading
            && Instant::now() >= self.store_idle_next_check
            && (self.remote_registry.is_none() || main_hidden)
        {
            self.fetch_remote_registry(Some(app.waker()), true);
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
                "super_panel" => {
                    let (cx, cy) = win_util::cursor_pos().unwrap_or((600, 400));
                    self.open_super_panel_at(app, cx, cy, None);
                }
                "float_ball" => {
                    self.settings.float_ball_enabled = !self.settings.float_ball_enabled;
                    let _ = self.settings.save();
                    self.sync_float_ball_window(app);
                }
                "settings" => {
                    if !self.enter_host_center(HostCenterTab::Settings, Some(app.waker())) {
                        show_and_focus = true;
                    }
                }
                "store" => {
                    if !self.enter_host_center(HostCenterTab::Store, Some(app.waker())) {
                        show_and_focus = true;
                    }
                }
                "rescan" => {
                    self.app_index.trigger_rescan(Some(app.waker()));
                    self.show_toast("正在重新扫描系统与已安装应用…");
                }
                "theme" => {
                    self.toggle_appearance_mode();
                }
                "restart" => {
                    self.restart_self(app);
                    return;
                }
                "quit" => {
                    self.run_exit_cleanup();
                    app.quit();
                    return;
                }
                _ => {}
            }
        }

        if let Some((host_tab, settings_subtab)) = self.want_open_host_tab.take() {
            if let Some(sub) = settings_subtab {
                self.settings_view.active_tab = sub;
                if sub == SettingsTab::MyData {
                    self.settings_view.stats_dirty = true;
                }
            }
            if host_tab == HostCenterTab::Store {
                self.store_ui.selected_plugin_id = None;
            }
            if !self.enter_host_center(host_tab, Some(app.waker())) {
                show_and_focus = true;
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

        if self.want_show_main_from_panel {
            self.want_show_main_from_panel = false;
            show_and_focus = true;
        }
        if self.want_toggle_main_from_ball {
            self.want_toggle_main_from_ball = false;
            hotkey_toggle = true;
        }

        if show_and_focus {
            self.prepare_show_main(app);
        } else if hotkey_toggle {
            if main_visible && (main_foreground || just_shown) {
                self.perform_hide_main(app, false);
            } else {
                self.prepare_show_main(app);
            }
        } else if tray_toggle {
            let just_blurred = self
                .hidden_by_blur_at
                .take()
                .is_some_and(|t| t.elapsed() < Duration::from_millis(350));
            if !just_blurred {
                if main_visible {
                    self.perform_hide_main(app, false);
                } else {
                    self.prepare_show_main(app);
                }
            }
        } else if self.want_hide_window {
            self.perform_hide_main(app, false);
        }

        // React immediately to Windows EVENT_SYSTEM_FOREGROUND changes (e.g. clicking desktop
        // background, taskbar, another app, or a detached plugin window) even if winit did not
        // deliver WindowEvent::Focused(false).
        let fg_changed = self
            .fg_hook
            .as_ref()
            .is_some_and(win_util::GlobalForegroundHook::poll_changed);
        let main_still_visible =
            app.is_window_visible(Window::MAIN) && !app.is_window_minimized(Window::MAIN);
        if main_still_visible && !show_and_focus && !hotkey_toggle && !tray_toggle {
            if let Some(wait) = self.check_main_blur_auto_hide(None, fg_changed) {
                let now = Instant::now();
                if self.pending_blur_recheck_at.is_none_or(|t| now >= t) {
                    self.pending_blur_recheck_at = Some(now + wait);
                    let waker = app.waker();
                    std::thread::spawn(move || {
                        std::thread::sleep(wait);
                        waker.wake();
                    });
                }
            } else {
                self.pending_blur_recheck_at = None;
            }
            if self.want_hide_window {
                self.perform_hide_main(app, true);
            }
        }

        while let Ok(evt) = self.store_rx.try_recv() {
            match evt {
                StoreBgEvent::Progress(prog) => {
                    self.store_progress = Some(prog);
                }
                StoreBgEvent::RegistryLoaded { silent, result } => {
                    self.store_loading = false;
                    self.store_progress = None;
                    match result {
                        Ok(reg) => {
                            let count = reg.plugins.len();
                            let repo_count = reg.source_statuses.len();
                            let err_count = reg
                                .source_statuses
                                .iter()
                                .filter(|s| s.error.is_some())
                                .count();
                            let updatable = reg
                                .plugins
                                .iter()
                                .filter(|e| {
                                    self.dynamic_plugins.iter().any(|d| {
                                        d.manifest.id == e.id
                                            && store::is_newer_version(
                                                &d.manifest.version,
                                                &e.version,
                                            )
                                    })
                                })
                                .count();
                            self.store_status = if updatable > 0 {
                                format!(
                                    "✓ 已聚合 {repo_count} 个仓库共 {count} 个插件，其中 {updatable} 个有新版可更新"
                                )
                            } else if err_count > 0 {
                                format!(
                                    "已加载 {count} 个插件（{err_count} 个自定义仓库拉取异常）"
                                )
                            } else {
                                format!("✓ 已同步 {repo_count} 个插件仓库，共 {count} 个可用插件")
                            };
                            self.remote_registry = Some(reg);
                            self.invalidate_grid();
                            let _ = silent;
                        }
                        Err(e) => {
                            if !silent {
                                self.store_status = format!("✗ {e}");
                            }
                        }
                    }
                }
                StoreBgEvent::PluginInstalled(Ok(dp)) => {
                    self.store_loading = false;
                    self.store_progress = None;
                    let name = dp.manifest.name.clone();
                    let ver = dp.manifest.version.clone();
                    let had_running_old = store::has_stale_old_binary(&dp.dir);
                    self.reload_dynamic_plugins();
                    self.store_status = if had_running_old {
                        format!("✓ 插件 {name} (v{ver}) 已更新（当前运行中的旧窗口重开后生效）")
                    } else {
                        format!("✓ 插件 {name} (v{ver}) 已安装/更新，可直接搜索关键词使用")
                    };
                    let host_dw = self
                        .detached_windows
                        .iter()
                        .find(|d| matches!(d.content, DetachedContent::HostCenter { .. }))
                        .map(|d| d.window);
                    self.show_toast_in(host_dw, self.store_status.clone());
                }
                StoreBgEvent::PluginInstalled(Err(e)) => {
                    self.store_loading = false;
                    self.store_progress = None;
                    self.store_status = format!("✗ {e}");
                    let host_dw = self
                        .detached_windows
                        .iter()
                        .find(|d| matches!(d.content, DetachedContent::HostCenter { .. }))
                        .map(|d| d.window);
                    self.show_toast_in(host_dw, e);
                }
                StoreBgEvent::PluginUninstalled { id, result } => {
                    self.store_loading = false;
                    match result {
                        Ok(()) => {
                            self.reload_dynamic_plugins();
                            self.store_status = format!("✓ 已卸载插件 {id}");
                        }
                        Err(e) => {
                            self.store_status = format!("✗ {e}");
                        }
                    }
                    let host_dw = self
                        .detached_windows
                        .iter()
                        .find(|d| matches!(d.content, DetachedContent::HostCenter { .. }))
                        .map(|d| d.window);
                    self.show_toast_in(host_dw, self.store_status.clone());
                }
                StoreBgEvent::BatchFinished {
                    action_label,
                    succeeded,
                    failed,
                } => {
                    self.store_loading = false;
                    self.store_progress = None;
                    self.reload_dynamic_plugins();
                    if failed.is_empty() {
                        self.store_status =
                            format!("✓ 批量{action_label}完成，共成功 {succeeded} 个插件");
                    } else {
                        self.store_status = format!(
                            "已{action_label} {succeeded} 个插件，{} 个失败：{}",
                            failed.len(),
                            failed.join("；")
                        );
                    }
                    let host_dw = self
                        .detached_windows
                        .iter()
                        .find(|d| matches!(d.content, DetachedContent::HostCenter { .. }))
                        .map(|d| d.window);
                    self.show_toast_in(host_dw, self.store_status.clone());
                }
                StoreBgEvent::LaunchError(e) => {
                    self.show_toast(e);
                }
            }
        }

        if self.want_hide_window {
            self.perform_hide_main(app, false);
        }
    }

    fn ui(&mut self, ui: &mut Ui<'_>) {
        // Dispatch detached independent windows first
        let cur_win = ui.window();
        if let Some(pos) = self.detached_windows.iter().position(|d| d.window == cur_win) {
            self.render_detached_window(pos, ui);
            return;
        }

        // Dispatch secondary windows: Floating Ball, Floating Ball Menu & Super Panel
        if cur_win == float_ball_window() {
            let act = self.float_ball.render(ui, &self.logo_bitmap);
            if let Some(pos) = act.pos_changed {
                self.settings.float_ball_pos = Some(pos);
                let _ = self.settings.save();
            }
            if act.toggle_main {
                self.want_hide_float_ball_menu = true;
                self.want_toggle_main_from_ball = true;
                ui.waker().wake();
            }
            if let Some(pos) = act.open_context_menu {
                self.want_open_float_ball_menu = Some(pos);
                ui.waker().wake();
            }
            return;
        }

        if cur_win == float_ball_menu_window() {
            let hwnd = extract_hwnd(ui);
            let act = self.float_ball_menu.render(ui, hwnd);
            if act.open_store {
                self.want_open_host_tab = Some((HostCenterTab::Store, None));
                ui.waker().wake();
            } else if act.open_settings {
                self.want_open_host_tab = Some((HostCenterTab::Settings, Some(SettingsTab::General)));
                ui.waker().wake();
            } else if act.restart_app {
                self.want_restart_app = true;
                ui.waker().wake();
            } else if act.hide_ball {
                self.settings.float_ball_enabled = false;
                let _ = self.settings.save();
                self.want_sync_float_ball = true;
                ui.waker().wake();
            }
            if act.close_menu {
                self.want_hide_float_ball_menu = true;
                ui.hide_window();
            }
            return;
        }

        if cur_win == super_panel_window() {
            let hwnd = extract_hwnd(ui);
            let waker = Some(ui.waker());
            let act = self.super_panel.render(
                ui,
                &mut self.settings,
                &self.logo_bitmap,
                &self.dynamic_plugins,
                hwnd,
                waker,
            );
            if act.settings_changed {
                self.want_sync_mouse_hook = true;
            }
            if act.copied_text {
                self.pending_sync_clip_seq = true;
                ui.waker().wake();
            }
            if let Some(m) = act.toast {
                // Only surface Super Panel errors/notices to the main window when main is visible
                // (otherwise routine copy/pin confirmations stay inside Super Panel).
                if !act.hide_panel || m.starts_with('✗') || m.contains("失败") {
                    self.show_toast(m);
                }
            }
            if let Some(pid) = act.launch_plugin_id {
                self.want_open_plugin_from_panel = Some(pid);
                ui.waker().wake();
            }
            if act.open_main_search {
                self.leave_current_plugin();
                self.want_show_main_from_panel = true;
                ui.waker().wake();
            }
            if act.hide_panel {
                self.want_hide_super_panel = true;
                ui.hide_window();
            }
            return;
        }

        // Guard against closed/unregistered secondary windows falling through into Window::MAIN
        if cur_win != Window::MAIN {
            return;
        }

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
        self.last_known_ui_dark = ui.theme().is_dark();

        if self.main_hwnd.is_none()
            && let Some(hwnd) = extract_hwnd(ui)
        {
            self.main_hwnd = Some(hwnd);
            win_util::configure_launcher_window(hwnd, true);
        }

        let cur_monitors = ui.monitors();
        if !cur_monitors.is_empty() && self.cached_monitors.as_slice() != cur_monitors {
            self.cached_monitors = cur_monitors.to_vec();
        }

        if let Some(pos) = ui.window_position() {
            self.last_known_pos = Some(pos);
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

        // Reliable Win32 foreground activation after unhiding HWND
        if self.pending_force_focus {
            let timed_out = self
                .shown_at
                .is_some_and(|t| t.elapsed() >= Duration::from_millis(450));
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
                    if is_fg {
                        // Foreground acquired: stop retrying immediately so we never steal focus
                        // back if the user clicks the desktop background or another app.
                        self.pending_force_focus = false;
                        self.was_window_focused = true;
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

        // Remember window position if user moved it
        if !self.pending_reposition
            && self.settings.window_place == WindowPlaceMode::RememberLast
            && let Some((px, py)) = ui.window_position()
        {
            let pos = (px.round() as i32, py.round() as i32);
            if self.settings.last_window_pos != Some(pos) {
                self.settings.last_window_pos = Some(pos);
            }
        }

        // Auto-hide on blur unless pinned
        let hwnd_fg = self.main_hwnd.is_some_and(win_util::is_hwnd_foreground);
        if !self.want_hide_window
            && hwnd_fg
            && let Some(hwnd) = self.main_hwnd
        {
            win_util::ensure_hwnd_keyboard_focus(hwnd);
        }
        if let Some(wait) = self.check_main_blur_auto_hide(Some(ui.window_focused()), false) {
            ui.request_repaint_after(wait);
        }

        if let Some((_, until)) = &self.toast {
            if Instant::now() >= *until {
                self.toast = None;
            } else {
                ui.request_repaint_after(Duration::from_millis(300));
            }
        }

        let waker = Some(ui.waker());

        if !self.want_hide_window
            && !matches!(self.mode, ViewMode::Home)
            && ui.shortcut_pressed(Shortcut::command('d'))
        {
            self.detach_current_view(ui.window_position(), waker.clone());
        }

        if !self.want_hide_window && ui.shortcut_pressed(Shortcut::command(',')) {
            self.enter_host_center(HostCenterTab::Settings, waker.clone());
        }

        // Esc tiered dismiss:
        // - In plugin / Store / Settings: return to Home
        // - In Home with typed query: clear query
        // - In Home with clipboard chip: dismiss clipboard chip
        // - In Home clean: hide main window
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
                    } else if self.clipboard_payload.is_some() {
                        self.clipboard_payload = None;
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

        // Home navigation & Backspace-to-clear-chip
        if !self.want_hide_window && matches!(self.mode, ViewMode::Home) {
            let _ = ui.take_key(Key::Tab);
            if self.query.is_empty()
                && self.clipboard_payload.is_some()
                && ui.take_key(Key::Backspace)
            {
                self.clipboard_payload = None;
                self.sel_row = 0;
                self.sel_col = 0;
                self.invalidate_grid();
            }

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

        // Panel-mode dynamic plugin polling & pre-input keyboard capture
        self.panel_waker = waker.clone();
        if let Some(ref mut sess) = self.panel_session {
            let effects = sess.poll();
            if !effects.is_empty() {
                self.apply_panel_effects(effects, ui);
            }
        }
        if !self.want_hide_window
            && matches!(self.mode, ViewMode::DynamicPlugin(_))
            && let Some(view) = self.panel_session.as_ref().and_then(|s| s.view.clone())
            && !view.capture_keys.is_empty()
        {
            let mut key_msgs = Vec::new();
            PanelUiState::capture_pre_input_keys(ui, &view, &mut key_msgs);
            if let Some(ref mut sess) = self.panel_session {
                for m in key_msgs {
                    sess.send(&m);
                }
            }
        }

        // List-mode dynamic plugin keyboard navigation
        if !self.want_hide_window
            && self.panel_session.is_none()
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
                            self.pending_sync_clip_seq = true;
                            ui.waker().wake();
                        }
                        if let Some(u) = resp.open_url
                            && let Err(e) = win_util::shell_open_url_safe(&u)
                        {
                            self.show_toast(e);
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

        if self.want_hide_window {
            self.hide_main_in_ui(ui);
            return;
        }

        if !self.want_hide_window {
            self.sync_main_window_height(ui);
            self.apply_window_placement(ui);
        }

        let t = ui.theme();

        ui.column()
            .fill()
            .bg(t.background)
            .bordered()
            .children(|ui| {
                // Top frameless draggable command bar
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
                            // Clipboard preview chip when newly copied text was captured
                            let mut edit_clip = false;
                            let mut dismiss_clip = false;
                            if let Some(ref clip) = self.clipboard_payload {
                                let preview = format_clipboard_chip(clip);
                                let chip_bg = if t.is_dark() {
                                    Color::hex(0x323238)
                                } else {
                                    Color::hex(0xedf0f6)
                                };
                                ui.row()
                                    .h(36)
                                    .px(10)
                                    .gap(6)
                                    .rounded_md()
                                    .bg(chip_bg)
                                    .border(1.0, t.border_strong)
                                    .items_center()
                                    .children(|ui| {
                                        ui.text(&preview)
                                            .text_sm()
                                            .font_medium()
                                            .text_color(t.foreground);

                                        let edit_resp = ui
                                            .button("")
                                            .icon(IconName::Edit)
                                            .icon_only()
                                            .ghost()
                                            .small()
                                            .tooltip("转为可编辑文本")
                                            .response();
                                        if edit_resp.hovered() {
                                            ui.set_cursor(CursorIcon::Pointer);
                                        }
                                        if edit_resp.clicked() {
                                            edit_clip = true;
                                        }

                                        let x_resp = ui
                                            .button("")
                                            .icon(IconName::Close)
                                            .icon_only()
                                            .ghost()
                                            .small()
                                            .tooltip("清除剪贴板识别 (Backspace)")
                                            .response();
                                        if x_resp.hovered() {
                                            ui.set_cursor(CursorIcon::Pointer);
                                        }
                                        if x_resp.clicked() {
                                            dismiss_clip = true;
                                        }
                                    });
                            }
                            if edit_clip {
                                if let Some(clip) = self.clipboard_payload.take() {
                                    self.query = clip.replace(['\r', '\n'], " ");
                                    self.sel_row = 0;
                                    self.sel_col = 0;
                                    self.invalidate_grid();
                                    self.want_focus_input = true;
                                }
                            } else if dismiss_clip {
                                self.clipboard_payload = None;
                                self.sel_row = 0;
                                self.sel_col = 0;
                                self.invalidate_grid();
                                self.want_focus_input = true;
                            }

                            let prev_q = self.query.clone();
                            let placeholder = if self.clipboard_payload.is_some() {
                                "筛选结果"
                            } else if self.settings.search_placeholder.trim().is_empty() {
                                "Hi, RTools"
                            } else {
                                self.settings.search_placeholder.trim()
                            };
                            let max_input_w = if self.clipboard_payload.is_some() {
                                360.0
                            } else {
                                680.0
                            };
                            let input_w = estimate_input_width(&self.query, 140.0, max_input_w);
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

                            let (_, blank_resp) = ui
                                .row()
                                .w_fill()
                                .h_fill()
                                .drag_window()
                                .children_with_response(|_| {});
                            if blank_resp.pressed() || blank_resp.clicked() {
                                self.want_focus_input = true;
                            }

                            // Right-side user circular avatar button (click -> directly enter Plugin Marketplace, matching uTools)
                            let upd_plugins = self.updatable_plugin_count();
                            let has_app_upd = self.settings_view.has_app_update();
                            let has_any_update = has_app_upd || upd_plugins > 0;
                            let mut avatar_box = ui
                                .row()
                                .size(36, 36)
                                .rounded_full()
                                .items_center()
                                .justify_center()
                                .hover(|s| s.bg(t.muted));
                            if has_any_update {
                                avatar_box = avatar_box.border(1.8, t.accent);
                            }
                            let (_, avatar_resp) = avatar_box.children_with_response(|ui| {
                                ui.image(&self.avatar_bitmap).size(30, 30);
                            });
                            if avatar_resp.hovered() {
                                ui.set_cursor(CursorIcon::Pointer);
                            }
                            let avatar_tip = if let Some(ver) = self.settings_view.latest_update_version() {
                                if upd_plugins > 0 {
                                    format!(
                                        "进入插件应用市场（发现主程序 v{ver} 及 {upd_plugins} 个插件可更新）"
                                    )
                                } else {
                                    format!("进入插件应用市场（发现 RTools 新版本 v{ver}）")
                                }
                            } else if upd_plugins > 0 {
                                format!("进入插件应用市场（{upd_plugins} 个插件可更新）")
                            } else {
                                "进入插件应用市场（左下角可进入个人中心与设置）".to_string()
                            };
                            ui.tooltip(&avatar_resp, avatar_tip);
                            if avatar_resp.clicked() {
                                self.store_ui.selected_plugin_id = None;
                                self.enter_host_center(HostCenterTab::Store, waker.clone());
                            }
                        }
                        ViewMode::DynamicPlugin(idx) => {
                            let Some(dp) = self.dynamic_plugins.get(idx) else {
                                self.leave_current_plugin();
                                return;
                            };
                            let name = dp.manifest.name.clone();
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
                            let panel_sub = self.panel_session.as_ref().map(|s| {
                                s.view
                                    .as_ref()
                                    .map(|v| (v.uses_sub_input, v.sub_input_placeholder.clone()))
                                    .unwrap_or((false, String::new()))
                            });
                            match panel_sub {
                                Some((false, _)) => {
                                    // Panel plugin manages its own internal inputs; leave top bar draggable.
                                    ui.row().w_fill().h_fill().drag_window().children(|_| {});
                                    self.want_focus_input = false;
                                }
                                Some((true, placeholder)) => {
                                    let ph = if placeholder.is_empty() {
                                        "输入关键词过滤…".to_string()
                                    } else {
                                        placeholder
                                    };
                                    let input_w =
                                        estimate_input_width(&self.sub_query, 180.0, 420.0);
                                    let resp = ui
                                        .text_input(&mut self.sub_query)
                                        .placeholder(ph)
                                        .small()
                                        .w(input_w)
                                        .response();
                                    if handle_input_drag(ui, &resp, &mut self.input_press_origin) {
                                        self.want_focus_input = true;
                                    }
                                    if !self.want_hide_window && self.want_focus_input {
                                        ui.focus(&resp);
                                        self.want_focus_input = false;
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
                                }
                                None => {
                                    let input_w =
                                        estimate_input_width(&self.sub_query, 200.0, 420.0);
                                    let resp = ui
                                        .text_input(&mut self.sub_query)
                                        .placeholder("输入关键词调用外部 Rust 插件…")
                                        .small()
                                        .w(input_w)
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
                                    let (_, blank_resp) = ui
                                        .row()
                                        .w_fill()
                                        .h_fill()
                                        .drag_window()
                                        .children_with_response(|_| {});
                                    if blank_resp.clicked() {
                                        self.want_focus_input = true;
                                    }
                                }
                            }
                            self.render_main_detach_button(ui, waker.clone());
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
                            let pill_bg = if t.is_dark() {
                                Color::hex(0x303036)
                            } else {
                                t.muted
                            };
                            let active_pill = if t.is_dark() {
                                Color::hex(0x45454e)
                            } else {
                                t.background
                            };
                            // Top switcher capsule: [管理中心 | 插件应用市场 ×]
                            ui.row()
                                .h(34)
                                .px(4)
                                .gap(2)
                                .rounded_full()
                                .bg(pill_bg)
                                .items_center()
                                .children(|ui| {
                                    let (_, mgmt_resp) = ui
                                        .row()
                                        .h(28)
                                        .px(10)
                                        .gap(6)
                                        .rounded_full()
                                        .items_center()
                                        .hover(|s| s.bg(active_pill.alpha(0.7)))
                                        .children_with_response(|ui| {
                                            ui.image(&self.logo_bitmap).size(18, 18);
                                            ui.text("管理中心").text_sm().font_medium();
                                        });
                                    if mgmt_resp.hovered() {
                                        ui.set_cursor(CursorIcon::Pointer);
                                    }
                                    if mgmt_resp.clicked() {
                                        self.mode = ViewMode::Settings;
                                    }

                                    ui.row()
                                        .h(28)
                                        .px(10)
                                        .gap(6)
                                        .rounded_full()
                                        .bg(active_pill)
                                        .items_center()
                                        .children(|ui| {
                                            ui.text("插件应用市场").text_sm().font_semibold();
                                            let x_resp = ui
                                                .button("")
                                                .icon(IconName::Close)
                                                .icon_only()
                                                .ghost()
                                                .small()
                                                .tooltip("返回主搜索框 (Esc)")
                                                .response();
                                            if x_resp.hovered() {
                                                ui.set_cursor(CursorIcon::Pointer);
                                            }
                                            if x_resp.clicked() {
                                                self.leave_current_plugin();
                                                self.want_focus_input = true;
                                            }
                                        });
                                });

                            // Market search input (draggable both on input and trailing bar space)
                            let plugin_total = self
                                .remote_registry
                                .as_ref()
                                .map_or(self.dynamic_plugins.len(), |r| r.plugins.len());
                            let search_ph = format!("搜索 {plugin_total} 款插件应用...");
                            let prev_sq = self.store_ui.search_query.clone();
                            let input_w =
                                estimate_input_width(&self.store_ui.search_query, 190.0, 340.0);
                            let search_resp = ui
                                .text_input(&mut self.store_ui.search_query)
                                .placeholder(search_ph)
                                .unframed()
                                .w(input_w)
                                .response();
                            handle_input_drag(ui, &search_resp, &mut self.input_press_origin);
                            if self.store_ui.search_query != prev_sq
                                && !self.store_ui.search_query.trim().is_empty()
                            {
                                self.store_ui.selected_plugin_id = None;
                            }

                            ui.row().w_fill().h_fill().drag_window().children(|_| {});

                            self.render_main_detach_button(ui, waker.clone());
                            self.render_main_pin_button(ui);
                            let (_, logo_resp) = ui
                                .row()
                                .size(34, 34)
                                .rounded_full()
                                .items_center()
                                .justify_center()
                                .hover(|s| s.bg(t.muted))
                                .children_with_response(|ui| {
                                    ui.image(&self.logo_bitmap).size(24, 24);
                                });
                            ui.tooltip(&logo_resp, "返回首页");
                            if logo_resp.hovered() {
                                ui.set_cursor(CursorIcon::Pointer);
                            }
                            if logo_resp.clicked() {
                                self.leave_current_plugin();
                                self.want_focus_input = true;
                            }
                        }
                        ViewMode::Settings => {
                            let pill_bg = if t.is_dark() {
                                Color::hex(0x303036)
                            } else {
                                t.muted
                            };
                            let active_pill = if t.is_dark() {
                                Color::hex(0x45454e)
                            } else {
                                t.background
                            };
                            // Top switcher capsule: [管理中心 | 插件应用市场]
                            ui.row()
                                .h(34)
                                .px(4)
                                .gap(2)
                                .rounded_full()
                                .bg(pill_bg)
                                .items_center()
                                .children(|ui| {
                                    ui.row()
                                        .h(28)
                                        .px(10)
                                        .gap(6)
                                        .rounded_full()
                                        .bg(active_pill)
                                        .items_center()
                                        .children(|ui| {
                                            ui.image(&self.logo_bitmap).size(18, 18);
                                            ui.text("管理中心").text_sm().font_semibold();
                                        });

                                    let upd_plugins = self.updatable_plugin_count();
                                    let (_, store_resp) = ui
                                        .row()
                                        .h(28)
                                        .px(10)
                                        .gap(6)
                                        .rounded_full()
                                        .items_center()
                                        .hover(|s| s.bg(active_pill.alpha(0.7)))
                                        .children_with_response(|ui| {
                                            ui.text("插件应用市场").text_sm().muted();
                                            if upd_plugins > 0 {
                                                ui.badge(format_args!("{upd_plugins}")).primary();
                                            }
                                        });
                                    if store_resp.hovered() {
                                        ui.set_cursor(CursorIcon::Pointer);
                                    }
                                    if store_resp.clicked() {
                                        self.mode = ViewMode::Store;
                                    }
                                });

                            ui.row().w_fill().h_fill().drag_window().children(|_| {});
                            self.render_main_detach_button(ui, waker.clone());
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

                match self.mode {
                    ViewMode::Home => {
                        self.render_home(ui, waker.clone());
                    }
                    ViewMode::DynamicPlugin(idx) => {
                        self.render_dynamic_plugin(idx, ui);
                    }
                    ViewMode::Store => {
                        self.render_store_body(ui, None);
                    }
                    ViewMode::Settings => {
                        self.render_settings_body(ui, waker.clone(), None);
                    }
                }

                // Compact auto-detected host update banner on Home view
                if matches!(self.mode, ViewMode::Home)
                    && !self.settings_view.update_banner_dismissed
                    && let Some(new_ver) = self
                        .settings_view
                        .latest_update_version()
                        .map(str::to_string)
                {
                    let mut go_update = false;
                    let mut dismiss = false;
                    ui.separator();
                    ui.row()
                        .w_fill()
                        .px(14)
                        .py(6)
                        .gap(8)
                        .bg(t.accent.alpha(0.10))
                        .items_center()
                        .children(|ui| {
                            ui.icon(IconName::Download)
                                .size(14)
                                .text_color(t.accent);
                            ui.text(format_args!(
                                "自动检测到 RTools 新版本 v{new_ver}，可一键热更新"
                            ))
                            .text_sm()
                            .font_medium()
                            .w_fill()
                            .truncate();
                            if ui.button("立即更新").primary().small().clicked() {
                                go_update = true;
                            }
                            let close_r = ui
                                .button("")
                                .icon(IconName::Close)
                                .icon_only()
                                .ghost()
                                .small()
                                .tooltip("本次忽略提醒")
                                .response();
                            if close_r.hovered() {
                                ui.set_cursor(CursorIcon::Pointer);
                            }
                            if close_r.clicked() {
                                dismiss = true;
                            }
                        });
                    if go_update {
                        self.settings_view.active_tab = SettingsTab::About;
                        self.enter_host_center(HostCenterTab::Settings, waker.clone());
                    } else if dismiss {
                        self.settings_view.update_banner_dismissed = true;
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

        if self.want_hide_window {
            self.hide_main_in_ui(ui);
        }
    }
}

/// Formats clipboard text into a compact chip preview:
/// e.g. `{"code":"200 ...... rialNo":""}` for long strings.
fn format_clipboard_chip(raw: &str) -> String {
    let single_line: String = raw
        .trim()
        .chars()
        .map(|c| if c == '\r' || c == '\n' || c == '\t' { ' ' } else { c })
        .collect();
    let chars: Vec<char> = single_line.chars().collect();
    if chars.len() <= 26 {
        single_line
    } else {
        let head: String = chars[..12].iter().collect();
        let tail: String = chars[chars.len() - 10..].iter().collect();
        format!("{head} ...... {tail}")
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

use cpui::{Align, Bitmap, Color, CursorIcon, IconName, Key, Monitor, Rect, Ui, Waker, Window};
use launcher_core::app_scanner::LaunchTarget;
use launcher_core::icon_util;
use launcher_core::plugin::InstalledDynamicPlugin;
use launcher_core::settings::{AppSettings, SuperPanelItem, SuperPanelItemKind};
use launcher_core::win_util;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

pub const AUTO_PIN_MAX_ITEMS: usize = 16;
const MAX_WALLPAPER_FILE_BYTES: u64 = 20 * 1024 * 1024;

pub fn float_ball_window() -> Window {
    Window::named("float_ball")
}

pub fn float_ball_menu_window() -> Window {
    Window::named("float_ball_menu")
}

pub fn super_panel_window() -> Window {
    Window::named("super_panel")
}

pub const SUPER_PANEL_W: f32 = 316.0;
pub const SUPER_PANEL_H: f32 = 438.0;
pub const FLOAT_BALL_SIZE: f32 = 58.0;
pub const FLOAT_BALL_MENU_W: f32 = 112.0;
pub const FLOAT_BALL_MENU_H: f32 = 156.0;

/// Checks whether the floating ball's center at logical top-left `pos` lies inside a logical rect.
pub fn is_float_ball_pos_in_rect(pos: (f32, f32), x: f32, y: f32, w: f32, h: f32) -> bool {
    if !pos.0.is_finite() || !pos.1.is_finite() {
        return false;
    }
    let cx = pos.0 + FLOAT_BALL_SIZE * 0.5;
    let cy = pos.1 + FLOAT_BALL_SIZE * 0.5;
    cx >= x + 4.0 && cx <= x + w - 4.0 && cy >= y + 4.0 && cy <= y + h - 4.0
}

/// Computes a safe default logical position on the right side of a logical work-area rect.
pub fn default_float_ball_pos_in_rect(x: f32, y: f32, w: f32, h: f32) -> (f32, f32) {
    let bx = (x + w - FLOAT_BALL_SIZE - 28.0).max(x + 12.0);
    let max_y = (h - FLOAT_BALL_SIZE - 48.0).max(48.0);
    let by = y + (h * 0.65).clamp(48.0, max_y);
    (bx, by)
}

/// Checks whether the floating ball's center at logical top-left `pos` lies inside any active
/// monitor's visible work area (so stale/out-of-bounds/DPI-mismatched saved coordinates can be
/// detected and auto-recovered).
pub fn is_float_ball_pos_visible(pos: (f32, f32), monitors: &[Monitor]) -> bool {
    monitors.iter().any(|m| {
        let a = m.work_area;
        is_float_ball_pos_in_rect(pos, a.x, a.y, a.w, a.h)
    })
}

/// Computes a safe default logical position on the right side of the primary (or first) monitor.
pub fn default_float_ball_pos(monitors: &[Monitor]) -> Option<(f32, f32)> {
    let m = monitors
        .iter()
        .find(|m| m.primary)
        .or_else(|| monitors.first())?;
    let a = m.work_area;
    Some(default_float_ball_pos_in_rect(a.x, a.y, a.w, a.h))
}

#[derive(Default)]
pub struct FloatBallActions {
    pub toggle_main: bool,
    pub open_context_menu: Option<(f32, f32)>,
    pub pos_changed: Option<(f32, f32)>,
}

#[derive(Default)]
pub struct FloatBallMenuActions {
    pub open_store: bool,
    pub open_settings: bool,
    pub restart_app: bool,
    pub hide_ball: bool,
    pub close_menu: bool,
}

#[derive(Default)]
pub struct SuperPanelActions {
    pub hide_panel: bool,
    pub open_main_search: bool,
    pub launch_plugin_id: Option<String>,
    pub settings_changed: bool,
    pub copied_text: bool,
    pub toast: Option<String>,
}

/// Canonical Super Panel item ID derived from its `SuperPanelItemKind`.
pub fn canonical_super_panel_item_id(kind: &SuperPanelItemKind) -> String {
    match kind {
        SuperPanelItemKind::Builtin(code) => format!("sp:{code}"),
        SuperPanelItemKind::Plugin(pid) => format!("sp:plugin:{pid}"),
        SuperPanelItemKind::LocalFile(path) => {
            format!("sp:file:{}", path.to_ascii_lowercase().replace('\\', "/"))
        }
    }
}

/// Compares two `SuperPanelItemKind` values for semantic equality (normalizing Windows file paths).
pub fn super_panel_kind_eq(a: &SuperPanelItemKind, b: &SuperPanelItemKind) -> bool {
    match (a, b) {
        (SuperPanelItemKind::Builtin(x), SuperPanelItemKind::Builtin(y)) => x == y,
        (SuperPanelItemKind::Plugin(x), SuperPanelItemKind::Plugin(y)) => x == y,
        (SuperPanelItemKind::LocalFile(x), SuperPanelItemKind::LocalFile(y)) => {
            x.replace('\\', "/").eq_ignore_ascii_case(&y.replace('\\', "/"))
        }
        _ => false,
    }
}

/// Checks whether `items` already contains an entry matching `kind` regardless of legacy ID format.
pub fn contains_super_panel_kind(items: &[SuperPanelItem], kind: &SuperPanelItemKind) -> bool {
    items.iter().any(|it| super_panel_kind_eq(&it.kind, kind))
}

/// When `settings.super_panel.auto_pin_features` is enabled, pins `plugin_id` into
/// `settings.super_panel.items` (deduplicated by kind, capped at `AUTO_PIN_MAX_ITEMS`).
/// Returns `true` if a new item was appended and saved.
pub fn auto_pin_plugin_if_enabled(
    settings: &mut AppSettings,
    plugin_id: &str,
    title: &str,
) -> bool {
    if !settings.super_panel.auto_pin_features
        || settings.super_panel.items.len() >= AUTO_PIN_MAX_ITEMS
    {
        return false;
    }
    let kind = SuperPanelItemKind::Plugin(plugin_id.to_string());
    if contains_super_panel_kind(&settings.super_panel.items, &kind) {
        return false;
    }
    settings.super_panel.items.push(SuperPanelItem {
        id: canonical_super_panel_item_id(&kind),
        title: title.to_string(),
        kind,
    });
    let _ = settings.save();
    true
}

struct WallpaperLoadResult {
    key: String,
    banner: Option<Bitmap>,
    tint_dark: Option<Color>,
    tint_light: Option<Color>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PanelSubMode {
    Grid,
    AddItems,
    ColorPicker,
}

pub struct FloatBallState {
    press_origin: Option<(f32, f32)>,
    dragged_this_press: bool,
    last_saved_pos: Option<(i32, i32)>,
    position_verified: bool,
    pending_reset_pos: bool,
}

impl Default for FloatBallState {
    fn default() -> Self {
        Self::new()
    }
}

impl FloatBallState {
    pub fn new() -> Self {
        Self {
            press_origin: None,
            dragged_this_press: false,
            last_saved_pos: None,
            position_verified: false,
            pending_reset_pos: false,
        }
    }

    pub fn request_reset_position(&mut self) {
        self.pending_reset_pos = true;
        self.position_verified = false;
    }

    pub fn render(&mut self, ui: &mut Ui<'_>, logo: &Bitmap) -> FloatBallActions {
        let mut act = FloatBallActions::default();

        // NOTE: Do NOT call `win_util::configure_launcher_window` on the transparent floating ball!
        // `cpui` renders `transparent(true)` windows via Win32 `UpdateLayeredWindow` (`WS_EX_LAYERED`)
        // and already handles `skip_taskbar(true)` via winit; mutating DWM corner attributes or
        // `GWL_EXSTYLE` + `SWP_FRAMECHANGED` interferes with layered per-pixel alpha presentation.

        // Verify on first frame (or explicit reset) that the ball is actually inside a visible monitor
        // work area in logical coordinates; auto-heal stale/off-screen saved coordinates.
        let monitors = ui.monitors().to_vec();
        if self.pending_reset_pos || !self.position_verified {
            if !monitors.is_empty() {
                let current_pos = ui.window_position();
                let need_relocate = self.pending_reset_pos
                    || current_pos.is_some_and(|p| !is_float_ball_pos_visible(p, &monitors));
                if need_relocate && let Some((sx, sy)) = default_float_ball_pos(&monitors) {
                    ui.set_window_position(sx, sy);
                    let rounded = (sx.round() as i32, sy.round() as i32);
                    self.last_saved_pos = Some(rounded);
                    act.pos_changed = Some((sx, sy));
                }
                self.pending_reset_pos = false;
                self.position_verified = true;
            }
        } else if let Some((px, py)) = ui.window_position() {
            // Persist position only when inside a visible monitor so off-screen coords never stick
            if monitors.is_empty() || is_float_ball_pos_visible((px, py), &monitors) {
                let rounded = (px.round() as i32, py.round() as i32);
                if self.last_saved_pos != Some(rounded) {
                    self.last_saved_pos = Some(rounded);
                    act.pos_changed = Some((px, py));
                }
            }
        }

        let t = ui.theme();
        let dark = t.is_dark();
        let ball_bg = if dark {
            Color::hex(0x25262e).alpha(0.95)
        } else {
            Color::hex(0xffffff).alpha(0.96)
        };
        let ball_hover_bg = if dark {
            Color::hex(0x31333e).alpha(0.99)
        } else {
            Color::hex(0xf1f5f9).alpha(0.99)
        };

        // Transparent canvas with centered circular badge
        ui.row()
            .fill()
            .items_center()
            .justify_center()
            .children(|ui| {
                let (_, resp) = ui
                    .row()
                    .size(50, 50)
                    .rounded_full()
                    .bg(ball_bg)
                    .border(2.0, t.accent.alpha(0.82))
                    .hover(|s| s.bg(ball_hover_bg).border(2.0, t.accent))
                    .items_center()
                    .justify_center()
                    .children_with_response(|ui| {
                        ui.image(logo).size(30, 30);
                    });

                if resp.hovered() {
                    ui.set_cursor(CursorIcon::Pointer);
                }

                // Distinguish click vs drag smoothly
                if resp.pressed() {
                    if let Some(pos) = ui.pointer() {
                        match self.press_origin {
                            None => {
                                self.press_origin = Some(pos);
                                self.dragged_this_press = false;
                            }
                            Some((ox, oy)) => {
                                if (pos.0 - ox).hypot(pos.1 - oy) >= 4.0 {
                                    self.press_origin = None;
                                    self.dragged_this_press = true;
                                    ui.drag_window();
                                }
                            }
                        }
                    }
                } else {
                    self.press_origin = None;
                }

                if resp.clicked() {
                    if self.dragged_this_press {
                        self.dragged_this_press = false;
                    } else {
                        act.toggle_main = true;
                    }
                }
                if resp.secondary_clicked() {
                    let pos = ui.window_position().unwrap_or((0.0, 0.0));
                    act.open_context_menu = Some(pos);
                }
            });

        act
    }
}

/// Computes the logical top-left position for the Floating Ball right-click popup menu
/// anchored directly below (or above when near screen bottom) the floating ball.
pub fn compute_float_ball_menu_pos(ball_pos: (f32, f32), monitors: &[Monitor]) -> (f32, f32) {
    let specs: Vec<LogicalMonitorSpec> = monitors.iter().map(Into::into).collect();
    compute_float_ball_menu_pos_specs(ball_pos, &specs)
}

fn compute_float_ball_menu_pos_specs(
    ball_pos: (f32, f32),
    monitors: &[LogicalMonitorSpec],
) -> (f32, f32) {
    let (bx, by) = ball_pos;
    let cx = bx + FLOAT_BALL_SIZE * 0.5;
    let cy = by + FLOAT_BALL_SIZE * 0.5;
    let mut mx = cx - FLOAT_BALL_MENU_W * 0.5;
    let mut my = by + FLOAT_BALL_SIZE + 4.0;

    let monitor = monitors
        .iter()
        .find(|m| {
            let a = m.bounds;
            cx >= a.x && cx <= a.x + a.w && cy >= a.y && cy <= a.y + a.h
        })
        .or_else(|| monitors.iter().find(|m| m.primary))
        .or_else(|| monitors.first());

    if let Some(m) = monitor {
        let a = m.work_area;
        if my + FLOAT_BALL_MENU_H > a.y + a.h - 4.0 {
            my = by - FLOAT_BALL_MENU_H - 4.0;
        }
        mx = mx.clamp(
            a.x + 6.0,
            (a.x + a.w - FLOAT_BALL_MENU_W - 6.0).max(a.x + 6.0),
        );
        my = my.clamp(
            a.y + 6.0,
            (a.y + a.h - FLOAT_BALL_MENU_H - 6.0).max(a.y + 6.0),
        );
    }
    (mx, my)
}

pub struct FloatBallMenuState {
    pub shown_at: Option<Instant>,
    pub was_focused: bool,
    pub anchor_ball_pos: Option<(f32, f32)>,
    pub pending_reposition: bool,
    hwnd_configured: bool,
}

impl Default for FloatBallMenuState {
    fn default() -> Self {
        Self::new()
    }
}

impl FloatBallMenuState {
    pub fn new() -> Self {
        Self {
            shown_at: None,
            was_focused: false,
            anchor_ball_pos: None,
            pending_reposition: false,
            hwnd_configured: false,
        }
    }

    pub fn prepare_show(&mut self, ball_pos: (f32, f32)) {
        self.shown_at = Some(Instant::now());
        self.was_focused = false;
        self.anchor_ball_pos = Some(ball_pos);
        self.pending_reposition = true;
    }

    pub fn render(&mut self, ui: &mut Ui<'_>, hwnd: Option<isize>) -> FloatBallMenuActions {
        let mut act = FloatBallMenuActions::default();

        if let Some(h) = hwnd
            && !self.hwnd_configured
        {
            self.hwnd_configured = true;
            win_util::configure_launcher_window(h, true);
        }

        if self.pending_reposition
            && let Some(ball_pos) = self.anchor_ball_pos
        {
            self.pending_reposition = false;
            let monitors = ui.monitors();
            let (mx, my) = compute_float_ball_menu_pos(ball_pos, monitors);
            ui.set_window_position(mx, my);
            if let Some(h) = hwnd {
                let _ = win_util::force_focus_hwnd(h, true);
            }
        }

        if ui.key_pressed(Key::Escape) {
            act.close_menu = true;
            return act;
        }

        let focused_now = match hwnd {
            Some(h) => win_util::is_hwnd_or_owned_foreground(h),
            None => ui.window_focused(),
        };
        if self.was_focused && !focused_now {
            let grace_elapsed = self
                .shown_at
                .is_none_or(|t| t.elapsed() >= Duration::from_millis(180));
            if grace_elapsed {
                self.was_focused = false;
                act.close_menu = true;
                return act;
            }
        } else if focused_now {
            self.was_focused = true;
        } else if self
            .shown_at
            .is_some_and(|t| t.elapsed() >= Duration::from_millis(280))
        {
            // Keep focus alive briefly on show; if user clicked outside before focus settled, close cleanly
            if !ui.window_focused() {
                act.close_menu = true;
                return act;
            }
        }

        let t = ui.theme();
        let dark = t.is_dark();
        let card_bg = if dark {
            Color::hex(0x282933).alpha(0.97)
        } else {
            Color::hex(0xffffff).alpha(0.98)
        };
        let card_border = if dark {
            Color::hex(0x434657)
        } else {
            t.border_strong
        };
        let hover_bg = if dark {
            Color::hex(0x3a3d4d)
        } else {
            t.muted
        };
        let div_color = if dark {
            Color::hex(0x3e4152)
        } else {
            t.border
        };

        let render_item = |ui: &mut Ui<'_>, label: &str| -> bool {
            let (_, resp) = ui
                .row()
                .w_fill()
                .h(32)
                .px(12)
                .rounded_md()
                .items_center()
                .justify_center()
                .hover(|s| s.bg(hover_bg))
                .children_with_response(|ui| {
                    ui.text(label).font_medium();
                });
            if resp.hovered() {
                ui.set_cursor(CursorIcon::Pointer);
            }
            resp.clicked()
        };

        ui.column()
            .fill()
            .px(5)
            .py(6)
            .gap(2)
            .bg(card_bg)
            .border(1.0, card_border)
            .children(|ui| {
                if render_item(ui, "市场") {
                    act.open_store = true;
                    act.close_menu = true;
                }
                if render_item(ui, "设置") {
                    act.open_settings = true;
                    act.close_menu = true;
                }
                if render_item(ui, "重启") {
                    act.restart_app = true;
                    act.close_menu = true;
                }
                ui.row()
                    .w_fill()
                    .h(1)
                    .my(4)
                    .bg(div_color)
                    .children(|_| {});
                if render_item(ui, "隐藏") {
                    act.hide_ball = true;
                    act.close_menu = true;
                }
            });

        act
    }
}

pub struct SuperPanelState {
    sub_mode: PanelSubMode,
    pub shown_at: Option<Instant>,
    pub was_focused: bool,
    pub target_screen_pos: Option<(i32, i32)>,
    pub pending_reposition: bool,
    pub last_fg_process: Option<String>,
    hwnd_configured: bool,
    status_hint: Option<String>,
    // Context snapshot captured on panel open (e.g. for quick English translation)
    context_clipboard_text: Option<String>,
    // Real-time screen color picker state
    picked_rgb: (u8, u8, u8),
    picked_pos: (i32, i32),
    picked_frozen: bool,
    picker_blur_frozen: bool,
    // Async cached custom wallpaper bitmap & derived ambient tints
    wallpaper_loaded_key: String,
    wallpaper_banner: Option<Bitmap>,
    wallpaper_tint_dark: Option<Color>,
    wallpaper_tint_light: Option<Color>,
    wallpaper_tx: Sender<WallpaperLoadResult>,
    wallpaper_rx: Receiver<WallpaperLoadResult>,
}

impl Default for SuperPanelState {
    fn default() -> Self {
        Self::new()
    }
}

impl SuperPanelState {
    pub fn new() -> Self {
        let (wallpaper_tx, wallpaper_rx) = mpsc::channel();
        Self {
            sub_mode: PanelSubMode::Grid,
            shown_at: None,
            was_focused: false,
            target_screen_pos: None,
            pending_reposition: false,
            last_fg_process: None,
            hwnd_configured: false,
            status_hint: None,
            context_clipboard_text: None,
            picked_rgb: (59, 130, 246),
            picked_pos: (0, 0),
            picked_frozen: false,
            picker_blur_frozen: false,
            wallpaper_loaded_key: String::new(),
            wallpaper_banner: None,
            wallpaper_tint_dark: None,
            wallpaper_tint_light: None,
            wallpaper_tx,
            wallpaper_rx,
        }
    }

    pub fn prepare_show(&mut self, screen_x: i32, screen_y: i32, fg_process: Option<String>) {
        self.sub_mode = PanelSubMode::Grid;
        self.shown_at = Some(Instant::now());
        self.was_focused = false;
        self.target_screen_pos = Some((screen_x, screen_y));
        self.pending_reposition = true;
        self.last_fg_process = fg_process;
        self.status_hint = None;
        self.context_clipboard_text = win_util::read_clipboard_text();
        self.picked_frozen = false;
        self.picker_blur_frozen = false;
    }

    fn sync_wallpaper(&mut self, wp: &str, waker: Option<Waker>) {
        while let Ok(res) = self.wallpaper_rx.try_recv() {
            if res.key == self.wallpaper_loaded_key {
                self.wallpaper_banner = res.banner;
                self.wallpaper_tint_dark = res.tint_dark;
                self.wallpaper_tint_light = res.tint_light;
            }
        }

        let trimmed = wp.trim();
        if trimmed == self.wallpaper_loaded_key {
            return;
        }

        self.wallpaper_loaded_key = trimmed.to_string();
        self.wallpaper_banner = None;
        self.wallpaper_tint_dark = None;
        self.wallpaper_tint_light = None;

        if trimmed.is_empty() || trimmed.starts_with("preset:") {
            return;
        }

        let path_str = trimmed.to_string();
        let tx = self.wallpaper_tx.clone();
        std::thread::spawn(move || {
            let loaded = load_custom_wallpaper(&path_str);
            let res = match loaded {
                Some((banner, tint_dark, tint_light)) => WallpaperLoadResult {
                    key: path_str,
                    banner: Some(banner),
                    tint_dark: Some(tint_dark),
                    tint_light: Some(tint_light),
                },
                None => WallpaperLoadResult {
                    key: path_str,
                    banner: None,
                    tint_dark: None,
                    tint_light: None,
                },
            };
            let _ = tx.send(res);
            if let Some(w) = waker {
                w.wake();
            }
        });
    }

    pub fn render(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut AppSettings,
        logo: &Bitmap,
        dynamic_plugins: &[InstalledDynamicPlugin],
        hwnd: Option<isize>,
        waker: Option<Waker>,
    ) -> SuperPanelActions {
        let mut act = SuperPanelActions::default();

        if !self.hwnd_configured
            && let Some(h) = hwnd
        {
            win_util::configure_launcher_window(h, true);
            self.hwnd_configured = true;
        }

        // Position near mouse cursor using the target monitor's own logical coordinate space & DPI,
        // so heterogeneous multi-DPI setups never divide physical coordinates by the old window scale.
        if self.pending_reposition {
            self.pending_reposition = false;
            if let Some((sx, sy)) = self.target_screen_pos {
                let logical_monitors = ui.monitors();
                let phys_monitors = win_util::list_display_monitors();
                let target_pos =
                    compute_super_panel_pos(sx, sy, &phys_monitors, logical_monitors).unwrap_or_else(
                        || {
                            let scale = ui
                                .window_monitor()
                                .map(|m| m.scale)
                                .unwrap_or(1.0)
                                .max(1.0);
                            let mut lx = sx as f32 / scale - SUPER_PANEL_W * 0.5;
                            let mut ly = sy as f32 / scale - 26.0;
                            if let Some((mx, my, mw, mh)) = win_util::cursor_monitor_work_area() {
                                let wx = mx as f32 / scale;
                                let wy = my as f32 / scale;
                                let ww = mw as f32 / scale;
                                let wh = mh as f32 / scale;
                                lx = lx.clamp(
                                    wx + 8.0,
                                    (wx + ww - SUPER_PANEL_W - 8.0).max(wx + 8.0),
                                );
                                ly = ly.clamp(
                                    wy + 8.0,
                                    (wy + wh - SUPER_PANEL_H - 8.0).max(wy + 8.0),
                                );
                            }
                            (lx, ly)
                        },
                    );
                ui.set_window_position(target_pos.0, target_pos.1);
            }
            if let Some(h) = hwnd {
                win_util::force_focus_hwnd(h, true);
            }
        }

        // Escape dismiss
        if ui.take_key(Key::Escape) {
            if self.sub_mode != PanelSubMode::Grid {
                self.sub_mode = PanelSubMode::Grid;
                self.status_hint = None;
            } else {
                act.hide_panel = true;
                return act;
            }
        }

        // Auto-hide on blur (disabled while actively sampling screen color)
        let focused_now = match hwnd {
            Some(h) => win_util::is_hwnd_or_owned_foreground(h),
            None => ui.window_focused(),
        };
        if self.sub_mode != PanelSubMode::ColorPicker && self.was_focused && !focused_now {
            let grace_elapsed = self
                .shown_at
                .is_none_or(|t| t.elapsed() >= Duration::from_millis(200));
            if grace_elapsed {
                self.was_focused = false;
                act.hide_panel = true;
                return act;
            } else {
                ui.request_repaint_after(Duration::from_millis(60));
            }
        } else if focused_now {
            self.was_focused = true;
        }

        let t = ui.theme();
        self.sync_wallpaper(&settings.super_panel.wallpaper, waker.clone());
        let custom_tint = if t.is_dark() {
            self.wallpaper_tint_dark
        } else {
            self.wallpaper_tint_light
        };
        let panel_bg = custom_tint.unwrap_or_else(|| {
            resolve_panel_bg(&settings.super_panel.wallpaper, t.is_dark(), t.background)
        });
        let header_bg = if t.is_dark() {
            panel_bg.mix(Color::hex(0x000000), 0.16)
        } else {
            custom_tint
                .map(|c| c.mix(Color::hex(0xffffff), 0.35))
                .unwrap_or(t.surface)
        };
        let picker_focused = ui.window_focused() && focused_now;

        ui.column()
            .fill()
            .bg(panel_bg)
            .border(1.0, t.border_strong)
            .children(|ui| {
                // -----------------------------------------------------------
                // Top Header (Avatar + "我的面板" + Search icon) — Screenshot 4
                // -----------------------------------------------------------
                ui.row()
                    .w_fill()
                    .h(52)
                    .px(14)
                    .gap(10)
                    .items_center()
                    .bg(header_bg)
                    .drag_window()
                    .children(|ui| {
                        ui.row()
                            .size(32, 32)
                            .rounded_full()
                            .bg(t.muted)
                            .items_center()
                            .justify_center()
                            .children(|ui| {
                                ui.image(logo).size(22, 22);
                            });

                        let title = match self.sub_mode {
                            PanelSubMode::Grid => "我的面板",
                            PanelSubMode::AddItems => "添加快捷功能",
                            PanelSubMode::ColorPicker => "屏幕取色器",
                        };
                        ui.text(title).font_semibold().w_fill();

                        if self.sub_mode != PanelSubMode::Grid {
                            if ui.button("返回").ghost().small().clicked() {
                                self.sub_mode = PanelSubMode::Grid;
                            }
                        } else {
                            let search_btn = ui
                                .button("")
                                .icon(IconName::Search)
                                .icon_only()
                                .ghost()
                                .small()
                                .tooltip("打开 RTools 主搜索框")
                                .response();
                            if search_btn.hovered() {
                                ui.set_cursor(CursorIcon::Pointer);
                            }
                            if search_btn.clicked() {
                                act.hide_panel = true;
                                act.open_main_search = true;
                            }
                        }
                    });

                ui.separator();

                // -----------------------------------------------------------
                // Center Body
                // -----------------------------------------------------------
                match self.sub_mode {
                    PanelSubMode::Grid => {
                        if let Some(ref banner) = self.wallpaper_banner {
                            ui.image(banner).size(SUPER_PANEL_W - 2.0, 52.0);
                            ui.separator();
                        }
                        self.render_grid_body(ui, settings, dynamic_plugins, waker, &mut act);
                    }
                    PanelSubMode::AddItems => {
                        self.render_add_items_body(ui, settings, dynamic_plugins, &mut act);
                    }
                    PanelSubMode::ColorPicker => {
                        self.render_color_picker_body(ui, picker_focused, &mut act);
                    }
                }

                ui.separator();

                // -----------------------------------------------------------
                // Bottom Bar (? help | hint | Palette wallpaper | Ban block app) — Screenshot 4
                // -----------------------------------------------------------
                ui.row()
                    .w_fill()
                    .h(38)
                    .px(10)
                    .gap(6)
                    .items_center()
                    .bg(header_bg)
                    .children(|ui| {
                        let help_btn = ui
                            .button("")
                            .icon(IconName::Help)
                            .icon_only()
                            .ghost()
                            .small()
                            .tooltip("左键点击运行功能 · 右键点击图标可移除 · Esc 隐藏面板")
                            .response();
                        if help_btn.hovered() {
                            ui.set_cursor(CursorIcon::Pointer);
                        }

                        if let Some(ref hint) = self.status_hint {
                            ui.text(hint).text_sm().muted().w_fill().truncate();
                        } else {
                            ui.spacer();
                        }

                        let wp_btn = ui
                            .button("")
                            .icon(IconName::Palette)
                            .icon_only()
                            .ghost()
                            .small()
                            .tooltip("切换面板个性壁纸风格")
                            .response();
                        if wp_btn.hovered() {
                            ui.set_cursor(CursorIcon::Pointer);
                        }
                        if wp_btn.clicked() {
                            settings.super_panel.wallpaper =
                                cycle_panel_wallpaper(&settings.super_panel.wallpaper).to_string();
                            let _ = settings.save();
                            act.settings_changed = true;
                            self.status_hint = Some("已切换面板主题壁纸".to_string());
                        }

                        let ban_tip = if let Some(ref proc_name) = self.last_fg_process {
                            format!("在 {proc_name} 中屏蔽超级面板弹出")
                        } else {
                            "屏蔽当前应用弹出超级面板".to_string()
                        };
                        let ban_btn = ui
                            .button("")
                            .icon(IconName::Ban)
                            .icon_only()
                            .ghost()
                            .small()
                            .tooltip(ban_tip)
                            .response();
                        if ban_btn.hovered() {
                            ui.set_cursor(CursorIcon::Pointer);
                        }
                        if ban_btn.clicked() {
                            if let Some(proc_name) = self.last_fg_process.clone() {
                                if !settings
                                    .super_panel
                                    .blocked_apps
                                    .iter()
                                    .any(|x| x.eq_ignore_ascii_case(&proc_name))
                                {
                                    settings.super_panel.blocked_apps.push(proc_name.clone());
                                    let _ = settings.save();
                                    act.settings_changed = true;
                                }
                                act.toast =
                                    Some(format!("已屏蔽在 {proc_name} 中弹出超级面板"));
                                act.hide_panel = true;
                            } else {
                                self.status_hint = Some("未检测到可屏蔽的前台进程".to_string());
                            }
                        }
                    });
            });

        act
    }

    fn render_grid_body(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut AppSettings,
        dynamic_plugins: &[InstalledDynamicPlugin],
        waker: Option<Waker>,
        act: &mut SuperPanelActions,
    ) {
        let t = ui.theme();
        let items = settings.super_panel.items.clone();
        let total_cells = items.len() + 1; // +1 for the trailing '+' add button
        let mut clicked_item: Option<SuperPanelItem> = None;
        let mut clicked_unpinned_plugin: Option<(String, String)> = None;
        let mut remove_idx: Option<usize> = None;
        let mut open_add = false;
        let mut translate_query: Option<String> = None;

        let quick_translate_text = if settings.super_panel.quick_translate {
            self.context_clipboard_text
                .as_deref()
                .and_then(extract_quick_translate_english)
        } else {
            None
        };

        let unpinned_plugins: Vec<&InstalledDynamicPlugin> =
            if settings.super_panel.auto_pin_features {
                dynamic_plugins
                    .iter()
                    .filter(|dp| {
                        !settings.is_plugin_disabled(&dp.manifest.id)
                            && !contains_super_panel_kind(
                                &items,
                                &SuperPanelItemKind::Plugin(dp.manifest.id.clone()),
                            )
                    })
                    .take(3)
                    .collect()
            } else {
                Vec::new()
            };

        ui.scroll().fill().children(|ui| {
            ui.column().w_fill().p(10).gap(6).children(|ui| {
                // Context quick action: English quick translate (when enabled & clipboard is short English)
                if let Some(ref en_text) = quick_translate_text {
                    let mut copy_clicked = false;
                    let (_, tr_resp) = ui
                        .row()
                        .w_fill()
                        .px(10)
                        .py(7)
                        .gap(8)
                        .rounded_md()
                        .bg(t.surface)
                        .border(1.0, t.accent.alpha(0.35))
                        .hover(|s| s.bg(t.muted.alpha(0.85)))
                        .items_center()
                        .children_with_response(|ui| {
                            ui.icon(IconName::Globe).size(16).text_color(t.accent);
                            ui.column().w_fill().gap(1).children(|ui| {
                                ui.text("英文快速翻译")
                                    .text_sm()
                                    .font_semibold()
                                    .text_color(t.accent);
                                ui.text(en_text).text_sm().muted().truncate();
                            });
                            let copy_btn = ui
                                .button("")
                                .icon(IconName::Copy)
                                .icon_only()
                                .ghost()
                                .small()
                                .tooltip("复制英文内容")
                                .response();
                            if copy_btn.hovered() {
                                ui.set_cursor(CursorIcon::Pointer);
                            }
                            if copy_btn.clicked() {
                                copy_clicked = true;
                            }
                        });
                    if copy_clicked {
                        ui.copy_text(en_text);
                        act.copied_text = true;
                        self.status_hint = Some("已复制英文文本".to_string());
                    } else if tr_resp.clicked() {
                        translate_query = Some(en_text.clone());
                    }
                    if tr_resp.hovered() {
                        ui.set_cursor(CursorIcon::Pointer);
                    }
                    ui.tooltip(&tr_resp, "点击使用必应词典快速翻译当前英文内容");
                }

                for row_start in (0..total_cells).step_by(3) {
                    ui.row().w_fill().gap(6).children(|ui| {
                        for col in 0..3 {
                            let idx = row_start + col;
                            if idx < items.len() {
                                let item = &items[idx];
                                let bmp =
                                    resolve_super_item_icon(item, dynamic_plugins, waker.clone());
                                let (_, resp) = ui
                                    .column()
                                    .w(94)
                                    .h(92)
                                    .px(6)
                                    .py(8)
                                    .gap(7)
                                    .rounded_lg()
                                    .items_center()
                                    .justify_center()
                                    .hover(|s| s.bg(t.muted.alpha(0.75)))
                                    .children_with_response(|ui| {
                                        ui.image(&bmp).size(36, 36);
                                        ui.text(&item.title)
                                            .text_sm()
                                            .text_align(Align::Center)
                                            .truncate();
                                    });
                                ui.tooltip(&resp, "左键启动 · 右键移出面板");
                                if resp.hovered() {
                                    ui.set_cursor(CursorIcon::Pointer);
                                }
                                if resp.clicked() {
                                    clicked_item = Some(item.clone());
                                } else if resp.secondary_clicked() {
                                    remove_idx = Some(idx);
                                }
                            } else if idx == items.len() {
                                // Trailing big '+' tile (matching Screenshot 4!)
                                let (_, resp) = ui
                                    .column()
                                    .w(94)
                                    .h(92)
                                    .rounded_lg()
                                    .items_center()
                                    .justify_center()
                                    .hover(|s| s.bg(t.muted.alpha(0.65)))
                                    .children_with_response(|ui| {
                                        ui.icon(IconName::Plus)
                                            .size(28)
                                            .text_color(t.muted_foreground);
                                    });
                                ui.tooltip(&resp, "添加插件、系统功能或本地启动项到超级面板");
                                if resp.hovered() {
                                    ui.set_cursor(CursorIcon::Pointer);
                                }
                                if resp.clicked() {
                                    open_add = true;
                                }
                            } else {
                                ui.column().w(94).h(92).children(|_| {});
                            }
                        }
                    });
                }
                // Quick-launch row for unpinned installed plugins when `auto_pin_features` is enabled
                if !unpinned_plugins.is_empty() {
                    ui.separator();
                    ui.row().w_fill().px(2).items_center().gap(4).children(|ui| {
                        ui.icon(IconName::Pin).size(12).text_color(t.muted_foreground);
                        ui.text("启动并自动固定").text_sm().muted();
                    });
                    ui.row().w_fill().gap(6).children(|ui| {
                        for dp in &unpinned_plugins {
                            let bmp = icon_util::get_plugin_bitmap_for(
                                &dp.manifest.id,
                                Some(&dp.dir),
                                Some(&dp.manifest.icon),
                            );
                            let (_, resp) = ui
                                .column()
                                .w(94)
                                .h(74)
                                .px(6)
                                .py(6)
                                .gap(5)
                                .rounded_lg()
                                .bg(t.surface.alpha(0.65))
                                .items_center()
                                .justify_center()
                                .hover(|s| s.bg(t.muted.alpha(0.80)))
                                .children_with_response(|ui| {
                                    ui.image(&bmp).size(28, 28);
                                    ui.text(&dp.manifest.name)
                                        .text_sm()
                                        .text_align(Align::Center)
                                        .truncate();
                                });
                            ui.tooltip(&resp, "点击启动并自动固定到超级面板");
                            if resp.hovered() {
                                ui.set_cursor(CursorIcon::Pointer);
                            }
                            if resp.clicked() {
                                clicked_unpinned_plugin =
                                    Some((dp.manifest.id.clone(), dp.manifest.name.clone()));
                            }
                        }
                    });
                }
            });
        });

        if let Some(en_text) = translate_query {
            let encoded = percent_encode_uri_component(&en_text);
            let url = format!("https://cn.bing.com/dict/search?q={encoded}");
            let preview: String = en_text.chars().take(28).collect();
            win_util::allow_set_foreground_any();
            act.hide_panel = true;
            act.toast = Some(format!("正在翻译：{preview}"));
            std::thread::spawn(move || {
                let _ = win_util::shell_open(&url);
            });
            return;
        }

        if let Some((pid, pname)) = clicked_unpinned_plugin {
            if auto_pin_plugin_if_enabled(settings, &pid, &pname) {
                act.settings_changed = true;
                act.toast = Some(format!("已自动固定「{pname}」到超级面板"));
            }
            act.hide_panel = true;
            act.launch_plugin_id = Some(pid);
            return;
        }

        if open_add {
            self.sub_mode = PanelSubMode::AddItems;
            return;
        }

        if let Some(i) = remove_idx
            && i < settings.super_panel.items.len()
        {
            let removed = settings.super_panel.items.remove(i);
            let _ = settings.save();
            act.settings_changed = true;
            self.status_hint = Some(format!("已移出「{}」", removed.title));
            return;
        }

        if let Some(item) = clicked_item {
            match item.kind {
                SuperPanelItemKind::Builtin(ref code) => match code.as_str() {
                    "show_desktop" => {
                        act.hide_panel = true;
                        win_util::show_desktop();
                    }
                    "lock_screen" => {
                        act.hide_panel = true;
                        win_util::lock_workstation();
                    }
                    "calculator" => {
                        act.hide_panel = true;
                        let _ = win_util::spawn_detached("calc.exe", &[]);
                    }
                    "notepad" => {
                        act.hide_panel = true;
                        let _ = win_util::spawn_detached("notepad.exe", &[]);
                    }
                    "screenshot" | "screenshot_pin" => {
                        win_util::allow_set_foreground_any();
                        act.hide_panel = true;
                        std::thread::spawn(|| {
                            let _ = win_util::shell_open("ms-screenclip:");
                        });
                    }
                    "color_picker" => {
                        self.sub_mode = PanelSubMode::ColorPicker;
                        self.picked_frozen = false;
                        self.picker_blur_frozen = false;
                        self.status_hint = Some("移动鼠标瞄准取色，按空格或点击复制".to_string());
                    }
                    _ => {}
                },
                SuperPanelItemKind::Plugin(ref plugin_id) => {
                    act.hide_panel = true;
                    act.launch_plugin_id = Some(plugin_id.clone());
                }
                SuperPanelItemKind::LocalFile(ref path) => {
                    win_util::allow_set_foreground_any();
                    act.hide_panel = true;
                    let target = path.clone();
                    std::thread::spawn(move || {
                        let _ = win_util::shell_open(&target);
                    });
                }
            }
        }
    }

    fn render_add_items_body(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut AppSettings,
        dynamic_plugins: &[InstalledDynamicPlugin],
        act: &mut SuperPanelActions,
    ) {
        let t = ui.theme();
        let mut to_add: Option<SuperPanelItem> = None;

        ui.scroll().fill().children(|ui| {
            ui.column().w_fill().p(12).gap(10).children(|ui| {
                // 1. Built-in tools
                ui.text("系统内置功能").text_sm().font_semibold().muted();
                let builtins = [
                    ("显示桌面", "show_desktop"),
                    ("锁屏", "lock_screen"),
                    ("计算器", "calculator"),
                    ("记事本", "notepad"),
                    ("截图", "screenshot"),
                    ("截图悬浮", "screenshot_pin"),
                    ("取色", "color_picker"),
                ];
                for (title, code) in builtins {
                    let kind = SuperPanelItemKind::Builtin(code.into());
                    let id = canonical_super_panel_item_id(&kind);
                    let exists = contains_super_panel_kind(&settings.super_panel.items, &kind);
                    let bmp = icon_util::get_plugin_bitmap(&id);
                    ui.row()
                        .w_fill()
                        .px(8)
                        .py(6)
                        .gap(8)
                        .rounded_md()
                        .bg(t.surface)
                        .items_center()
                        .children(|ui| {
                            ui.image(&bmp).size(24, 24);
                            ui.text(title).text_sm().w_fill();
                            if exists {
                                ui.badge("已添加");
                            } else if ui.button("添加").primary().small().clicked() {
                                to_add = Some(SuperPanelItem {
                                    id,
                                    title: title.into(),
                                    kind,
                                });
                            }
                        });
                }

                // 2. Installed plugins
                if !dynamic_plugins.is_empty() {
                    ui.text("已安装插件").text_sm().font_semibold().muted();
                    for dp in dynamic_plugins {
                        let kind = SuperPanelItemKind::Plugin(dp.manifest.id.clone());
                        let id = canonical_super_panel_item_id(&kind);
                        let exists = contains_super_panel_kind(&settings.super_panel.items, &kind);
                        let bmp = icon_util::get_plugin_bitmap_for(
                            &dp.manifest.id,
                            Some(&dp.dir),
                            Some(&dp.manifest.icon),
                        );
                        ui.row()
                            .w_fill()
                            .px(8)
                            .py(6)
                            .gap(8)
                            .rounded_md()
                            .bg(t.surface)
                            .items_center()
                            .children(|ui| {
                                ui.image(&bmp).size(24, 24);
                                ui.text(&dp.manifest.name).text_sm().w_fill().truncate();
                                if exists {
                                    ui.badge("已添加");
                                } else if ui.button("添加").primary().small().clicked() {
                                    to_add = Some(SuperPanelItem {
                                        id,
                                        title: dp.manifest.name.clone(),
                                        kind,
                                    });
                                }
                            });
                    }
                }

                // 3. Local launch files
                if !settings.local_launch_items.is_empty() {
                    ui.text("本地启动文件").text_sm().font_semibold().muted();
                    for ll in &settings.local_launch_items {
                        let kind = SuperPanelItemKind::LocalFile(ll.path.clone());
                        let id = canonical_super_panel_item_id(&kind);
                        let exists = contains_super_panel_kind(&settings.super_panel.items, &kind);
                        let bmp = icon_util::get_plugin_bitmap("local-launch");
                        ui.row()
                            .w_fill()
                            .px(8)
                            .py(6)
                            .gap(8)
                            .rounded_md()
                            .bg(t.surface)
                            .items_center()
                            .children(|ui| {
                                ui.image(&bmp).size(24, 24);
                                ui.text(&ll.name).text_sm().w_fill().truncate();
                                if exists {
                                    ui.badge("已添加");
                                } else if ui.button("添加").primary().small().clicked() {
                                    to_add = Some(SuperPanelItem {
                                        id,
                                        title: ll.name.clone(),
                                        kind,
                                    });
                                }
                            });
                    }
                }
            });
        });

        if let Some(item) = to_add {
            if !contains_super_panel_kind(&settings.super_panel.items, &item.kind) {
                self.status_hint = Some(format!("已添加「{}」到面板", item.title));
                settings.super_panel.items.push(item);
                let _ = settings.save();
                act.settings_changed = true;
            }
        }
    }

    fn render_color_picker_body(
        &mut self,
        ui: &mut Ui<'_>,
        panel_focused: bool,
        act: &mut SuperPanelActions,
    ) {
        let t = ui.theme();
        // Auto-freeze when the panel loses focus so we stop 31 FPS GetPixel polling in background.
        if !panel_focused && !self.picked_frozen {
            self.picked_frozen = true;
            self.picker_blur_frozen = true;
        }

        if !self.picked_frozen {
            if let Some((cx, cy)) = win_util::cursor_pos() {
                self.picked_pos = (cx, cy);
                if let Some(rgb) = win_util::sample_screen_pixel(cx, cy) {
                    self.picked_rgb = rgb;
                }
            }
            ui.request_repaint_after(Duration::from_millis(32));
        }

        let (r, g, b) = self.picked_rgb;
        let hex = format!("#{r:02X}{g:02X}{b:02X}");
        let rgb_str = format!("rgb({r}, {g}, {b})");
        let swatch = Color::hex(((r as u32) << 16) | ((g as u32) << 8) | (b as u32));

        if ui.take_key(Key::Space) || ui.take_key(Key::Enter) {
            self.picked_frozen = true;
            self.picker_blur_frozen = false;
            ui.copy_text(&hex);
            act.copied_text = true;
            act.toast = Some(format!("已复制屏幕色值 {hex}"));
            self.status_hint = Some(format!("✓ 已复制 {hex}"));
        }

        let mut button_handled = false;
        let (_, body_resp) = ui
            .column()
            .fill()
            .p(16)
            .gap(14)
            .items_center()
            .justify_center()
            .children_with_response(|ui| {
                ui.row()
                    .size(120, 120)
                    .rounded_lg()
                    .bg(swatch)
                    .border(2.0, t.border_strong)
                    .children(|_| {});

                ui.text(&hex).font_semibold();
                ui.text(format_args!(
                    "{rgb_str}  ·  ({}, {})",
                    self.picked_pos.0, self.picked_pos.1
                ))
                .text_sm()
                .muted();

                ui.text(if self.picker_blur_frozen {
                    "窗口已失焦，点击面板恢复取色"
                } else if self.picked_frozen {
                    "已锁定颜色，点击下方按钮复制或重新采样"
                } else {
                    "移动鼠标到屏幕任意位置实时取色，按空格键锁定并复制"
                })
                .text_sm()
                .muted()
                .text_align(Align::Center);

                ui.row().gap(8).children(|ui| {
                    if ui
                        .button(if self.picked_frozen {
                            "继续取色"
                        } else {
                            "锁定颜色"
                        })
                        .outline()
                        .small()
                        .clicked()
                    {
                        button_handled = true;
                        self.picked_frozen = !self.picked_frozen;
                        self.picker_blur_frozen = false;
                    }
                    if ui
                        .button(format!("复制 {hex}"))
                        .icon(IconName::Copy)
                        .primary()
                        .small()
                        .clicked()
                    {
                        button_handled = true;
                        ui.copy_text(&hex);
                        act.copied_text = true;
                        act.toast = Some(format!("已复制色值 {hex}"));
                        act.hide_panel = true;
                    }
                    if ui.button("复制 RGB").outline().small().clicked() {
                        button_handled = true;
                        ui.copy_text(&rgb_str);
                        act.copied_text = true;
                        act.toast = Some(format!("已复制 {rgb_str}"));
                        act.hide_panel = true;
                    }
                });
            });

        if self.picker_blur_frozen && !button_handled && body_resp.clicked() {
            self.picked_frozen = false;
            self.picker_blur_frozen = false;
        }
    }
}

#[derive(Clone, Copy)]
struct LogicalMonitorSpec {
    bounds: Rect,
    work_area: Rect,
    scale: f32,
    primary: bool,
}

impl From<&Monitor> for LogicalMonitorSpec {
    fn from(m: &Monitor) -> Self {
        Self {
            bounds: m.bounds,
            work_area: m.work_area,
            scale: m.scale,
            primary: m.primary,
        }
    }
}

/// Maps physical cursor coordinates `(sx, sy)` into CPUI's logical desktop coordinate space using
/// the target monitor's own logical bounds, work area, and DPI scale factor.
pub fn compute_super_panel_pos(
    sx: i32,
    sy: i32,
    phys_monitors: &[win_util::DisplayMonitorInfo],
    logical_monitors: &[Monitor],
) -> Option<(f32, f32)> {
    let specs: Vec<LogicalMonitorSpec> = logical_monitors.iter().map(Into::into).collect();
    compute_super_panel_pos_specs(sx, sy, phys_monitors, &specs)
}

fn compute_super_panel_pos_specs(
    sx: i32,
    sy: i32,
    phys_monitors: &[win_util::DisplayMonitorInfo],
    logical_monitors: &[LogicalMonitorSpec],
) -> Option<(f32, f32)> {
    if phys_monitors.is_empty() || logical_monitors.is_empty() {
        return None;
    }

    // 1. Find the physical monitor containing `(sx, sy)`, or the nearest monitor if slightly outside.
    let phys_idx = phys_monitors
        .iter()
        .position(|m| sx >= m.x && sx < m.x + m.width && sy >= m.y && sy < m.y + m.height)
        .or_else(|| {
            phys_monitors
                .iter()
                .enumerate()
                .min_by_key(|(_, m)| {
                    let dx = (m.x - sx).max(sx - (m.x + m.width)).max(0) as i64;
                    let dy = (m.y - sy).max(cy_dist(sy, m.y, m.height)).max(0) as i64;
                    dx * dx + dy * dy
                })
                .map(|(i, _)| i)
        })?;
    let phys = &phys_monitors[phys_idx];

    // 2. Match `phys` to its corresponding CPUI logical `Monitor`.
    let mon = match_logical_monitor(phys_idx, phys, phys_monitors.len(), logical_monitors)?;

    // 3. Convert `(sx, sy)` into `mon`'s logical coordinate frame using `mon.scale` (exact inverse
    //    of `cpui::platform::screens::Screen::physical_point`) and clamp inside `mon.work_area`.
    let scale = mon.scale.max(1.0);
    let cursor_lx = mon.bounds.x + (sx - phys.x) as f32 / scale;
    let cursor_ly = mon.bounds.y + (sy - phys.y) as f32 / scale;
    let wa = mon.work_area;
    let lx = (cursor_lx - SUPER_PANEL_W * 0.5)
        .clamp(wa.x + 8.0, (wa.x + wa.w - SUPER_PANEL_W - 8.0).max(wa.x + 8.0));
    let ly = (cursor_ly - 26.0)
        .clamp(wa.y + 8.0, (wa.y + wa.h - SUPER_PANEL_H - 8.0).max(wa.y + 8.0));
    Some((lx, ly))
}

#[inline]
fn cy_dist(sy: i32, my: i32, mh: i32) -> i32 {
    (my - sy).max(sy - (my + mh))
}

/// Computes the logical top-left position for centering a window of `window_w` near the top
/// of whichever monitor currently contains the physical cursor `(cx, cy)`.
pub fn compute_cursor_monitor_center_pos(
    cx: i32,
    cy: i32,
    window_w: f32,
    phys_monitors: &[win_util::DisplayMonitorInfo],
    logical_monitors: &[Monitor],
) -> Option<(f32, f32)> {
    let specs: Vec<LogicalMonitorSpec> = logical_monitors.iter().map(Into::into).collect();
    if phys_monitors.is_empty() || specs.is_empty() {
        return None;
    }
    let phys_idx = phys_monitors
        .iter()
        .position(|m| cx >= m.x && cx < m.x + m.width && cy >= m.y && cy < m.y + m.height)
        .or_else(|| {
            phys_monitors
                .iter()
                .enumerate()
                .min_by_key(|(_, m)| {
                    let dx = (m.x - cx).max(cx - (m.x + m.width)).max(0) as i64;
                    let dy = (m.y - cy).max(cy - (m.y + m.height)).max(0) as i64;
                    dx * dx + dy * dy
                })
                .map(|(i, _)| i)
        })?;
    let phys = &phys_monitors[phys_idx];
    let mon = match_logical_monitor(phys_idx, phys, phys_monitors.len(), &specs)?;
    let wa = mon.work_area;
    let target_x = wa.x + ((wa.w - window_w) * 0.5).max(16.0);
    let target_y = wa.y + (wa.h * 0.18).clamp(48.0, 220.0);
    Some((target_x, target_y))
}

/// Checks whether at least a usable portion of a window rect `(x, y, w, h)` lies inside any
/// currently connected monitor's work area (preventing off-screen restoration when unplugging monitors).
pub fn is_logical_rect_visible(
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    monitors: &[Monitor],
) -> bool {
    if !x.is_finite() || !y.is_finite() {
        return false;
    }
    monitors.iter().any(|m| {
        let a = m.work_area;
        let overlap_w = (x + w).min(a.x + a.w) - x.max(a.x);
        let overlap_h = (y + h).min(a.y + a.h) - y.max(a.y);
        overlap_w >= 80.0 && overlap_h >= 40.0
    })
}

fn monitor_matches_phys_size(
    mon: &LogicalMonitorSpec,
    phys: &win_util::DisplayMonitorInfo,
) -> bool {
    let pw = mon.bounds.w * mon.scale.max(1.0);
    let ph = mon.bounds.h * mon.scale.max(1.0);
    (pw - phys.width as f32).abs() <= 4.0 && (ph - phys.height as f32).abs() <= 4.0
}

fn match_logical_monitor<'a>(
    phys_idx: usize,
    phys: &win_util::DisplayMonitorInfo,
    phys_count: usize,
    logical_monitors: &'a [LogicalMonitorSpec],
) -> Option<&'a LogicalMonitorSpec> {
    if phys_count == logical_monitors.len()
        && let Some(direct) = logical_monitors.get(phys_idx)
        && direct.primary == phys.is_primary
        && monitor_matches_phys_size(direct, phys)
    {
        return Some(direct);
    }

    let size_candidates: Vec<&LogicalMonitorSpec> = logical_monitors
        .iter()
        .filter(|m| m.primary == phys.is_primary && monitor_matches_phys_size(m, phys))
        .collect();
    if size_candidates.len() == 1 {
        return Some(size_candidates[0]);
    }
    if !size_candidates.is_empty() {
        let sign_x = phys.x.signum();
        let sign_y = phys.y.signum();
        if let Some(m) = size_candidates.iter().copied().find(|m| {
            let mx = if m.bounds.x.abs() < 1.0 {
                0
            } else if m.bounds.x > 0.0 {
                1
            } else {
                -1
            };
            let my = if m.bounds.y.abs() < 1.0 {
                0
            } else if m.bounds.y > 0.0 {
                1
            } else {
                -1
            };
            mx == sign_x && my == sign_y
        }) {
            return Some(m);
        }
        return Some(size_candidates[0]);
    }

    logical_monitors
        .iter()
        .find(|m| m.primary == phys.is_primary)
        .or_else(|| logical_monitors.first())
}

/// Checks if `text` is a short English word/phrase suitable for quick translation (1..=200 chars,
/// mostly ASCII letters, excluding URLs and filesystem paths).
pub fn extract_quick_translate_english(text: &str) -> Option<String> {
    let normalized = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let char_len = normalized.chars().count();
    if !(1..=200).contains(&char_len) {
        return None;
    }
    let lower = normalized.to_ascii_lowercase();
    if lower.starts_with("http://")
        || lower.starts_with("https://")
        || lower.starts_with("www.")
        || lower.starts_with("\\\\")
        || normalized.contains(":\\")
    {
        return None;
    }

    let mut alpha_count = 0usize;
    let mut non_space_count = 0usize;
    for ch in normalized.chars() {
        if !ch.is_ascii() || ch.is_ascii_control() {
            return None;
        }
        if !ch.is_ascii_whitespace() {
            non_space_count += 1;
            if ch.is_ascii_alphabetic() {
                alpha_count += 1;
            }
        }
    }
    if alpha_count == 0 || alpha_count * 2 < non_space_count {
        return None;
    }
    Some(normalized)
}

/// RFC 3986 percent-encoding for safe query parameters.
pub fn percent_encode_uri_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 16);
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn load_custom_wallpaper(path: &str) -> Option<(Bitmap, Color, Color)> {
    let p = Path::new(path);
    let meta = std::fs::metadata(p).ok()?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_WALLPAPER_FILE_BYTES {
        return None;
    }
    let bytes = std::fs::read(p).ok()?;
    let src_bmp = if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Bitmap::from_png(&bytes).ok()?
    } else {
        decode_non_png_wallpaper_windows(path)?
    };
    build_wallpaper_banner_and_tints(&src_bmp, 628, 104)
}

fn decode_non_png_wallpaper_windows(path: &str) -> Option<Bitmap> {
    let tmp = std::env::temp_dir().join(format!(
        "rtools_wp_{}_{}.png",
        std::process::id(),
        Instant::now().elapsed().as_nanos()
    ));
    let src_esc = path.replace('\'', "''");
    let dst_esc = tmp.to_string_lossy().replace('\'', "''");
    let script = format!(
        "Add-Type -AssemblyName System.Drawing; \
         $img = [System.Drawing.Image]::FromFile('{src_esc}'); \
         try {{ \
           $tw = 628; $th = 104; \
           $scale = [Math]::Max($tw / $img.Width, $th / $img.Height); \
           $sw = [int][Math]::Round($tw / $scale); \
           $sh = [int][Math]::Round($th / $scale); \
           $sx = [int][Math]::Max(0, ($img.Width - $sw) / 2); \
           $sy = [int][Math]::Max(0, ($img.Height - $sh) / 2); \
           $bmp = New-Object System.Drawing.Bitmap($tw, $th); \
           try {{ \
             $g = [System.Drawing.Graphics]::FromImage($bmp); \
             $g.InterpolationMode = [System.Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic; \
             $g.DrawImage($img, (New-Object System.Drawing.Rectangle(0,0,$tw,$th)), $sx, $sy, $sw, $sh, [System.Drawing.GraphicsUnit]::Pixel); \
             $g.Dispose(); \
             $bmp.Save('{dst_esc}', [System.Drawing.Imaging.ImageFormat]::Png); \
           }} finally {{ $bmp.Dispose(); }} \
         }} finally {{ $img.Dispose(); }}"
    );
    let out = Command::new("powershell.exe")
        .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &script])
        .creation_flags(win_util::CREATE_NO_WINDOW)
        .output()
        .ok()?;
    let png_bytes = if out.status.success() {
        std::fs::read(&tmp).ok()
    } else {
        None
    };
    let _ = std::fs::remove_file(&tmp);
    Bitmap::from_png(&png_bytes?).ok()
}

fn build_wallpaper_banner_and_tints(
    src: &Bitmap,
    target_w: u32,
    target_h: u32,
) -> Option<(Bitmap, Color, Color)> {
    let (sw, sh) = src.size();
    if sw == 0 || sh == 0 || target_w == 0 || target_h == 0 {
        return None;
    }
    let rgba = src.rgba();

    // Compute average dominant color via strided sampling
    let step_x = (sw / 32).max(1);
    let step_y = (sh / 32).max(1);
    let mut r_sum = 0u64;
    let mut g_sum = 0u64;
    let mut b_sum = 0u64;
    let mut count = 0u64;
    let mut y = 0;
    while y < sh {
        let mut x = 0;
        while x < sw {
            let idx = ((y * sw + x) * 4) as usize;
            if idx + 3 < rgba.len() && rgba[idx + 3] > 32 {
                r_sum += rgba[idx] as u64;
                g_sum += rgba[idx + 1] as u64;
                b_sum += rgba[idx + 2] as u64;
                count += 1;
            }
            x += step_x;
        }
        y += step_y;
    }
    let avg = if count > 0 {
        let r = (r_sum / count) as u32;
        let g = (g_sum / count) as u32;
        let b = (b_sum / count) as u32;
        Color::hex((r << 16) | (g << 8) | b)
    } else {
        Color::hex(0x3b82f6)
    };
    let tint_dark = Color::hex(0x1e2028).mix(avg, 0.22);
    let tint_light = Color::hex(0xf6f8fc).mix(avg, 0.14);

    // Center-crop (cover) & bilinear-resample into banner bitmap
    let scale = (target_w as f32 / sw as f32).max(target_h as f32 / sh as f32);
    let crop_w = (target_w as f32 / scale).min(sw as f32);
    let crop_h = (target_h as f32 / scale).min(sh as f32);
    let crop_x0 = ((sw as f32 - crop_w) * 0.5).max(0.0);
    let crop_y0 = ((sh as f32 - crop_h) * 0.5).max(0.0);

    let mut out = vec![0u8; (target_w * target_h * 4) as usize];
    for dy in 0..target_h {
        let fy = crop_y0 + (dy as f32 + 0.5) * crop_h / target_h as f32 - 0.5;
        let y0 = fy.floor().clamp(0.0, (sh - 1) as f32) as u32;
        let y1 = (y0 + 1).min(sh - 1);
        let ty = (fy - y0 as f32).clamp(0.0, 1.0);

        for dx in 0..target_w {
            let fx = crop_x0 + (dx as f32 + 0.5) * crop_w / target_w as f32 - 0.5;
            let x0 = fx.floor().clamp(0.0, (sw - 1) as f32) as u32;
            let x1 = (x0 + 1).min(sw - 1);
            let tx = (fx - x0 as f32).clamp(0.0, 1.0);

            let p00 = ((y0 * sw + x0) * 4) as usize;
            let p10 = ((y0 * sw + x1) * 4) as usize;
            let p01 = ((y1 * sw + x0) * 4) as usize;
            let p11 = ((y1 * sw + x1) * 4) as usize;
            let dst = ((dy * target_w + dx) * 4) as usize;

            for c in 0..4 {
                let top = rgba[p00 + c] as f32 * (1.0 - tx) + rgba[p10 + c] as f32 * tx;
                let bot = rgba[p01 + c] as f32 * (1.0 - tx) + rgba[p11 + c] as f32 * tx;
                out[dst + c] = (top * (1.0 - ty) + bot * ty).round().clamp(0.0, 255.0) as u8;
            }
        }
    }

    let banner = Bitmap::from_rgba(target_w, target_h, out)?;
    Some((banner, tint_dark, tint_light))
}

fn resolve_super_item_icon(
    item: &SuperPanelItem,
    dynamic_plugins: &[InstalledDynamicPlugin],
    waker: Option<Waker>,
) -> Bitmap {
    match &item.kind {
        SuperPanelItemKind::Builtin(code) => icon_util::get_plugin_bitmap(&format!("sp:{code}")),
        SuperPanelItemKind::Plugin(pid) => {
            if let Some(dp) = dynamic_plugins.iter().find(|d| d.manifest.id == *pid) {
                icon_util::get_plugin_bitmap_for(
                    &dp.manifest.id,
                    Some(&dp.dir),
                    Some(&dp.manifest.icon),
                )
            } else {
                icon_util::get_plugin_bitmap(pid)
            }
        }
        SuperPanelItemKind::LocalFile(path) => {
            let target = LaunchTarget::ShellPath(path.clone());
            icon_util::get_app_icon_nonblocking(&target, waker)
                .unwrap_or_else(|| icon_util::get_plugin_bitmap("local-launch"))
        }
    }
}

fn resolve_panel_bg(wp: &str, dark: bool, default_bg: Color) -> Color {
    match wp.trim() {
        "preset:midnight" => Color::hex(0x1b2234),
        "preset:aurora" => Color::hex(0x16262e),
        "preset:carbon" => Color::hex(0x17171a),
        _ => {
            if dark {
                Color::hex(0x2b2b2f)
            } else {
                default_bg
            }
        }
    }
}

fn cycle_panel_wallpaper(cur: &str) -> &'static str {
    match cur.trim() {
        "" => "preset:midnight",
        "preset:midnight" => "preset:aurora",
        "preset:aurora" => "preset:carbon",
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cpui::Rect;
    use launcher_core::win_util::DisplayMonitorInfo;

    #[test]
    fn float_ball_default_pos_is_visible_on_scaled_display() {
        // 1920x1080 @ 150% DPI => 1280x693 logical work area
        let pos = default_float_ball_pos_in_rect(0.0, 0.0, 1280.0, 693.0);
        assert!(is_float_ball_pos_in_rect(pos, 0.0, 0.0, 1280.0, 693.0));
        // Previously buggy physical coord (1832, 860) would be off-screen on 1280x693 logical!
        assert!(!is_float_ball_pos_in_rect((1832.0, 860.0), 0.0, 0.0, 1280.0, 693.0));
        assert!(!is_float_ball_pos_in_rect((f32::NAN, 100.0), 0.0, 0.0, 1280.0, 693.0));
    }

    #[test]
    fn super_panel_pos_handles_heterogeneous_dpi_monitors() {
        // Primary: 1920x1080 @ 150% => logical (0, 0, 1280, 720)
        // Secondary on right: physical (1920, 0, 1920, 1080) @ 100% => logical (1280, 0, 1920, 1080)
        let phys = vec![
            DisplayMonitorInfo {
                index: 0,
                name: "Primary".into(),
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                is_primary: true,
            },
            DisplayMonitorInfo {
                index: 1,
                name: "Right".into(),
                x: 1920,
                y: 0,
                width: 1920,
                height: 1080,
                is_primary: false,
            },
        ];
        let logical = vec![
            LogicalMonitorSpec {
                bounds: Rect::new(0.0, 0.0, 1280.0, 720.0),
                work_area: Rect::new(0.0, 0.0, 1280.0, 693.0),
                scale: 1.5,
                primary: true,
            },
            LogicalMonitorSpec {
                bounds: Rect::new(1280.0, 0.0, 1920.0, 1080.0),
                work_area: Rect::new(1280.0, 0.0, 1920.0, 1040.0),
                scale: 1.0,
                primary: false,
            },
        ];

        // Cursor in center of right 100% monitor: physical (2880, 540) => logical (2240, 540)
        let (lx, ly) = compute_super_panel_pos_specs(2880, 540, &phys, &logical).unwrap();
        assert!((lx - (2240.0 - SUPER_PANEL_W * 0.5)).abs() < 0.5);
        assert!((ly - (540.0 - 26.0)).abs() < 0.5);
        assert!(lx >= 1288.0 && lx + SUPER_PANEL_W <= 1280.0 + 1920.0 - 8.0);
    }

    #[test]
    fn super_panel_kind_dedup_unifies_legacy_and_canonical_ids() {
        let items = vec![
            SuperPanelItem {
                id: "plugin:foo".into(),
                title: "Foo".into(),
                kind: SuperPanelItemKind::Plugin("foo".into()),
            },
            SuperPanelItem {
                id: "sp:app:notepad".into(),
                title: "Notepad".into(),
                kind: SuperPanelItemKind::LocalFile(r"C:\Windows\notepad.exe".into()),
            },
        ];
        assert!(contains_super_panel_kind(
            &items,
            &SuperPanelItemKind::Plugin("foo".into())
        ));
        assert!(contains_super_panel_kind(
            &items,
            &SuperPanelItemKind::LocalFile("c:/windows/notepad.exe".into())
        ));
        assert_eq!(
            canonical_super_panel_item_id(&SuperPanelItemKind::Plugin("foo".into())),
            "sp:plugin:foo"
        );
    }

    #[test]
    fn quick_translate_filters_english_and_percent_encodes_safely() {
        assert_eq!(
            extract_quick_translate_english("  hello   world! "),
            Some("hello world!".to_string())
        );
        assert_eq!(extract_quick_translate_english("你好世界"), None);
        assert_eq!(
            extract_quick_translate_english("https://example.com/foo"),
            None
        );
        assert_eq!(extract_quick_translate_english(r"C:\Users\demo.txt"), None);
        assert_eq!(extract_quick_translate_english("123456"), None);
        assert_eq!(
            percent_encode_uri_component("hello world & rust+2026"),
            "hello%20world%20%26%20rust%2B2026"
        );
    }

    #[test]
    fn float_ball_menu_pos_stays_inside_monitor_and_flips_above_near_bottom() {
        let mon = LogicalMonitorSpec {
            bounds: Rect::new(0.0, 0.0, 1920.0, 1080.0),
            work_area: Rect::new(0.0, 0.0, 1920.0, 1040.0),
            scale: 1.0,
            primary: true,
        };
        // Normal middle-right ball -> menu appears directly below ball and stays inside right edge
        let (mx, my) = compute_float_ball_menu_pos_specs((1850.0, 400.0), &[mon]);
        assert!(mx >= 6.0 && mx + FLOAT_BALL_MENU_W <= 1920.0 - 5.9);
        assert!((my - (400.0 + FLOAT_BALL_SIZE + 4.0)).abs() < 0.5);

        // Near bottom edge -> menu flips above ball cleanly
        let (_, my_bot) = compute_float_ball_menu_pos_specs((1850.0, 960.0), &[mon]);
        assert!(my_bot < 960.0);
        assert!(my_bot + FLOAT_BALL_MENU_H <= 960.0);
    }
}

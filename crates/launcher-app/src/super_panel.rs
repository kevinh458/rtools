use cpui::{Align, Bitmap, Color, CursorIcon, IconName, Key, Monitor, Ui, Waker, Window};
use launcher_core::app_scanner::LaunchTarget;
use launcher_core::icon_util;
use launcher_core::plugin::InstalledDynamicPlugin;
use launcher_core::settings::{AppSettings, SuperPanelItem, SuperPanelItemKind};
use launcher_core::win_util;
use std::time::{Duration, Instant};

pub fn float_ball_window() -> Window {
    Window::named("float_ball")
}

pub fn super_panel_window() -> Window {
    Window::named("super_panel")
}

pub const SUPER_PANEL_W: f32 = 316.0;
pub const SUPER_PANEL_H: f32 = 438.0;
pub const FLOAT_BALL_SIZE: f32 = 58.0;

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
    pub open_super_panel: bool,
    pub pos_changed: Option<(f32, f32)>,
}

#[derive(Default)]
pub struct SuperPanelActions {
    pub hide_panel: bool,
    pub open_main_search: bool,
    pub launch_plugin_id: Option<String>,
    pub settings_changed: bool,
    pub toast: Option<String>,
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
                ui.tooltip(&resp, "RTools 悬浮球 · 左键呼出搜索 / 拖动移位 / 右键超级面板");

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
                    act.open_super_panel = true;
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
    // Real-time screen color picker state
    picked_rgb: (u8, u8, u8),
    picked_pos: (i32, i32),
    picked_frozen: bool,
}

impl Default for SuperPanelState {
    fn default() -> Self {
        Self::new()
    }
}

impl SuperPanelState {
    pub fn new() -> Self {
        Self {
            sub_mode: PanelSubMode::Grid,
            shown_at: None,
            was_focused: false,
            target_screen_pos: None,
            pending_reposition: false,
            last_fg_process: None,
            hwnd_configured: false,
            status_hint: None,
            picked_rgb: (59, 130, 246),
            picked_pos: (0, 0),
            picked_frozen: false,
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
        self.picked_frozen = false;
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

        // Position near mouse cursor, clamped safely inside the cursor monitor's work area
        if self.pending_reposition {
            self.pending_reposition = false;
            if let Some((sx, sy)) = self.target_screen_pos {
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
                    lx = lx.clamp(wx + 8.0, (wx + ww - SUPER_PANEL_W - 8.0).max(wx + 8.0));
                    ly = ly.clamp(wy + 8.0, (wy + wh - SUPER_PANEL_H - 8.0).max(wy + 8.0));
                }
                ui.set_window_position(lx, ly);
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
        let panel_bg = resolve_panel_bg(&settings.super_panel.wallpaper, t.is_dark(), t.background);
        let header_bg = if t.is_dark() {
            panel_bg.mix(Color::hex(0x000000), 0.16)
        } else {
            t.surface
        };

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
                        self.render_grid_body(ui, settings, dynamic_plugins, waker, &mut act);
                    }
                    PanelSubMode::AddItems => {
                        self.render_add_items_body(ui, settings, dynamic_plugins, &mut act);
                    }
                    PanelSubMode::ColorPicker => {
                        self.render_color_picker_body(ui, &mut act);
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
        let mut remove_idx: Option<usize> = None;
        let mut open_add = false;

        ui.scroll().fill().children(|ui| {
            ui.column().w_fill().p(10).gap(6).children(|ui| {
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
            });
        });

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
                        act.hide_panel = true;
                        let _ = win_util::shell_open("ms-screenclip:");
                    }
                    "color_picker" => {
                        self.sub_mode = PanelSubMode::ColorPicker;
                        self.picked_frozen = false;
                        self.status_hint = Some("移动鼠标瞄准取色，按空格或点击复制".to_string());
                    }
                    _ => {}
                },
                SuperPanelItemKind::Plugin(ref plugin_id) => {
                    act.hide_panel = true;
                    act.launch_plugin_id = Some(plugin_id.clone());
                }
                SuperPanelItemKind::LocalFile(ref path) => {
                    act.hide_panel = true;
                    if let Err(e) = win_util::shell_open(path) {
                        act.toast = Some(e);
                    }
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
                    ("sp:show_desktop", "显示桌面", "show_desktop"),
                    ("sp:lock_screen", "锁屏", "lock_screen"),
                    ("sp:calculator", "计算器", "calculator"),
                    ("sp:notepad", "记事本", "notepad"),
                    ("sp:screenshot", "截图", "screenshot"),
                    ("sp:screenshot_pin", "截图悬浮", "screenshot_pin"),
                    ("sp:color_picker", "取色", "color_picker"),
                ];
                for (id, title, code) in builtins {
                    let exists = settings.super_panel.items.iter().any(|it| it.id == id);
                    let bmp = icon_util::get_plugin_bitmap(id);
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
                                    id: id.into(),
                                    title: title.into(),
                                    kind: SuperPanelItemKind::Builtin(code.into()),
                                });
                            }
                        });
                }

                // 2. Installed plugins
                if !dynamic_plugins.is_empty() {
                    ui.text("已安装插件").text_sm().font_semibold().muted();
                    for dp in dynamic_plugins {
                        let id = format!("plugin:{}", dp.manifest.id);
                        let exists = settings.super_panel.items.iter().any(|it| it.id == id);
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
                                        kind: SuperPanelItemKind::Plugin(dp.manifest.id.clone()),
                                    });
                                }
                            });
                    }
                }

                // 3. Local launch files
                if !settings.local_launch_items.is_empty() {
                    ui.text("本地启动文件").text_sm().font_semibold().muted();
                    for ll in &settings.local_launch_items {
                        let id = format!("file:{}", ll.id);
                        let exists = settings.super_panel.items.iter().any(|it| it.id == id);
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
                                        kind: SuperPanelItemKind::LocalFile(ll.path.clone()),
                                    });
                                }
                            });
                    }
                }
            });
        });

        if let Some(item) = to_add {
            self.status_hint = Some(format!("已添加「{}」到面板", item.title));
            settings.super_panel.items.push(item);
            let _ = settings.save();
            act.settings_changed = true;
        }
    }

    fn render_color_picker_body(&mut self, ui: &mut Ui<'_>, act: &mut SuperPanelActions) {
        let t = ui.theme();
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
            ui.copy_text(&hex);
            act.toast = Some(format!("已复制屏幕色值 {hex}"));
            self.status_hint = Some(format!("✓ 已复制 {hex}"));
        }

        ui.column()
            .fill()
            .p(16)
            .gap(14)
            .items_center()
            .justify_center()
            .children(|ui| {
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

                ui.text(if self.picked_frozen {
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
                        self.picked_frozen = !self.picked_frozen;
                    }
                    if ui
                        .button(format!("复制 {hex}"))
                        .icon(IconName::Copy)
                        .primary()
                        .small()
                        .clicked()
                    {
                        ui.copy_text(&hex);
                        act.toast = Some(format!("已复制色值 {hex}"));
                        act.hide_panel = true;
                    }
                    if ui.button("复制 RGB").outline().small().clicked() {
                        ui.copy_text(&rgb_str);
                        act.toast = Some(format!("已复制 {rgb_str}"));
                        act.hide_panel = true;
                    }
                });
            });
    }
}

fn resolve_super_item_icon(
    item: &SuperPanelItem,
    dynamic_plugins: &[InstalledDynamicPlugin],
    waker: Option<Waker>,
) -> Bitmap {
    match &item.kind {
        SuperPanelItemKind::Builtin(_) => icon_util::get_plugin_bitmap(&item.id),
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

    #[test]
    fn float_ball_default_pos_is_visible_on_scaled_display() {
        // 1920x1080 @ 150% DPI => 1280x693 logical work area
        let pos = default_float_ball_pos_in_rect(0.0, 0.0, 1280.0, 693.0);
        assert!(is_float_ball_pos_in_rect(pos, 0.0, 0.0, 1280.0, 693.0));
        // Previously buggy physical coord (1832, 860) would be off-screen on 1280x693 logical!
        assert!(!is_float_ball_pos_in_rect((1832.0, 860.0), 0.0, 0.0, 1280.0, 693.0));
        assert!(!is_float_ball_pos_in_rect((f32::NAN, 100.0), 0.0, 0.0, 1280.0, 693.0));
    }
}

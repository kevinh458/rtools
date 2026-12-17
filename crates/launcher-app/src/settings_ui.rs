use cpui::{Bitmap, Color, CursorIcon, IconName, Ui, Waker};
use launcher_core::db::{self, CloudSyncProvider, NamespaceStat};
use launcher_core::icon_util;
use launcher_core::plugin::InstalledDynamicPlugin;
use launcher_core::settings::{
    AccentPreset, AppSettings, AppearanceMode, HotkeyPreset, ShowAnimationMode, WindowPlaceMode,
};
use launcher_core::store::{self, AppReleaseInfo};
use launcher_core::win_util;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    General,
    Appearance,
    Indexing,
    Plugins,
    DataSync,
    About,
}

impl SettingsTab {
    const ALL: &'static [(SettingsTab, &'static str, IconName)] = &[
        (SettingsTab::General, "常规设置", IconName::Settings),
        (SettingsTab::Appearance, "外观与流畅度", IconName::Sun),
        (SettingsTab::Indexing, "应用与索引", IconName::Search),
        (SettingsTab::Plugins, "已装插件", IconName::Package),
        (SettingsTab::DataSync, "数据与云同步", IconName::Cloud),
        (SettingsTab::About, "关于 RTools", IconName::Info),
    ];
}

pub enum SyncBgEvent {
    Finished(Result<String, String>),
}

pub enum UpdateBgEvent {
    Checked(Result<Option<AppReleaseInfo>, String>),
    Downloaded(Result<PathBuf, String>),
}

#[derive(Default)]
pub struct SettingsActions {
    pub hotkey_changed: bool,
    pub theme_changed: bool,
    pub dirs_changed: bool,
    pub rescan_apps: bool,
    pub open_store: bool,
    pub open_dynamic: Option<usize>,
    pub plugins_toggled: bool,
    pub toast: Option<String>,
}

pub struct SettingsViewState {
    pub active_tab: SettingsTab,
    pub new_scan_dir: String,
    pub backup_path: String,
    pub stats_cache: Vec<NamespaceStat>,
    pub stats_dirty: bool,
    pub syncing: bool,
    pub sync_status: String,
    pub sync_tx: Sender<SyncBgEvent>,
    pub sync_rx: Receiver<SyncBgEvent>,
    pub update_checking: bool,
    pub update_downloading: bool,
    pub update_status: String,
    pub latest_release: Option<AppReleaseInfo>,
    pub update_tx: Sender<UpdateBgEvent>,
    pub update_rx: Receiver<UpdateBgEvent>,
}

impl SettingsViewState {
    pub fn new() -> Self {
        let (sync_tx, sync_rx) = mpsc::channel();
        let (update_tx, update_rx) = mpsc::channel();
        let default_backup = launcher_core::data_dir()
            .join("rtools_backup.json")
            .to_string_lossy()
            .into_owned();
        Self {
            active_tab: SettingsTab::General,
            new_scan_dir: String::new(),
            backup_path: default_backup,
            stats_cache: Vec::new(),
            stats_dirty: true,
            syncing: false,
            sync_status: "所有插件数据已按 uTools 规范存入本地统一文档库（支持增量云同步）".to_string(),
            sync_tx,
            sync_rx,
            update_checking: false,
            update_downloading: false,
            update_status: format!("当前版本 v{}，点击「检查更新」获取最新 Release", env!("CARGO_PKG_VERSION")),
            latest_release: None,
            update_tx,
            update_rx,
        }
    }

    pub fn has_app_update(&self) -> bool {
        self.latest_release
            .as_ref()
            .is_some_and(|r| r.has_update)
    }

    pub fn trigger_update_check(&mut self, waker: Option<Waker>) {
        if self.update_checking {
            return;
        }
        self.update_checking = true;
        self.update_status = "正在检查 GitHub Releases 最新版本…".to_string();
        let tx = self.update_tx.clone();
        let current = env!("CARGO_PKG_VERSION").to_string();
        std::thread::spawn(move || {
            let res = store::check_latest_app_release(&current);
            let _ = tx.send(UpdateBgEvent::Checked(res));
            if let Some(w) = waker {
                w.wake();
            }
        });
    }

    pub fn trigger_download_installer(
        &mut self,
        url: String,
        filename: String,
        mirror_prefix: String,
        waker: Option<Waker>,
    ) {
        if self.update_downloading {
            return;
        }
        self.update_downloading = true;
        self.update_status = format!("正在下载安装包 {filename} …");
        let tx = self.update_tx.clone();
        std::thread::spawn(move || {
            let res = store::download_app_installer(&url, &filename, &mirror_prefix);
            let _ = tx.send(UpdateBgEvent::Downloaded(res));
            if let Some(w) = waker {
                w.wake();
            }
        });
    }

    pub fn poll(&mut self, settings: &mut AppSettings) -> Option<String> {
        let mut msg = None;
        while let Ok(evt) = self.sync_rx.try_recv() {
            self.syncing = false;
            self.stats_dirty = true;
            match evt {
                SyncBgEvent::Finished(Ok(m)) => {
                    settings.cloud_sync.last_sync_at = chrono::Local::now().timestamp_millis();
                    let _ = settings.save();
                    self.sync_status = m.clone();
                    msg = Some(m);
                }
                SyncBgEvent::Finished(Err(e)) => {
                    self.sync_status = format!("✗ {e}");
                    msg = Some(e);
                }
            }
        }
        while let Ok(evt) = self.update_rx.try_recv() {
            match evt {
                UpdateBgEvent::Checked(Ok(Some(info))) => {
                    self.update_checking = false;
                    if info.has_update {
                        self.update_status = format!(
                            "发现新版本 v{}（当前 v{}）",
                            info.version,
                            env!("CARGO_PKG_VERSION")
                        );
                    } else {
                        self.update_status = format!(
                            "✓ 当前已是最新版本 (v{})",
                            env!("CARGO_PKG_VERSION")
                        );
                    }
                    self.latest_release = Some(info);
                }
                UpdateBgEvent::Checked(Ok(None)) => {
                    self.update_checking = false;
                    self.update_status = format!(
                        "当前版本 v{}（GitHub 尚未发布正式 Release）",
                        env!("CARGO_PKG_VERSION")
                    );
                }
                UpdateBgEvent::Checked(Err(e)) => {
                    self.update_checking = false;
                    self.update_status = format!("✗ {e}");
                }
                UpdateBgEvent::Downloaded(Ok(path)) => {
                    self.update_downloading = false;
                    let p_str = path.to_string_lossy().into_owned();
                    match win_util::shell_open(&p_str) {
                        Ok(()) => {
                            let m = format!("✓ 安装包已启动：{p_str}");
                            self.update_status = m.clone();
                            msg = Some(m);
                        }
                        Err(e) => {
                            let m = format!("已下载到 {p_str}，但启动失败：{e}");
                            self.update_status = m.clone();
                            msg = Some(m);
                        }
                    }
                }
                UpdateBgEvent::Downloaded(Err(e)) => {
                    self.update_downloading = false;
                    self.update_status = format!("✗ {e}");
                    msg = Some(e);
                }
            }
        }
        msg
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut AppSettings,
        logo: &Bitmap,
        app_count: usize,
        is_scanning: bool,
        dynamic_plugins: &[InstalledDynamicPlugin],
        mirror_prefix: &str,
        waker: Option<Waker>,
    ) -> SettingsActions {
        let mut act = SettingsActions::default();
        let t = ui.theme();

        if self.active_tab == SettingsTab::DataSync && self.stats_dirty {
            self.stats_cache = db::all_namespace_stats();
            self.stats_dirty = false;
        }

        ui.row().fill().children(|ui| {
            // Left uTools-style settings navigation sidebar
            ui.column()
                .w(178)
                .h_fill()
                .p(12)
                .gap(6)
                .bg(t.surface)
                .children(|ui| {
                    // Profile / brand header card
                    ui.row()
                        .w_fill()
                        .px(8)
                        .py(8)
                        .gap(10)
                        .items_center()
                        .rounded_md()
                        .bg(t.background)
                        .children(|ui| {
                            ui.image(logo).size(30, 30);
                            ui.column().w_fill().gap(1).children(|ui| {
                                ui.text("RTools").font_semibold();
                                ui.text("本地离线 · 零显存").text_sm().muted();
                            });
                        });

                    ui.separator();

                    for &(tab, label, icon) in SettingsTab::ALL {
                        let is_cur = self.active_tab == tab;
                        let item_bg = if is_cur {
                            t.accent.alpha(if t.is_dark() { 0.22 } else { 0.14 })
                        } else {
                            Color::hex(0x000000).alpha(0.0)
                        };
                        let hover_bg = if is_cur {
                            item_bg
                        } else {
                            t.muted.alpha(0.75)
                        };
                        let text_col = if is_cur { t.accent } else { t.foreground };

                        let col_builder = ui
                            .row()
                            .w_fill()
                            .px(10)
                            .py(8)
                            .gap(8)
                            .rounded_md()
                            .items_center();
                        let col_builder = if is_cur {
                            col_builder.bg(item_bg)
                        } else {
                            col_builder.hover(|s| s.bg(hover_bg))
                        };
                        let (_, resp) = col_builder.children_with_response(|ui| {
                            ui.icon(icon).size(15).text_color(text_col);
                            ui.text(label)
                                .text_sm()
                                .font_medium()
                                .text_color(text_col);
                            if tab == SettingsTab::About && self.has_app_update() {
                                ui.spacer();
                                ui.badge("新").primary();
                            }
                        });
                        if resp.hovered() {
                            ui.set_cursor(CursorIcon::Pointer);
                        }
                        if resp.clicked() {
                            self.active_tab = tab;
                            if tab == SettingsTab::DataSync {
                                self.stats_dirty = true;
                            }
                        }
                    }

                    ui.spacer();
                    if ui
                        .button("打开插件市场")
                        .icon(IconName::Package)
                        .outline()
                        .small()
                        .w_fill()
                        .clicked()
                    {
                        act.open_store = true;
                    }
                });

            ui.vertical_separator();

            // Right content area
            ui.scroll().fill().children(|ui| {
                ui.column().w_fill().p(18).gap(14).children(|ui| match self.active_tab {
                    SettingsTab::General => {
                        self.render_general(ui, settings, &mut act);
                    }
                    SettingsTab::Appearance => {
                        self.render_appearance(ui, settings, &mut act);
                    }
                    SettingsTab::Indexing => {
                        self.render_indexing(ui, settings, app_count, is_scanning, &mut act);
                    }
                    SettingsTab::Plugins => {
                        self.render_plugins(ui, settings, dynamic_plugins, &mut act);
                    }
                    SettingsTab::DataSync => {
                        self.render_data_sync(ui, settings, waker, &mut act);
                    }
                    SettingsTab::About => {
                        self.render_about(ui, mirror_prefix, waker, &mut act);
                    }
                });
            });
        });

        act
    }

    fn render_general(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut AppSettings,
        act: &mut SettingsActions,
    ) {
        let t = ui.theme();
        ui.text("常规设置").font_semibold();
        ui.text("调整全局呼出快捷键、窗口行为与开机自启").text_sm().muted();

        // Card 1: Hotkey & Startup
        ui.column()
            .w_fill()
            .p(14)
            .gap(12)
            .rounded_lg()
            .bg(t.surface)
            .children(|ui| {
                // Global Hotkey
                ui.row().w_fill().items_center().gap(10).children(|ui| {
                    ui.column().w_fill().gap(2).children(|ui| {
                        ui.text("呼出 / 隐藏快捷键").font_medium();
                        ui.text("全局任意界面按下即可瞬间唤醒或隐藏 RTools")
                            .text_sm()
                            .muted();
                    });
                    let mut hk_idx = HotkeyPreset::ALL
                        .iter()
                        .position(|&h| h == settings.hotkey)
                        .unwrap_or(0);
                    let opts: Vec<(usize, &str)> = HotkeyPreset::ALL
                        .iter()
                        .enumerate()
                        .map(|(i, h)| (i, h.label()))
                        .collect();
                    ui.select(&mut hk_idx, &opts).small().w(165);
                    if let Some(&picked) = HotkeyPreset::ALL.get(hk_idx)
                        && picked != settings.hotkey
                    {
                        settings.hotkey = picked;
                        let _ = settings.save();
                        act.hotkey_changed = true;
                        act.toast = Some(format!("全局快捷键已切换为 {}", picked.label()));
                    }
                });

                ui.separator();

                // Auto-start
                ui.row().w_fill().items_center().gap(10).children(|ui| {
                    ui.column().w_fill().gap(2).children(|ui| {
                        ui.text("开机自动启动").font_medium();
                        ui.text("登录 Windows 后静默常驻右下角系统托盘，零任务栏占位")
                            .text_sm()
                            .muted();
                    });
                    let prev = settings.auto_start;
                    ui.switch(&mut settings.auto_start, "");
                    if settings.auto_start != prev {
                        match win_util::set_auto_start(settings.auto_start) {
                            Ok(()) => {
                                let _ = settings.save();
                                act.toast = Some(if settings.auto_start {
                                    "已开启开机自启".to_string()
                                } else {
                                    "已关闭开机自启".to_string()
                                });
                            }
                            Err(e) => {
                                settings.auto_start = prev;
                                act.toast = Some(e);
                            }
                        }
                    }
                });

                ui.separator();

                // Auto hide on blur
                ui.row().w_fill().items_center().gap(10).children(|ui| {
                    ui.column().w_fill().gap(2).children(|ui| {
                        ui.text("失去焦点时自动隐藏主窗口").font_medium();
                        ui.text("点击其他应用窗口时自动收起 RTools（置顶或独立插件窗口不受影响）")
                            .text_sm()
                            .muted();
                    });
                    let prev = settings.auto_hide_on_blur;
                    ui.switch(&mut settings.auto_hide_on_blur, "");
                    if settings.auto_hide_on_blur != prev {
                        let _ = settings.save();
                    }
                });

                ui.separator();

                // Auto paste newly copied clipboard content (uTools style)
                ui.row().w_fill().items_center().gap(10).children(|ui| {
                    ui.column().w_fill().gap(2).children(|ui| {
                        ui.text("呼出时自动识别剪贴板新内容").font_medium();
                        ui.text("复制文本/JSON 后首次呼出自动填入并智能匹配插件；关闭后若无新复制则不再出现")
                            .text_sm()
                            .muted();
                    });
                    let prev = settings.auto_paste_clipboard;
                    ui.switch(&mut settings.auto_paste_clipboard, "");
                    if settings.auto_paste_clipboard != prev {
                        let _ = settings.save();
                    }
                });
            });

        // Card 2: Window behavior & search bar
        ui.column()
            .w_fill()
            .p(14)
            .gap(12)
            .rounded_lg()
            .bg(t.surface)
            .children(|ui| {
                // Window position mode
                ui.row().w_fill().items_center().gap(10).children(|ui| {
                    ui.column().w_fill().gap(2).children(|ui| {
                        ui.text("呼出显示位置").font_medium();
                        ui.text("多显示器环境下推荐跟随鼠标所在屏幕居中显示")
                            .text_sm()
                            .muted();
                    });
                    let modes = [
                        WindowPlaceMode::CursorScreenCenter,
                        WindowPlaceMode::PrimaryCenter,
                        WindowPlaceMode::RememberLast,
                    ];
                    let mut idx = modes
                        .iter()
                        .position(|&m| m == settings.window_place)
                        .unwrap_or(0);
                    let opts: Vec<(usize, &str)> =
                        modes.iter().enumerate().map(|(i, m)| (i, m.label())).collect();
                    ui.select(&mut idx, &opts).small().w(195);
                    if let Some(&picked) = modes.get(idx)
                        && picked != settings.window_place
                    {
                        settings.window_place = picked;
                        let _ = settings.save();
                    }
                });

                ui.separator();

                // Auto-clear query & auto-return home delay
                ui.row().w_fill().items_center().gap(10).children(|ui| {
                    ui.column().w_fill().gap(2).children(|ui| {
                        ui.text("隐藏后自动返回首页并清空搜索").font_medium();
                        ui.text("主窗口隐藏超过设定时间后，下次呼出自动回到主搜索框并清空输入")
                            .text_sm()
                            .muted();
                    });
                    let delays: &[(u32, &str)] = &[
                        (0, "立即重置"),
                        (60, "1 分钟后"),
                        (180, "3 分钟后"),
                        (u32::MAX, "永不自动重置"),
                    ];
                    let mut idx = delays
                        .iter()
                        .position(|&(d, _)| d == settings.clear_query_delay_secs)
                        .unwrap_or(2);
                    let opts: Vec<(usize, &str)> = delays
                        .iter()
                        .enumerate()
                        .map(|(i, (_, l))| (i, *l))
                        .collect();
                    ui.select(&mut idx, &opts).small().w(150);
                    if let Some(&(d, _)) = delays.get(idx)
                        && d != settings.clear_query_delay_secs
                    {
                        settings.clear_query_delay_secs = d;
                        let _ = settings.save();
                    }
                });

                ui.separator();

                // Placeholder text
                ui.row().w_fill().items_center().gap(10).children(|ui| {
                    ui.column().w_fill().gap(2).children(|ui| {
                        ui.text("主搜索框占位提示词").font_medium();
                        ui.text("自定义搜索框为空时显示的欢迎文字").text_sm().muted();
                    });
                    let prev = settings.search_placeholder.clone();
                    ui.text_input(&mut settings.search_placeholder)
                        .placeholder("Hi, RTools")
                        .small()
                        .w(180);
                    if settings.search_placeholder != prev {
                        let _ = settings.save();
                    }
                });
            });
    }

    fn render_appearance(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut AppSettings,
        act: &mut SettingsActions,
    ) {
        let t = ui.theme();
        ui.text("外观与流畅度").font_semibold();
        ui.text("定制深浅外观、主题强调色与呼出动画体验").text_sm().muted();

        ui.column()
            .w_fill()
            .p(14)
            .gap(12)
            .rounded_lg()
            .bg(t.surface)
            .children(|ui| {
                // Appearance mode
                ui.row().w_fill().items_center().gap(10).children(|ui| {
                    ui.column().w_fill().gap(2).children(|ui| {
                        ui.text("界面外观").font_medium();
                        ui.text("支持深色、浅色或自动跟随 Windows 系统外观")
                            .text_sm()
                            .muted();
                    });
                    let modes = [
                        (AppearanceMode::Dark, "深色"),
                        (AppearanceMode::Light, "浅色"),
                        (AppearanceMode::System, "跟随系统"),
                    ];
                    ui.row().gap(6).children(|ui| {
                        for (m, label) in modes {
                            let btn = ui.button(label).small();
                            let clicked = if settings.appearance == m {
                                btn.primary().clicked()
                            } else {
                                btn.outline().clicked()
                            };
                            if clicked {
                                settings.appearance = m;
                                let _ = settings.save();
                                act.theme_changed = true;
                            }
                        }
                    });
                });

                ui.separator();

                // Accent colors
                ui.column().w_fill().gap(8).children(|ui| {
                    ui.text("主题强调色").font_medium();
                    ui.row().w_fill().gap(8).children(|ui| {
                        for &preset in AccentPreset::ALL {
                            let is_sel = settings.accent == preset;
                            let swatch = preset.color_dark();
                            let mut card = ui
                                .row()
                                .px(10)
                                .py(6)
                                .gap(6)
                                .rounded_md()
                                .items_center()
                                .bg(t.background);
                            if is_sel {
                                card = card.border(1.5, swatch);
                            } else {
                                card = card.hover(|s| s.bg(t.muted));
                            }
                            let (_, resp) = card.children_with_response(|ui| {
                                ui.row().size(12, 12).rounded_full().bg(swatch).children(|_| {});
                                ui.text(preset.label()).text_sm();
                            });
                            if resp.hovered() {
                                ui.set_cursor(CursorIcon::Pointer);
                            }
                            if resp.clicked() && !is_sel {
                                settings.accent = preset;
                                let _ = settings.save();
                                act.theme_changed = true;
                            }
                        }
                    });
                });

                ui.separator();

                // Show/hide animation mode
                ui.row().w_fill().items_center().gap(10).children(|ui| {
                    ui.column().w_fill().gap(2).children(|ui| {
                        ui.text("Alt+Space 呼出过渡模式").font_medium();
                        ui.text("已自动禁用 Windows 拖沓的 DWM 过渡，可选零延迟瞬现或硬件淡入")
                            .text_sm()
                            .muted();
                    });
                    let anims = [ShowAnimationMode::Instant, ShowAnimationMode::SmoothFade];
                    let mut idx = anims
                        .iter()
                        .position(|&a| a == settings.show_animation)
                        .unwrap_or(0);
                    let opts: Vec<(usize, &str)> = anims
                        .iter()
                        .enumerate()
                        .map(|(i, a)| (i, a.label()))
                        .collect();
                    ui.select(&mut idx, &opts).small().w(220);
                    if let Some(&picked) = anims.get(idx)
                        && picked != settings.show_animation
                    {
                        settings.show_animation = picked;
                        let _ = settings.save();
                    }
                });

                ui.separator();

                // Grid columns
                ui.row().w_fill().items_center().gap(10).children(|ui| {
                    ui.column().w_fill().gap(2).children(|ui| {
                        ui.text("主界面每行图标数").font_medium();
                        ui.text("参考 uTools 默认 9 列网格，可按喜好调宽或紧凑")
                            .text_sm()
                            .muted();
                    });
                    ui.row().gap(6).children(|ui| {
                        for cols in [7usize, 8, 9] {
                            let btn = ui.button(format!("{cols} 列")).small();
                            let clicked = if settings.grid_cols == cols {
                                btn.primary().clicked()
                            } else {
                                btn.outline().clicked()
                            };
                            if clicked {
                                settings.grid_cols = cols;
                                let _ = settings.save();
                                act.plugins_toggled = true;
                            }
                        }
                    });
                });
            });
    }

    fn render_indexing(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut AppSettings,
        app_count: usize,
        is_scanning: bool,
        act: &mut SettingsActions,
    ) {
        let t = ui.theme();
        ui.text("应用与索引管理").font_semibold();
        ui.text("自动监听开始菜单、桌面与 Microsoft Store 应用，也支持添加自定义绿色软件目录")
            .text_sm()
            .muted();

        ui.row()
            .w_fill()
            .p(14)
            .gap(12)
            .items_center()
            .rounded_lg()
            .bg(t.surface)
            .children(|ui| {
                ui.column().w_fill().gap(2).children(|ui| {
                    ui.text(format_args!("当前已索引 {app_count} 个本地与系统应用"))
                        .font_semibold();
                    ui.text("包含开始菜单、Windows 系统工具、ms-settings 及 UWP 商店应用")
                        .text_sm()
                        .muted();
                });
                if ui
                    .button(if is_scanning { "正在扫描…" } else { "立即重新扫描" })
                    .icon(IconName::Refresh)
                    .primary()
                    .small()
                    .clicked()
                    && !is_scanning
                {
                    act.rescan_apps = true;
                }
            });

        ui.column()
            .w_fill()
            .p(14)
            .gap(10)
            .rounded_lg()
            .bg(t.surface)
            .children(|ui| {
                ui.text("自定义扫描目录（绿色软件 / 工具目录）").font_medium();
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text_input(&mut self.new_scan_dir)
                        .placeholder(r"输入文件夹绝对路径，如 D:\Tools")
                        .small()
                        .w_fill();
                    if ui.button("添加目录").primary().small().clicked() {
                        let dir = self.new_scan_dir.trim().to_string();
                        if dir.is_empty() {
                            act.toast = Some("请先输入目录路径".to_string());
                        } else if !PathBuf::from(&dir).is_dir() {
                            act.toast = Some(format!("目录不存在: {dir}"));
                        } else if !settings.custom_scan_dirs.iter().any(|d| d.eq_ignore_ascii_case(&dir)) {
                            settings.custom_scan_dirs.push(dir);
                            self.new_scan_dir.clear();
                            let _ = settings.save();
                            act.dirs_changed = true;
                            act.toast = Some("已添加自定义扫描目录并开始重新索引".to_string());
                        }
                    }
                });

                if settings.custom_scan_dirs.is_empty() {
                    ui.text("暂无自定义扫描目录").text_sm().muted();
                } else {
                    let mut remove_idx = None;
                    for (i, d) in settings.custom_scan_dirs.iter().enumerate() {
                        ui.row()
                            .w_fill()
                            .px(10)
                            .py(6)
                            .gap(8)
                            .items_center()
                            .rounded_md()
                            .bg(t.background)
                            .children(|ui| {
                                ui.text(d).text_sm().w_fill();
                                if ui.button("移除").ghost().small().clicked() {
                                    remove_idx = Some(i);
                                }
                            });
                    }
                    if let Some(idx) = remove_idx {
                        settings.custom_scan_dirs.remove(idx);
                        let _ = settings.save();
                        act.dirs_changed = true;
                        act.toast = Some("已移除自定义扫描目录".to_string());
                    }
                }
            });
    }

    fn render_plugins(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut AppSettings,
        dynamic_plugins: &[InstalledDynamicPlugin],
        act: &mut SettingsActions,
    ) {
        let t = ui.theme();
        ui.row().w_fill().items_center().children(|ui| {
            ui.column().w_fill().gap(2).children(|ui| {
                ui.text("已安装插件管理").font_semibold();
                ui.text("所有官方与第三方插件均通过插件应用市场按需安装与独立更新（空闲 0 MB 内存）")
                    .text_sm()
                    .muted();
            });
            if ui.button("进入插件应用市场").primary().small().clicked() {
                act.open_store = true;
            }
        });

        if dynamic_plugins.is_empty() {
            ui.column()
                .w_fill()
                .p(20)
                .gap(10)
                .items_center()
                .rounded_lg()
                .bg(t.surface)
                .children(|ui| {
                    ui.text("尚未安装任何插件").font_semibold();
                    ui.text("前往插件应用市场，一键安装 JSON 编辑器、录屏助手、Pulse 搜索、远程桌面、Hosts 切换、关闭进程等全部官方插件")
                        .text_sm()
                        .muted();
                    if ui.button("打开插件应用市场").primary().small().clicked() {
                        act.open_store = true;
                    }
                });
            return;
        }

        ui.text(format_args!("已安装插件 ({})", dynamic_plugins.len()))
            .text_sm()
            .font_medium()
            .muted();

        for (i, dp) in dynamic_plugins.iter().enumerate() {
            let bmp = icon_util::get_plugin_bitmap(&dp.manifest.id);
            let mut enabled = !settings.is_plugin_disabled(&dp.manifest.id);
            let prev = enabled;

            ui.row()
                .w_fill()
                .p(12)
                .gap(12)
                .items_center()
                .rounded_lg()
                .bg(t.surface)
                .children(|ui| {
                    ui.image(&bmp).size(34, 34);
                    ui.column().w_fill().gap(3).children(|ui| {
                        ui.row().gap(6).items_center().children(|ui| {
                            ui.text(&dp.manifest.name).font_semibold();
                            ui.badge(format_args!("v{}", dp.manifest.version));
                            if !dp.manifest.badge.is_empty() {
                                ui.badge(&dp.manifest.badge).primary();
                            } else if dp.manifest.is_window_mode() {
                                ui.badge("独立窗口").primary();
                            }
                        });
                        ui.text(&dp.manifest.description).text_sm().muted();
                        let kws = dp
                            .manifest
                            .all_keywords()
                            .into_iter()
                            .take(6)
                            .collect::<Vec<_>>()
                            .join(" / ");
                        if !kws.is_empty() {
                            ui.text(format_args!("关键词: {kws}")).text_sm().muted();
                        }
                    });
                    if enabled && ui.button("打开").outline().small().clicked() {
                        act.open_dynamic = Some(i);
                    }
                    ui.switch(&mut enabled, "");
                });

            if enabled != prev {
                settings.set_plugin_disabled(&dp.manifest.id, !enabled);
                let _ = settings.save();
                act.plugins_toggled = true;
                act.toast = Some(format!(
                    "插件「{}」已{}",
                    dp.manifest.name,
                    if enabled { "启用" } else { "禁用" }
                ));
            }
        }
    }

    fn render_data_sync(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut AppSettings,
        waker: Option<Waker>,
        act: &mut SettingsActions,
    ) {
        let t = ui.theme();
        ui.text("数据存储与云同步").font_semibold();
        ui.text("采用 uTools 兼容文档库规范（_id / _rev / _deleted 墓碑），天然支持多端云同步")
            .text_sm()
            .muted();

        // Card 1: Cloud Sync Configuration
        ui.column()
            .w_fill()
            .p(14)
            .gap(10)
            .rounded_lg()
            .bg(t.surface)
            .children(|ui| {
                ui.row().w_fill().items_center().gap(8).children(|ui| {
                    ui.text("云端同步服务配置").font_semibold();
                    ui.badge(format_args!("设备 ID: {}", settings.cloud_sync.device_id));
                    ui.spacer();
                    if ui
                        .button(if self.syncing { "同步中…" } else { "立即双向同步" })
                        .primary()
                        .small()
                        .clicked()
                        && !self.syncing
                    {
                        let _ = settings.save();
                        let cfg = settings.cloud_sync.clone();
                        let tx = self.sync_tx.clone();
                        self.syncing = true;
                        self.sync_status = "正在连接云端执行拉取合并与推送…".to_string();
                        std::thread::spawn(move || {
                            let res = db::run_cloud_sync(&cfg);
                            let _ = tx.send(SyncBgEvent::Finished(res));
                            if let Some(w) = waker {
                                w.wake();
                            }
                        });
                    }
                });

                let providers = [
                    CloudSyncProvider::Disabled,
                    CloudSyncProvider::WebDav,
                    CloudSyncProvider::S3Compatible,
                    CloudSyncProvider::CustomHttp,
                ];
                let mut p_idx = providers
                    .iter()
                    .position(|&p| p == settings.cloud_sync.provider)
                    .unwrap_or(0);
                let opts: Vec<(usize, &str)> = providers
                    .iter()
                    .enumerate()
                    .map(|(i, p)| (i, p.label()))
                    .collect();

                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text("同步方式:").text_sm().muted().w(76);
                    ui.select(&mut p_idx, &opts).small().w_fill();
                });
                if let Some(&picked) = providers.get(p_idx)
                    && picked != settings.cloud_sync.provider
                {
                    settings.cloud_sync.provider = picked;
                    let _ = settings.save();
                }

                if settings.cloud_sync.provider != CloudSyncProvider::Disabled {
                    ui.row().w_fill().gap(8).items_center().children(|ui| {
                        ui.text("服务地址:").text_sm().muted().w(76);
                        ui.text_input(&mut settings.cloud_sync.endpoint)
                            .placeholder("如 https://dav.jianguoyun.com/dav 或自建 Worker URL")
                            .small()
                            .w_fill();
                    });
                    ui.row().w_fill().gap(8).items_center().children(|ui| {
                        ui.text("远端路径:").text_sm().muted().w(76);
                        ui.text_input(&mut settings.cloud_sync.bucket_or_path)
                            .placeholder("/rtools-sync/bundle.json")
                            .small()
                            .w_fill();
                    });
                    ui.row().w_fill().gap(8).items_center().children(|ui| {
                        ui.text("账号/Key:").text_sm().muted().w(76);
                        ui.text_input(&mut settings.cloud_sync.username_or_key)
                            .placeholder("WebDAV 账号或留空使用 Bearer Token")
                            .small()
                            .w_fill();
                        ui.text("密码/Token:").text_sm().muted();
                        ui.text_input(&mut settings.cloud_sync.secret_or_token)
                            .password()
                            .revealable()
                            .placeholder("应用密码或 API Token")
                            .small()
                            .w_fill();
                    });
                    ui.row().w_fill().items_center().gap(10).children(|ui| {
                        ui.checkbox(&mut settings.cloud_sync.auto_sync, "启动与退出时自动同步");
                        ui.spacer();
                        if ui.button("保存云同步配置").outline().small().clicked() {
                            let _ = settings.save();
                            act.toast = Some("云同步配置已保存".to_string());
                        }
                    });
                }

                ui.text(&self.sync_status).text_sm().muted();
            });

        // Card 2: Local Backup & Restore
        ui.column()
            .w_fill()
            .p(14)
            .gap(10)
            .rounded_lg()
            .bg(t.surface)
            .children(|ui| {
                ui.row().w_fill().items_center().gap(8).children(|ui| {
                    ui.text("本地数据备份与迁移").font_semibold();
                    ui.spacer();
                    if ui.button("打开数据目录").outline().small().clicked() {
                        let _ = win_util::shell_open(&launcher_core::data_dir().to_string_lossy());
                    }
                    if ui.button("刷新统计").ghost().small().clicked() {
                        self.stats_dirty = true;
                    }
                });

                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text("备份路径:").text_sm().muted().w(68);
                    ui.text_input(&mut self.backup_path).small().w_fill();
                    if ui.button("导出全量 JSON").outline().small().clicked() {
                        let p = PathBuf::from(self.backup_path.trim());
                        match db::export_backup_to_file(&p, &settings.cloud_sync.device_id) {
                            Ok(n) => {
                                act.toast = Some(format!("已导出 {n} 条插件文档到备份文件"));
                            }
                            Err(e) => act.toast = Some(e),
                        }
                    }
                    if ui.button("导入并合并").primary().small().clicked() {
                        let p = PathBuf::from(self.backup_path.trim());
                        match db::import_backup_from_file(&p) {
                            Ok(rep) => {
                                self.stats_dirty = true;
                                act.toast = Some(format!(
                                    "导入合并完成：新增 {} / 更新 {} / 删除 {}",
                                    rep.docs_added, rep.docs_updated, rep.docs_deleted
                                ));
                            }
                            Err(e) => act.toast = Some(e),
                        }
                    }
                });

                ui.separator();

                let total_bytes: u64 = self.stats_cache.iter().map(|s| s.size_bytes).sum();
                let total_docs: usize = self.stats_cache.iter().map(|s| s.active_docs).sum();
                ui.text(format_args!(
                    "统一文档库空间：{} 个插件命名空间 · {} 条有效文档 · {:.1} KB",
                    self.stats_cache.len(),
                    total_docs,
                    total_bytes as f64 / 1024.0
                ))
                .text_sm()
                .muted();

                for st in &self.stats_cache {
                    ui.row()
                        .w_fill()
                        .px(10)
                        .py(6)
                        .gap(10)
                        .items_center()
                        .rounded_md()
                        .bg(t.background)
                        .children(|ui| {
                            ui.text(&st.namespace).font_medium().w(160);
                            ui.text(format_args!("{} 条文档", st.active_docs))
                                .text_sm()
                                .muted()
                                .w(90);
                            ui.text(format_args!("{:.1} KB", st.size_bytes as f64 / 1024.0))
                                .text_sm()
                                .muted();
                            ui.spacer();
                            if st.tombstones > 0 {
                                ui.badge(format_args!("{} 墓碑", st.tombstones));
                            }
                        });
                }
            });
    }

    fn render_about(
        &mut self,
        ui: &mut Ui<'_>,
        mirror_prefix: &str,
        waker: Option<Waker>,
        act: &mut SettingsActions,
    ) {
        let t = ui.theme();
        ui.text("关于 RTools").font_semibold();

        ui.column()
            .w_fill()
            .p(16)
            .gap(10)
            .rounded_lg()
            .bg(t.surface)
            .children(|ui| {
                ui.row().w_fill().items_center().gap(10).children(|ui| {
                    ui.text("RTools 效率启动器").font_semibold();
                    ui.badge(concat!("v", env!("CARGO_PKG_VERSION"))).primary();
                    ui.badge("纯 Rust + CPUI · 0 显存");
                    ui.spacer();
                    if ui.button("访问 GitHub 仓库").outline().small().clicked() {
                        let _ = win_util::shell_open("https://github.com/kevinh458/rtools");
                        act.toast = Some("已在浏览器打开 GitHub 仓库".to_string());
                    }
                });
                ui.text("无 Electron / 无 WebView，原生 Win32 + CPU 渲染极速桌面启动器，内置对标 uTools 开发者规范的插件体系与云同步文档数据库。")
                    .text_sm()
                    .muted();
            });

        // Software update card (GitHub Releases)
        let mut do_check = false;
        let mut do_download: Option<(String, String)> = None;
        let mut open_url: Option<String> = None;

        ui.column()
            .w_fill()
            .p(14)
            .gap(10)
            .rounded_lg()
            .bg(t.surface)
            .children(|ui| {
                ui.row().w_fill().items_center().gap(8).children(|ui| {
                    ui.text("软件更新").font_semibold();
                    if let Some(ref rel) = self.latest_release {
                        if rel.has_update {
                            ui.badge(format_args!("发现新版 v{}", rel.version)).primary();
                        } else {
                            ui.badge("已是最新");
                        }
                    }
                    ui.spacer();
                    let btn_label = if self.update_checking {
                        "检查中…"
                    } else {
                        "检查更新"
                    };
                    if ui.button(btn_label).outline().small().clicked() && !self.update_checking {
                        do_check = true;
                    }
                });

                ui.text(&self.update_status).text_sm().muted();

                if let Some(ref rel) = self.latest_release
                    && rel.has_update
                {
                    if !rel.notes.is_empty() {
                        let preview: String = rel.notes.lines().take(6).collect::<Vec<_>>().join("\n");
                        ui.column()
                            .w_fill()
                            .p(10)
                            .rounded_md()
                            .bg(t.background)
                            .children(|ui| {
                                ui.text(format_args!("更新内容 ({})", rel.name))
                                    .text_sm()
                                    .font_medium();
                                ui.text(preview).text_sm().muted();
                            });
                    }
                    ui.row().w_fill().gap(8).items_center().children(|ui| {
                        if let Some(ref setup_url) = rel.setup_url {
                            let dl_label = if self.update_downloading {
                                "正在下载安装包…".to_string()
                            } else {
                                format!("下载并安装 v{}", rel.version)
                            };
                            if ui.button(dl_label).primary().small().clicked()
                                && !self.update_downloading
                            {
                                let fname = format!("RTools-v{}-windows-x64-setup.exe", rel.version);
                                do_download = Some((setup_url.clone(), fname));
                            }
                        }
                        if ui.button("打开 Release 页面").outline().small().clicked() {
                            open_url = Some(rel.html_url.clone());
                        }
                    });
                }
            });

        if do_check {
            self.trigger_update_check(waker.clone());
        }
        if let Some((url, fname)) = do_download {
            self.trigger_download_installer(url, fname, mirror_prefix.to_string(), waker);
        }
        if let Some(url) = open_url {
            let _ = win_util::shell_open(&url);
            act.toast = Some("已在浏览器打开 Release 下载页面".to_string());
        }

        ui.column()
            .w_fill()
            .p(14)
            .gap(8)
            .rounded_lg()
            .bg(t.surface)
            .children(|ui| {
                ui.text("常用快捷键一览").font_semibold();
                let keys = [
                    ("Alt + Space", "全局呼出 / 隐藏 RTools 主搜索框（可在常规设置修改）"),
                    ("↑ / ↓ / ← / →", "在搜索结果网格中 2D 导航切换选中项"),
                    ("Enter", "打开当前高亮的应用或进入插件"),
                    ("Ctrl + D", "将当前插件分离为独立悬浮窗口并自动隐藏主窗口"),
                    ("Ctrl + ,", "快速打开 RTools 偏好设置中心"),
                    ("Esc", "退出插件 / 清空输入 / 隐藏主窗口"),
                ];
                for (k, desc) in keys {
                    ui.row().w_fill().gap(12).items_center().children(|ui| {
                        ui.kbd(k);
                        ui.text(desc).text_sm().muted();
                    });
                }
            });
    }
}

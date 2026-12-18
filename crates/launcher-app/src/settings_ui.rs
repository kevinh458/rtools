use cpui::{Bitmap, Color, CursorIcon, FileDialog, IconName, Ui, Waker};
use launcher_core::app_scanner::LaunchTarget;
use launcher_core::db::{self, CloudSyncProvider, DbDoc, NamespaceStat, PluginDb};
use launcher_core::icon_util;
use launcher_core::plugin::InstalledDynamicPlugin;
use launcher_core::settings::{
    AccentPreset, AppSettings, AppearanceMode, HotkeyPreset, LocalLaunchItem, ShowAnimationMode,
    SuperPanelTrigger, WindowPlaceMode,
};
use launcher_core::store::{self, AppReleaseInfo, DownloadProgress};
use launcher_core::win_util;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingsTab {
    MyData,
    General,
    LocalLaunch,
    Indexing,
    Appearance,
    Plugins,
    About,
}

impl SettingsTab {
    const PERSONAL_TABS: &'static [(SettingsTab, &'static str, IconName)] =
        &[(SettingsTab::MyData, "我的数据", IconName::List)];

    const PREFERENCE_TABS: &'static [(SettingsTab, &'static str, IconName)] = &[
        (SettingsTab::General, "设置", IconName::Settings),
        (SettingsTab::LocalLaunch, "本地启动", IconName::Rocket),
        (SettingsTab::Indexing, "应用与索引", IconName::Search),
        (SettingsTab::Appearance, "外观与流畅度", IconName::Sun),
        (SettingsTab::Plugins, "已装插件", IconName::Package),
        (SettingsTab::About, "关于 RTools", IconName::Info),
    ];
}

pub enum SyncBgEvent {
    Finished(Result<String, String>),
}

pub enum AvatarBgEvent {
    Imported(Result<(String, Bitmap), String>),
}

pub enum UpdateBgEvent {
    Checked {
        silent: bool,
        result: Result<Option<AppReleaseInfo>, String>,
    },
    Progress(DownloadProgress),
    HotUpdateApplying,
    HotUpdateReady(Result<(), String>),
    Downloaded(Result<PathBuf, String>),
}

#[derive(Default)]
pub struct SettingsActions {
    pub hotkey_changed: bool,
    pub theme_changed: bool,
    pub dirs_changed: bool,
    pub local_launch_changed: bool,
    pub float_ball_changed: bool,
    pub reset_float_ball_pos: bool,
    pub super_panel_changed: bool,
    pub preview_super_panel: bool,
    pub rescan_apps: bool,
    pub open_store: bool,
    pub open_store_plugin: Option<String>,
    pub open_dynamic: Option<usize>,
    pub plugins_toggled: bool,
    pub copied_text: bool,
    pub avatar_reset: bool,
    pub toast: Option<String>,
}

pub struct SettingsViewState {
    pub active_tab: SettingsTab,
    pub new_scan_dir: String,
    pub new_local_launch_path: String,
    pub show_local_launch_manual: bool,
    pub selected_local_launch: HashSet<String>,
    pub new_blocked_app: String,
    pub backup_path: String,
    pub show_cloud_config: bool,
    pub expanded_data_ns: Option<String>,
    pub expanded_docs_cache: Vec<DbDoc>,
    pub stats_cache: Vec<NamespaceStat>,
    pub stats_dirty: bool,
    pub syncing: bool,
    pub sync_status: String,
    pub sync_tx: Sender<SyncBgEvent>,
    pub sync_rx: Receiver<SyncBgEvent>,
    pub avatar_importing: bool,
    pub pending_avatar_bitmap: Option<Bitmap>,
    pub avatar_tx: Sender<AvatarBgEvent>,
    pub avatar_rx: Receiver<AvatarBgEvent>,
    pub update_checking: bool,
    pub update_downloading: bool,
    pub update_progress: Option<DownloadProgress>,
    pub update_status: String,
    pub latest_release: Option<AppReleaseInfo>,
    pub last_update_check_at: Option<Instant>,
    pub last_update_check_label: Option<String>,
    pub next_auto_update_check: Instant,
    pub notified_update_version: Option<String>,
    pub update_banner_dismissed: bool,
    pub want_quit_for_update: bool,
    pub update_tx: Sender<UpdateBgEvent>,
    pub update_rx: Receiver<UpdateBgEvent>,
}

impl SettingsViewState {
    pub fn new() -> Self {
        let (sync_tx, sync_rx) = mpsc::channel();
        let (avatar_tx, avatar_rx) = mpsc::channel();
        let (update_tx, update_rx) = mpsc::channel();
        let default_backup = launcher_core::data_dir()
            .join("rtools_backup.json")
            .to_string_lossy()
            .into_owned();
        Self {
            active_tab: SettingsTab::General,
            new_scan_dir: String::new(),
            new_local_launch_path: String::new(),
            show_local_launch_manual: false,
            selected_local_launch: HashSet::new(),
            new_blocked_app: String::new(),
            backup_path: default_backup,
            show_cloud_config: false,
            expanded_data_ns: None,
            expanded_docs_cache: Vec::new(),
            stats_cache: Vec::new(),
            stats_dirty: true,
            syncing: false,
            sync_status: "所有插件数据已按统一版本化文档库格式存储于本地（支持增量云同步）".to_string(),
            sync_tx,
            sync_rx,
            avatar_importing: false,
            pending_avatar_bitmap: None,
            avatar_tx,
            avatar_rx,
            update_checking: false,
            update_downloading: false,
            update_progress: None,
            update_status: format!(
                "当前版本 v{}，已开启启动及后台自动检测更新",
                env!("CARGO_PKG_VERSION")
            ),
            latest_release: None,
            last_update_check_at: None,
            last_update_check_label: None,
            next_auto_update_check: Instant::now() + Duration::from_secs(6),
            notified_update_version: None,
            update_banner_dismissed: false,
            want_quit_for_update: false,
            update_tx,
            update_rx,
        }
    }

    pub fn has_app_update(&self) -> bool {
        self.latest_release
            .as_ref()
            .is_some_and(|r| r.has_update)
    }

    pub fn latest_update_version(&self) -> Option<&str> {
        self.latest_release
            .as_ref()
            .filter(|r| r.has_update)
            .map(|r| r.version.as_str())
    }

    pub fn take_updated_avatar(&mut self) -> Option<Bitmap> {
        self.pending_avatar_bitmap.take()
    }

    pub fn trigger_import_avatar(&mut self, source_path: PathBuf, waker: Option<Waker>) {
        if self.avatar_importing {
            return;
        }
        self.avatar_importing = true;
        let tx = self.avatar_tx.clone();
        std::thread::spawn(move || {
            let res = icon_util::import_user_avatar(&source_path);
            let _ = tx.send(AvatarBgEvent::Imported(res));
            if let Some(w) = waker {
                w.wake();
            }
        });
    }

    pub fn trigger_cloud_sync(&mut self, settings: &AppSettings, waker: Option<Waker>) {
        if self.syncing || settings.cloud_sync.provider == CloudSyncProvider::Disabled {
            return;
        }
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

    pub fn trigger_update_check(&mut self, waker: Option<Waker>) {
        self.trigger_update_check_ex(false, waker);
    }

    pub fn trigger_update_check_ex(&mut self, silent: bool, waker: Option<Waker>) {
        if self.update_checking || self.update_downloading {
            return;
        }
        self.update_checking = true;
        self.next_auto_update_check = Instant::now() + Duration::from_secs(30 * 60);
        if !silent || self.latest_release.is_none() {
            self.update_status = "正在检查最新版本…".to_string();
        }
        let tx = self.update_tx.clone();
        let current = env!("CARGO_PKG_VERSION").to_string();
        std::thread::spawn(move || {
            let result = store::check_latest_app_release(&current);
            let _ = tx.send(UpdateBgEvent::Checked { silent, result });
            if let Some(w) = waker {
                w.wake();
            }
        });
    }

    pub fn trigger_download_update(
        &mut self,
        url: String,
        filename: String,
        mirror_prefix: String,
        expected_sha256: Option<String>,
        hot_update: bool,
        waker: Option<Waker>,
    ) {
        if self.update_downloading {
            return;
        }
        self.update_downloading = true;
        self.update_progress = Some(DownloadProgress {
            label: if hot_update {
                format!("正在下载热更新包 {filename}")
            } else {
                format!("正在下载安装包 {filename}")
            },
            downloaded: 0,
            total: None,
            step_index: 1,
            step_total: 1,
        });
        self.update_status = if hot_update {
            format!("正在下载热更新包 {filename} …")
        } else {
            format!("正在下载安装包 {filename} …")
        };
        let tx = self.update_tx.clone();
        let label = self.update_progress.as_ref().unwrap().label.clone();
        std::thread::spawn(move || {
            let progress_tx = tx.clone();
            let progress_waker = waker.clone();
            let res = store::download_app_asset_with_progress(
                &url,
                &filename,
                &mirror_prefix,
                expected_sha256.as_deref(),
                move |downloaded, total| {
                    let _ = progress_tx.send(UpdateBgEvent::Progress(DownloadProgress {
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
            if hot_update {
                match res {
                    Ok(path) => {
                        let _ = tx.send(UpdateBgEvent::HotUpdateApplying);
                        if let Some(ref w) = waker {
                            w.wake();
                        }
                        let apply_res = store::apply_seamless_hot_update(&path);
                        let _ = tx.send(UpdateBgEvent::HotUpdateReady(apply_res));
                    }
                    Err(e) => {
                        let _ = tx.send(UpdateBgEvent::Downloaded(Err(e)));
                    }
                }
            } else {
                let _ = tx.send(UpdateBgEvent::Downloaded(res));
            }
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
        while let Ok(evt) = self.avatar_rx.try_recv() {
            self.avatar_importing = false;
            match evt {
                AvatarBgEvent::Imported(Ok((saved_path, bmp))) => {
                    settings.user_avatar = saved_path;
                    let _ = settings.save();
                    self.pending_avatar_bitmap = Some(bmp);
                    msg = Some("✓ 自定义头像已更新".to_string());
                }
                AvatarBgEvent::Imported(Err(e)) => {
                    msg = Some(format!("✗ {e}"));
                }
            }
        }
        while let Ok(evt) = self.update_rx.try_recv() {
            match evt {
                UpdateBgEvent::Checked {
                    silent,
                    result: Ok(Some(info)),
                } => {
                    self.update_checking = false;
                    self.last_update_check_at = Some(Instant::now());
                    self.last_update_check_label =
                        Some(chrono::Local::now().format("%H:%M").to_string());
                    self.next_auto_update_check = Instant::now() + Duration::from_secs(30 * 60);
                    if info.has_update {
                        self.update_status = format!(
                            "发现新版本 v{}（当前 v{}）",
                            info.version,
                            env!("CARGO_PKG_VERSION")
                        );
                        if self.notified_update_version.as_deref() != Some(info.version.as_str()) {
                            self.notified_update_version = Some(info.version.clone());
                            self.update_banner_dismissed = false;
                            msg = Some(format!(
                                "发现 RTools 新版本 v{}，前往「管理中心 → 关于 RTools」一键更新",
                                info.version
                            ));
                        }
                    } else {
                        self.update_status = format!(
                            "✓ 当前已是最新版本 (v{})",
                            env!("CARGO_PKG_VERSION")
                        );
                        if !silent {
                            msg = Some(format!(
                                "✓ 当前已是最新版本 v{}",
                                env!("CARGO_PKG_VERSION")
                            ));
                        }
                    }
                    self.latest_release = Some(info);
                }
                UpdateBgEvent::Checked {
                    silent: _,
                    result: Ok(None),
                } => {
                    self.update_checking = false;
                    self.last_update_check_at = Some(Instant::now());
                    self.last_update_check_label =
                        Some(chrono::Local::now().format("%H:%M").to_string());
                    self.next_auto_update_check = Instant::now() + Duration::from_secs(30 * 60);
                    self.update_status = format!(
                        "当前版本 v{}（尚未发布正式 Release）",
                        env!("CARGO_PKG_VERSION")
                    );
                }
                UpdateBgEvent::Checked {
                    silent,
                    result: Err(e),
                } => {
                    self.update_checking = false;
                    // Auto-retry in 5 minutes when a background check fails (e.g. boot network not ready)
                    self.next_auto_update_check = Instant::now() + Duration::from_secs(5 * 60);
                    if !silent || self.latest_release.is_none() {
                        self.update_status = if silent {
                            format!(
                                "当前版本 v{}（上次后台检测未能连网，将在 5 分钟后自动重试）",
                                env!("CARGO_PKG_VERSION")
                            )
                        } else {
                            format!("✗ {e}")
                        };
                    }
                }
                UpdateBgEvent::Progress(p) => {
                    if let Some(total) = p.total {
                        let pct = p.percent_u8().unwrap_or(0);
                        self.update_status = format!(
                            "{} · {} / {} ({pct}%)",
                            p.label,
                            format_bytes_human(p.downloaded),
                            format_bytes_human(total)
                        );
                    } else {
                        self.update_status = format!(
                            "{} · 已下载 {}",
                            p.label,
                            format_bytes_human(p.downloaded)
                        );
                    }
                    self.update_progress = Some(p);
                }
                UpdateBgEvent::HotUpdateApplying => {
                    self.update_status = "正在解压并准备无缝重启…".to_string();
                    if let Some(ref mut prog) = self.update_progress {
                        prog.label = "正在解压并准备无缝重启…".to_string();
                        if let Some(total) = prog.total {
                            prog.downloaded = total;
                        }
                    }
                }
                UpdateBgEvent::HotUpdateReady(Ok(())) => {
                    self.update_downloading = false;
                    self.update_progress = None;
                    let m = "✓ 更新包已就绪，正在无缝重启以完成更新…".to_string();
                    self.update_status = m.clone();
                    self.want_quit_for_update = true;
                    msg = Some(m);
                }
                UpdateBgEvent::HotUpdateReady(Err(e)) => {
                    self.update_downloading = false;
                    self.update_progress = None;
                    let m = format!("热更新应用失败：{e}（可点击下方下载安装包手动安装）");
                    self.update_status = m.clone();
                    msg = Some(m);
                }
                UpdateBgEvent::Downloaded(Ok(path)) => {
                    self.update_downloading = false;
                    self.update_progress = None;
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
                    self.update_progress = None;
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
        avatar: &Bitmap,
        app_count: usize,
        is_scanning: bool,
        dynamic_plugins: &[InstalledDynamicPlugin],
        mirror_prefix: &str,
        waker: Option<Waker>,
    ) -> SettingsActions {
        let mut act = SettingsActions::default();
        let t = ui.theme();

        // Handle custom avatar image picker result from any settings tab
        if let Some([path]) = ui.file_dialog_result("user_avatar_pick") {
            self.trigger_import_avatar(path.clone(), waker.clone());
            act.toast = Some("正在裁剪并应用自定义头像…".to_string());
        }

        if self.active_tab == SettingsTab::MyData && self.stats_dirty {
            self.stats_cache = db::all_namespace_stats();
            self.stats_dirty = false;
            if let Some(ref ns) = self.expanded_data_ns {
                self.expanded_docs_cache = PluginDb::new(ns).all_docs(None);
            }
        }

        ui.row().fill().children(|ui| {
            // Left grouped navigation sidebar
            ui.column()
                .w(186)
                .h_fill()
                .p(12)
                .gap(4)
                .bg(t.surface)
                .children(|ui| {
                    // Section: 个人中心
                    ui.row().px(10).py(4).children(|ui| {
                        ui.text("个人中心").text_sm().muted();
                    });
                    for &(tab, label, icon) in SettingsTab::PERSONAL_TABS {
                        self.render_sidebar_item(ui, tab, label, icon, false);
                    }

                    ui.row().h(8).children(|_| {});

                    // Section: 偏好设置
                    ui.row().px(10).py(4).children(|ui| {
                        ui.text("偏好设置").text_sm().muted();
                    });
                    for &(tab, label, icon) in SettingsTab::PREFERENCE_TABS {
                        let show_new = tab == SettingsTab::About && self.has_app_update();
                        self.render_sidebar_item(ui, tab, label, icon, show_new);
                    }

                    ui.spacer();
                    ui.separator();

                    // Bottom Plugin Market entry
                    let (_, m_resp) = ui
                        .row()
                        .w_fill()
                        .px(10)
                        .py(8)
                        .gap(8)
                        .rounded_md()
                        .items_center()
                        .hover(|s| s.bg(t.muted.alpha(0.75)))
                        .children_with_response(|ui| {
                            ui.icon(IconName::Cube).size(16).text_color(t.muted_foreground);
                            ui.text("插件应用市场").text_sm().font_medium();
                        });
                    if m_resp.hovered() {
                        ui.set_cursor(CursorIcon::Pointer);
                    }
                    if m_resp.clicked() {
                        act.open_store = true;
                    }
                });

            ui.vertical_separator();

            // Right content area
            ui.scroll().fill().children(|ui| {
                ui.column().w_fill().p(18).gap(14).children(|ui| match self.active_tab {
                    SettingsTab::MyData => {
                        self.render_my_data(
                            ui,
                            settings,
                            logo,
                            avatar,
                            dynamic_plugins,
                            waker,
                            &mut act,
                        );
                    }
                    SettingsTab::General => {
                        self.render_general(ui, settings, &mut act);
                    }
                    SettingsTab::LocalLaunch => {
                        self.render_local_launch(ui, settings, waker, &mut act);
                    }
                    SettingsTab::Indexing => {
                        self.render_indexing(ui, settings, app_count, is_scanning, &mut act);
                    }
                    SettingsTab::Appearance => {
                        self.render_appearance(ui, settings, avatar, &mut act);
                    }
                    SettingsTab::Plugins => {
                        self.render_plugins(ui, settings, dynamic_plugins, &mut act);
                    }
                    SettingsTab::About => {
                        self.render_about(ui, settings, logo, mirror_prefix, waker, &mut act);
                    }
                });
            });
        });

        act
    }

    fn render_sidebar_item(
        &mut self,
        ui: &mut Ui<'_>,
        tab: SettingsTab,
        label: &str,
        icon: IconName,
        show_new_badge: bool,
    ) {
        let t = ui.theme();
        let is_cur = self.active_tab == tab;
        let item_bg = if is_cur {
            if t.is_dark() {
                Color::hex(0x42424a)
            } else {
                t.accent.alpha(0.14)
            }
        } else {
            Color::hex(0x000000).alpha(0.0)
        };
        let hover_bg = if is_cur {
            item_bg
        } else {
            t.muted.alpha(0.75)
        };
        let text_col = if is_cur {
            if t.is_dark() {
                Color::hex(0xffffff)
            } else {
                t.accent
            }
        } else {
            t.foreground
        };

        let col_builder = ui
            .row()
            .w_fill()
            .px(10)
            .py(8)
            .gap(10)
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
            if show_new_badge {
                ui.spacer();
                ui.badge("新").primary();
            }
        });
        if resp.hovered() {
            ui.set_cursor(CursorIcon::Pointer);
        }
        if resp.clicked() {
            self.active_tab = tab;
            if tab == SettingsTab::MyData {
                self.stats_dirty = true;
            }
        }
    }

    // -----------------------------------------------------------------------
    // Tab: 设置 (使用偏好 + 悬浮球 + 超级面板，对齐图2 & 图3)
    // -----------------------------------------------------------------------
    fn render_general(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut AppSettings,
        act: &mut SettingsActions,
    ) {
        let t = ui.theme();

        // Handle wallpaper image file dialog result
        if let Some([path]) = ui.file_dialog_result("sp_wallpaper") {
            settings.super_panel.wallpaper = path.to_string_lossy().into_owned();
            let _ = settings.save();
            act.super_panel_changed = true;
            act.toast = Some("已更新超级面板壁纸".to_string());
        }

        // Section 1: 使用偏好
        ui.text("使用偏好").font_semibold().text_color(t.accent);

        ui.column()
            .w_fill()
            .p(14)
            .gap(12)
            .rounded_lg()
            .bg(t.surface)
            .border(1.0, t.border)
            .children(|ui| {
                // 搜索框快捷键
                ui.row().w_fill().items_center().gap(10).children(|ui| {
                    ui.text("搜索框快捷键").font_medium().w_fill();
                    ui.column().gap(4).items_end().children(|ui| {
                        let mut hk_idx = HotkeyPreset::ALL
                            .iter()
                            .position(|&h| h == settings.hotkey)
                            .unwrap_or(0);
                        let opts: Vec<(usize, &str)> = HotkeyPreset::ALL
                            .iter()
                            .enumerate()
                            .map(|(i, h)| (i, h.label()))
                            .collect();
                        ui.select(&mut hk_idx, &opts).small().w(220);
                        if let Some(&picked) = HotkeyPreset::ALL.get(hk_idx)
                            && picked != settings.hotkey
                        {
                            settings.hotkey = picked;
                            let _ = settings.save();
                            act.hotkey_changed = true;
                            act.toast = Some(format!("全局快捷键已切换为 {}", picked.label()));
                        }
                        ui.row().gap(8).children(|ui| {
                            for preset in [HotkeyPreset::AltSpace, HotkeyPreset::CtrlSpace] {
                                let is_cur = settings.hotkey == preset;
                                let col = if is_cur {
                                    t.accent
                                } else {
                                    t.muted_foreground
                                };
                                let (_, r) = ui
                                    .row()
                                    .px(4)
                                    .py(1)
                                    .children_with_response(|ui| {
                                        ui.text(preset.label()).text_sm().text_color(col);
                                    });
                                if r.hovered() {
                                    ui.set_cursor(CursorIcon::Pointer);
                                }
                                if r.clicked() && !is_cur {
                                    settings.hotkey = preset;
                                    let _ = settings.save();
                                    act.hotkey_changed = true;
                                    act.toast =
                                        Some(format!("全局快捷键已切换为 {}", preset.label()));
                                }
                            }
                        });
                    });
                });

                ui.separator();

                // 悬浮球
                ui.row().w_fill().items_center().gap(10).children(|ui| {
                    ui.row().gap(6).items_center().w_fill().children(|ui| {
                        ui.text("悬浮球").font_medium();
                        ui.icon(IconName::Help)
                            .size(14)
                            .text_color(t.muted_foreground)
                            .tooltip("在桌面显示可自由拖动的置顶悬浮球：单击呼出/隐藏搜索框，右键打开快捷菜单（市场/设置/重启/隐藏）");
                    });
                    if settings.float_ball_enabled
                        && ui.button("重置位置").outline().small().clicked()
                    {
                        act.reset_float_ball_pos = true;
                        act.toast = Some("已将悬浮球复位到主屏幕右侧".to_string());
                    }
                    let prev = settings.float_ball_enabled;
                    ui.switch(&mut settings.float_ball_enabled, "");
                    if settings.float_ball_enabled != prev {
                        let _ = settings.save();
                        act.float_ball_changed = true;
                        act.toast = Some(if settings.float_ball_enabled {
                            "已开启桌面悬浮球（显示在屏幕右侧，可自由拖动，单击呼出搜索框）".to_string()
                        } else {
                            "已关闭桌面悬浮球".to_string()
                        });
                    }
                });
            });

        // Section 2: 超级面板 (严格对齐图2 & 图3)
        ui.row().w_fill().items_center().children(|ui| {
            ui.text("超级面板").font_semibold().text_color(t.accent);
            ui.spacer();
            if ui.button("立即预览面板").outline().small().clicked() {
                act.preview_super_panel = true;
            }
        });

        ui.column()
            .w_fill()
            .p(14)
            .gap(12)
            .rounded_lg()
            .bg(t.surface)
            .border(1.0, t.border)
            .children(|ui| {
                // 启用超级面板
                ui.row().w_fill().items_center().gap(10).children(|ui| {
                    ui.text("启用超级面板").font_medium().w_fill();
                    let prev = settings.super_panel.enabled;
                    ui.switch(&mut settings.super_panel.enabled, "");
                    if settings.super_panel.enabled != prev {
                        let _ = settings.save();
                        act.super_panel_changed = true;
                        act.toast = Some(if settings.super_panel.enabled {
                            format!(
                                "已启用超级面板（{}呼出）",
                                settings.super_panel.trigger.label()
                            )
                        } else {
                            "已关闭超级面板".to_string()
                        });
                    }
                });

                ui.separator();

                // 鼠标按键弹出
                ui.row().w_fill().items_center().gap(10).children(|ui| {
                    ui.text("鼠标按键弹出").font_medium().w_fill();
                    let mut trig_idx = SuperPanelTrigger::ALL
                        .iter()
                        .position(|&tr| tr == settings.super_panel.trigger)
                        .unwrap_or(0);
                    let opts: Vec<(usize, &str)> = SuperPanelTrigger::ALL
                        .iter()
                        .enumerate()
                        .map(|(i, tr)| (i, tr.label()))
                        .collect();
                    ui.select(&mut trig_idx, &opts).small().w(220);
                    if let Some(&picked) = SuperPanelTrigger::ALL.get(trig_idx)
                        && picked != settings.super_panel.trigger
                    {
                        settings.super_panel.trigger = picked;
                        let _ = settings.save();
                        act.super_panel_changed = true;
                    }
                });

                // 长按毫秒响应 (仅选择长按鼠标右键时显示，严格还原图3！)
                if settings.super_panel.trigger == SuperPanelTrigger::LongRightClick {
                    ui.row().w_fill().items_center().gap(10).children(|ui| {
                        ui.text("长按毫秒响应").font_medium().w_fill();
                        ui.column().w(220).gap(4).children(|ui| {
                            let prev_ms = settings.super_panel.long_press_ms;
                            ui.slider(&mut settings.super_panel.long_press_ms, 200..=500)
                                .step(50)
                                .w_fill();
                            if settings.super_panel.long_press_ms != prev_ms {
                                let _ = settings.save();
                                act.super_panel_changed = true;
                            }
                            ui.row().w_fill().justify_between().children(|ui| {
                                for ms in [250u32, 300, 350, 450] {
                                    let active = settings.super_panel.long_press_ms == ms;
                                    let col = if active {
                                        t.accent
                                    } else {
                                        t.muted_foreground
                                    };
                                    let (_, r) = ui.row().children_with_response(|ui| {
                                        ui.text(format_args!("{ms} 毫秒"))
                                            .text_sm()
                                            .text_color(col);
                                    });
                                    if r.hovered() {
                                        ui.set_cursor(CursorIcon::Pointer);
                                    }
                                    if r.clicked() {
                                        settings.super_panel.long_press_ms = ms;
                                        let _ = settings.save();
                                        act.super_panel_changed = true;
                                    }
                                }
                            });
                        });
                    });
                }

                ui.separator();

                // 个性化壁纸
                ui.row().w_fill().items_center().gap(10).children(|ui| {
                    ui.text("个性化壁纸").font_medium().w_fill();
                    let wp_label = wallpaper_display_label(&settings.super_panel.wallpaper);
                    ui.row().gap(6).items_center().children(|ui| {
                        if ui.button(wp_label).outline().small().clicked() {
                            // Cycle built-in presets quickly or let user pick image
                            settings.super_panel.wallpaper =
                                next_wallpaper_preset(&settings.super_panel.wallpaper).to_string();
                            let _ = settings.save();
                            act.super_panel_changed = true;
                        }
                        if ui
                            .button("选图")
                            .ghost()
                            .small()
                            .tooltip("选择本地 PNG/JPG 作为超级面板背景")
                            .clicked()
                        {
                            ui.show_file_dialog(
                                "sp_wallpaper",
                                FileDialog::open_file()
                                    .title("选择超级面板壁纸")
                                    .filter("图片文件", &["png", "jpg", "jpeg"]),
                            );
                        }
                        if !settings.super_panel.wallpaper.is_empty()
                            && ui.button("清除").ghost().small().clicked()
                        {
                            settings.super_panel.wallpaper.clear();
                            let _ = settings.save();
                            act.super_panel_changed = true;
                        }
                    });
                });

                ui.separator();

                // 英文快速翻译
                ui.row().w_fill().items_center().gap(10).children(|ui| {
                    ui.row().gap(6).items_center().w_fill().children(|ui| {
                        ui.text("英文快速翻译").font_medium();
                        ui.icon(IconName::Help)
                            .size(14)
                            .text_color(t.muted_foreground)
                            .tooltip("选中英文单词呼出超级面板时优先推荐翻译/查词动作");
                    });
                    let prev = settings.super_panel.quick_translate;
                    ui.switch(&mut settings.super_panel.quick_translate, "");
                    if settings.super_panel.quick_translate != prev {
                        let _ = settings.save();
                    }
                });

                ui.separator();

                // 自动固定“功能”
                ui.row().w_fill().items_center().gap(10).children(|ui| {
                    ui.row().gap(6).items_center().w_fill().children(|ui| {
                        ui.text("自动固定“功能”").font_medium();
                        ui.icon(IconName::Help)
                            .size(14)
                            .text_color(t.muted_foreground)
                            .tooltip("高频使用的插件与系统功能自动置顶在超级面板首行");
                    });
                    let prev = settings.super_panel.auto_pin_features;
                    ui.switch(&mut settings.super_panel.auto_pin_features, "");
                    if settings.super_panel.auto_pin_features != prev {
                        let _ = settings.save();
                    }
                });

                ui.separator();

                // 屏蔽弹出
                ui.column().w_fill().gap(8).children(|ui| {
                    ui.row().w_fill().items_center().gap(8).children(|ui| {
                        ui.text("屏蔽弹出").font_medium();
                        ui.spacer();
                        ui.text_input(&mut self.new_blocked_app)
                            .placeholder("输入进程名如 mstsc.exe 回车添加")
                            .small()
                            .w(210);
                        if ui.button("添加").outline().small().clicked() {
                            let name = self.new_blocked_app.trim().to_string();
                            if !name.is_empty()
                                && !settings
                                    .super_panel
                                    .blocked_apps
                                    .iter()
                                    .any(|x| x.eq_ignore_ascii_case(&name))
                            {
                                settings.super_panel.blocked_apps.push(name);
                                self.new_blocked_app.clear();
                                let _ = settings.save();
                                act.super_panel_changed = true;
                            }
                        }
                    });
                    if !settings.super_panel.blocked_apps.is_empty() {
                        let mut remove_idx = None;
                        for (row_i, chunk) in settings.super_panel.blocked_apps.chunks(4).enumerate()
                        {
                            ui.row().w_fill().gap(6).children(|ui| {
                                for (j, app_name) in chunk.iter().enumerate() {
                                    if ui.badge(app_name).closable().closed() {
                                        remove_idx = Some(row_i * 4 + j);
                                    }
                                }
                            });
                        }
                        if let Some(i) = remove_idx {
                            settings.super_panel.blocked_apps.remove(i);
                            let _ = settings.save();
                            act.super_panel_changed = true;
                        }
                    }
                });
            });

        // Section 3: 窗口与启动行为 (保留所有原有通用设置)
        ui.text("窗口与启动行为").font_semibold().text_color(t.accent);

        ui.column()
            .w_fill()
            .p(14)
            .gap(12)
            .rounded_lg()
            .bg(t.surface)
            .border(1.0, t.border)
            .children(|ui| {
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
                        ui.text("点击其他应用窗口时自动收起 RTools")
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

                // Auto paste newly copied clipboard content
                ui.row().w_fill().items_center().gap(10).children(|ui| {
                    ui.column().w_fill().gap(2).children(|ui| {
                        ui.text("呼出时自动识别剪贴板新内容").font_medium();
                        ui.text("复制文本/JSON 后首次呼出自动填入并智能匹配插件")
                            .text_sm()
                            .muted();
                    });
                    let prev = settings.auto_paste_clipboard;
                    ui.switch(&mut settings.auto_paste_clipboard, "");
                    if settings.auto_paste_clipboard != prev {
                        let _ = settings.save();
                    }
                });

                ui.separator();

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
                    let opts: Vec<(usize, &str)> = modes
                        .iter()
                        .enumerate()
                        .map(|(i, m)| (i, m.label()))
                        .collect();
                    ui.select(&mut idx, &opts).small().w(195);
                    if let Some(&picked) = modes.get(idx)
                        && picked != settings.window_place
                    {
                        settings.window_place = picked;
                        let _ = settings.save();
                    }
                });

                ui.separator();

                // Auto-clear query delay
                ui.row().w_fill().items_center().gap(10).children(|ui| {
                    ui.column().w_fill().gap(2).children(|ui| {
                        ui.text("隐藏后自动返回首页并清空搜索").font_medium();
                        ui.text("主窗口隐藏超过设定时间后，下次呼出自动回到主搜索框")
                            .text_sm()
                            .muted();
                    });
                    let custom_label;
                    let mut delays: Vec<(u32, &str)> = vec![
                        (0, "立即重置"),
                        (60, "1 分钟后"),
                        (180, "3 分钟后"),
                        (u32::MAX, "永不自动重置"),
                    ];
                    let initial_idx = match delays
                        .iter()
                        .position(|&(d, _)| d == settings.clear_query_delay_secs)
                    {
                        Some(i) => i,
                        None => {
                            custom_label = format!("自定义 ({} 秒)", settings.clear_query_delay_secs);
                            delays.push((settings.clear_query_delay_secs, custom_label.as_str()));
                            delays.len() - 1
                        }
                    };
                    let mut idx = initial_idx;
                    let opts: Vec<(usize, &str)> = delays
                        .iter()
                        .enumerate()
                        .map(|(i, (_, l))| (i, *l))
                        .collect();
                    ui.select(&mut idx, &opts).small().w(150);
                    if idx != initial_idx
                        && let Some(&(d, _)) = delays.get(idx)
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

    // -----------------------------------------------------------------------
    // Tab: 本地启动 (严格对齐图1)
    // -----------------------------------------------------------------------
    fn render_local_launch(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut AppSettings,
        waker: Option<Waker>,
        act: &mut SettingsActions,
    ) {
        let t = ui.theme();

        // Handle multi-file picker result
        if let Some(paths) = ui.file_dialog_result("local_launch_files") {
            let mut added = 0usize;
            for p in paths {
                let p_str = p.to_string_lossy().into_owned();
                if !settings
                    .local_launch_items
                    .iter()
                    .any(|it| it.path.eq_ignore_ascii_case(&p_str))
                {
                    settings
                        .local_launch_items
                        .push(LocalLaunchItem::from_path(p_str));
                    added += 1;
                }
            }
            if added > 0 {
                let _ = settings.save();
                act.local_launch_changed = true;
                act.toast = Some(format!("已添加 {added} 个本地启动项，现在可直接在主搜索框搜索启动"));
            }
        }

        // Top master switch bar: 开启本地启动 ? [Switch]
        ui.row()
            .w_fill()
            .px(4)
            .py(6)
            .items_center()
            .gap(8)
            .children(|ui| {
                ui.text("开启本地启动").font_semibold();
                ui.icon(IconName::Help)
                    .size(15)
                    .text_color(t.muted_foreground)
                    .tooltip("开启后，下方自定义的绿色便携软件、脚本或文档将直接接入 RTools 主搜索框，支持中文/拼音秒搜启动");
                ui.spacer();
                let prev = settings.local_launch_enabled;
                ui.switch(&mut settings.local_launch_enabled, "");
                if settings.local_launch_enabled != prev {
                    let _ = settings.save();
                    act.local_launch_changed = true;
                    act.toast = Some(if settings.local_launch_enabled {
                        "已开启本地启动搜索".to_string()
                    } else {
                        "已暂停自定义本地启动搜索".to_string()
                    });
                }
            });

        // Sub-header bar: 自定义文件启动      [+] [...]
        ui.row()
            .w_fill()
            .px(12)
            .py(8)
            .rounded_md()
            .bg(t.surface)
            .items_center()
            .gap(6)
            .children(|ui| {
                ui.text("自定义文件启动").text_sm().muted();
                if !settings.local_launch_items.is_empty() {
                    ui.badge(format_args!("{}", settings.local_launch_items.len()));
                }
                ui.spacer();

                if !self.selected_local_launch.is_empty()
                    && ui
                        .button(format!("删除选中 ({})", self.selected_local_launch.len()))
                        .danger()
                        .small()
                        .clicked()
                {
                    let to_del = self.selected_local_launch.clone();
                    settings
                        .local_launch_items
                        .retain(|it| !to_del.contains(&it.id));
                    self.selected_local_launch.clear();
                    let _ = settings.save();
                    act.local_launch_changed = true;
                    act.toast = Some("已删除选中的本地启动项".to_string());
                }

                let add_resp = ui
                    .button("")
                    .icon(IconName::Plus)
                    .icon_only()
                    .ghost()
                    .small()
                    .tooltip("选择本地文件 / 便携软件 (.exe / .lnk / .bat / 任意文件)")
                    .response();
                if add_resp.hovered() {
                    ui.set_cursor(CursorIcon::Pointer);
                }
                if add_resp.clicked() {
                    ui.show_file_dialog(
                        "local_launch_files",
                        FileDialog::open_files()
                            .title("添加自定义文件启动")
                            .filter("程序与快捷方式", &["exe", "lnk", "bat", "cmd", "msc", "ps1"]),
                    );
                }

                let more_resp = ui
                    .button("")
                    .icon(IconName::More)
                    .icon_only()
                    .ghost()
                    .small()
                    .tooltip("手动输入路径 / 管理选项")
                    .response();
                if more_resp.hovered() {
                    ui.set_cursor(CursorIcon::Pointer);
                }
                if more_resp.clicked() {
                    self.show_local_launch_manual = !self.show_local_launch_manual;
                }
            });

        // Optional manual path entry & quick actions drawer
        if self.show_local_launch_manual {
            ui.row()
                .w_fill()
                .p(10)
                .gap(8)
                .rounded_md()
                .bg(t.surface)
                .items_center()
                .children(|ui| {
                    ui.text_input(&mut self.new_local_launch_path)
                        .placeholder(r"粘贴程序或文件完整路径，如 D:\Software\geek.exe")
                        .small()
                        .w_fill();
                    if ui.button("添加路径").primary().small().clicked() {
                        let raw = self
                            .new_local_launch_path
                            .trim()
                            .trim_matches('"')
                            .to_string();
                        if raw.is_empty() {
                            act.toast = Some("请先输入文件路径".to_string());
                        } else if !PathBuf::from(&raw).exists() {
                            act.toast = Some(format!("文件不存在：{raw}"));
                        } else if settings
                            .local_launch_items
                            .iter()
                            .any(|it| it.path.eq_ignore_ascii_case(&raw))
                        {
                            act.toast = Some("该文件已在本地启动列表中".to_string());
                        } else {
                            settings
                                .local_launch_items
                                .push(LocalLaunchItem::from_path(raw));
                            self.new_local_launch_path.clear();
                            let _ = settings.save();
                            act.local_launch_changed = true;
                            act.toast = Some("已添加到本地启动列表".to_string());
                        }
                    }
                });
        }

        // Items list (mirroring Screenshot 1: real file icon, bold name, grey path, launch/pin btn, checkbox)
        if settings.local_launch_items.is_empty() {
            ui.column()
                .w_fill()
                .p(28)
                .gap(8)
                .items_center()
                .rounded_lg()
                .bg(t.surface)
                .border(1.0, t.border)
                .children(|ui| {
                    let rocket_bmp = icon_util::get_plugin_bitmap("local-launch");
                    ui.image(&rocket_bmp).size(42, 42);
                    ui.text("暂未添加自定义文件启动项").font_semibold();
                    ui.text("点击上方「+」号添加便携软件、脚本或常用文档，即可在搜索框秒搜启动")
                        .text_sm()
                        .muted();
                    if ui
                        .button("选择文件添加")
                        .icon(IconName::Plus)
                        .primary()
                        .small()
                        .clicked()
                    {
                        ui.show_file_dialog(
                            "local_launch_files",
                            FileDialog::open_files().title("添加自定义文件启动"),
                        );
                    }
                });
            return;
        }

        let mut launch_path: Option<String> = None;
        let mut reveal_path: Option<String> = None;
        let mut toggle_pin_idx: Option<usize> = None;

        ui.column().w_fill().gap(4).children(|ui| {
            for (idx, item) in settings.local_launch_items.iter().enumerate() {
                let target = LaunchTarget::ShellPath(item.path.clone());
                let icon_bmp = icon_util::get_app_icon_nonblocking(&target, waker.clone())
                    .unwrap_or_else(|| icon_util::get_plugin_bitmap("local-launch"));
                let mut is_checked = self.selected_local_launch.contains(&item.id);
                let prev_checked = is_checked;

                ui.row()
                    .w_fill()
                    .px(12)
                    .py(10)
                    .gap(12)
                    .rounded_md()
                    .items_center()
                    .hover(|s| s.bg(t.surface))
                    .children(|ui| {
                        ui.image(&icon_bmp).size(34, 34);

                        let (_, info_resp) = ui
                            .column()
                            .w_fill()
                            .gap(2)
                            .children_with_response(|ui| {
                                ui.row().gap(6).items_center().children(|ui| {
                                    ui.text(&item.name).font_semibold();
                                    if item.pinned {
                                        ui.badge("置顶").primary();
                                    }
                                });
                                ui.text(&item.path).text_sm().muted().truncate();
                            });
                        if info_resp.hovered() {
                            ui.set_cursor(CursorIcon::Pointer);
                        }
                        if info_resp.clicked() {
                            launch_path = Some(item.path.clone());
                        }
                        if info_resp.secondary_clicked() {
                            reveal_path = Some(item.path.clone());
                        }

                        // Launch / Eject-up arrow button (matches Screenshot 1 triangle-up icon)
                        let launch_btn = ui
                            .button("")
                            .icon(IconName::ArrowUp)
                            .icon_only()
                            .ghost()
                            .small()
                            .tooltip("立即启动（右键置顶）")
                            .response();
                        if launch_btn.hovered() {
                            ui.set_cursor(CursorIcon::Pointer);
                        }
                        if launch_btn.clicked() {
                            launch_path = Some(item.path.clone());
                        } else if launch_btn.secondary_clicked() {
                            toggle_pin_idx = Some(idx);
                        }

                        ui.checkbox(&mut is_checked, "");
                    });

                if is_checked != prev_checked {
                    if is_checked {
                        self.selected_local_launch.insert(item.id.clone());
                    } else {
                        self.selected_local_launch.remove(&item.id);
                    }
                }
            }
        });

        if let Some(p) = launch_path {
            match win_util::shell_open(&p) {
                Ok(()) => act.toast = Some(format!("已启动：{p}")),
                Err(e) => act.toast = Some(e),
            }
        }
        if let Some(p) = reveal_path {
            let _ = win_util::reveal_in_explorer(&p);
        }
        if let Some(idx) = toggle_pin_idx
            && let Some(it) = settings.local_launch_items.get_mut(idx)
        {
            it.pinned = !it.pinned;
            let pinned = it.pinned;
            if pinned {
                let moved = settings.local_launch_items.remove(idx);
                settings.local_launch_items.insert(0, moved);
            }
            let _ = settings.save();
            act.local_launch_changed = true;
        }
    }

    // -----------------------------------------------------------------------
    // Tab: 个人中心 / 我的数据 (顶部个人资料头像卡片 + 本地/云同步文档统计)
    // -----------------------------------------------------------------------
    #[allow(clippy::too_many_arguments)]
    fn render_my_data(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut AppSettings,
        logo: &Bitmap,
        avatar: &Bitmap,
        dynamic_plugins: &[InstalledDynamicPlugin],
        waker: Option<Waker>,
        act: &mut SettingsActions,
    ) {
        let t = ui.theme();
        let total_bytes: u64 = self.stats_cache.iter().map(|s| s.size_bytes).sum();
        let total_docs: usize = self.stats_cache.iter().map(|s| s.active_docs).sum();
        let cloud_enabled = settings.cloud_sync.provider != CloudSyncProvider::Disabled;

        // Profile & Custom Avatar Card (uTools-inspired Personal Center header)
        let mut pick_avatar = false;
        let mut reset_avatar = false;
        let has_custom_avatar = !settings.user_avatar.trim().is_empty();
        ui.row()
            .w_fill()
            .p(16)
            .gap(14)
            .rounded_lg()
            .bg(t.surface)
            .border(1.0, t.border)
            .items_center()
            .children(|ui| {
                let (_, av_resp) = ui
                    .row()
                    .size(56, 56)
                    .rounded_full()
                    .items_center()
                    .justify_center()
                    .border(2.0, t.accent.alpha(0.45))
                    .hover(|s| s.border(2.0, t.accent))
                    .children_with_response(|ui| {
                        ui.image(avatar).size(50, 50);
                    });
                ui.tooltip(&av_resp, "点击更换自定义头像");
                if av_resp.hovered() {
                    ui.set_cursor(CursorIcon::Pointer);
                }
                if av_resp.clicked() && !self.avatar_importing {
                    pick_avatar = true;
                }

                ui.column().w_fill().gap(6).children(|ui| {
                    ui.row().w_fill().items_center().gap(8).children(|ui| {
                        let prev_nick = settings.user_nickname.clone();
                        ui.text_input(&mut settings.user_nickname)
                            .placeholder("输入昵称")
                            .small()
                            .w(180);
                        if settings.user_nickname != prev_nick {
                            let _ = settings.save();
                        }
                        if has_custom_avatar {
                            ui.badge("自定义头像").primary();
                        }
                    });
                    ui.text("点击头像可选择本地图片（自动裁剪为圆形，支持 PNG / JPG / BMP / GIF / WEBP）")
                        .text_sm()
                        .muted();
                });

                ui.row().gap(6).items_center().children(|ui| {
                    let btn_txt = if self.avatar_importing {
                        "处理中…"
                    } else {
                        "更换头像"
                    };
                    if ui.button(btn_txt).outline().small().clicked() && !self.avatar_importing {
                        pick_avatar = true;
                    }
                    if has_custom_avatar
                        && ui.button("恢复默认").ghost().small().clicked()
                        && !self.avatar_importing
                    {
                        reset_avatar = true;
                    }
                });
            });

        if pick_avatar {
            ui.show_file_dialog(
                "user_avatar_pick",
                FileDialog::open_file()
                    .title("选择个人头像图片")
                    .filter("图片文件", &["png", "jpg", "jpeg", "bmp", "gif", "webp"]),
            );
        }
        if reset_avatar {
            icon_util::clear_user_avatar_file();
            settings.user_avatar.clear();
            let _ = settings.save();
            act.avatar_reset = true;
            act.toast = Some("已恢复默认头像".to_string());
        }

        // Top 3-column summary header
        ui.column()
            .w_fill()
            .p(16)
            .gap(10)
            .rounded_lg()
            .bg(t.surface)
            .border(1.0, t.border)
            .children(|ui| {
                // Top-right usage badge
                ui.row().w_fill().items_center().children(|ui| {
                    ui.spacer();
                    ui.badge(format_args!("已用 {}", format_bytes_human(total_bytes)));
                });

                ui.row()
                    .w_fill()
                    .items_center()
                    .justify_between()
                    .px(12)
                    .pb(6)
                    .children(|ui| {
                        // Left: Local docs count
                        ui.column().items_center().gap(6).w(180).children(|ui| {
                            ui.icon(IconName::Monitor)
                                .size(30)
                                .text_color(t.muted_foreground);
                            ui.text(format_args!("本地存储文档：{total_docs}份"))
                                .text_sm()
                                .font_medium();
                        });

                        // Center: Sync arrows + 刷新 pill button
                        ui.column().items_center().gap(8).children(|ui| {
                            ui.icon(IconName::ArrowLeftRight)
                                .size(22)
                                .text_color(t.muted_foreground);
                            ui.row().gap(6).children(|ui| {
                                if ui
                                    .button("刷新")
                                    .icon(IconName::Refresh)
                                    .outline()
                                    .small()
                                    .clicked()
                                {
                                    self.stats_dirty = true;
                                    act.toast = Some("已刷新本地文档统计".to_string());
                                }
                                if cloud_enabled
                                    && ui
                                        .button(if self.syncing { "同步中…" } else { "同步" })
                                        .primary()
                                        .small()
                                        .clicked()
                                    && !self.syncing
                                {
                                    let _ = settings.save();
                                    let cfg = settings.cloud_sync.clone();
                                    let tx = self.sync_tx.clone();
                                    let wk = waker.clone();
                                    self.syncing = true;
                                    self.sync_status = "正在连接云端执行拉取合并与推送…".to_string();
                                    std::thread::spawn(move || {
                                        let res = db::run_cloud_sync(&cfg);
                                        let _ = tx.send(SyncBgEvent::Finished(res));
                                        if let Some(w) = wk {
                                            w.wake();
                                        }
                                    });
                                }
                            });
                        });

                        // Right: Cloud sync status
                        ui.column().items_center().gap(6).w(180).children(|ui| {
                            ui.icon(IconName::Cloud)
                                .size(30)
                                .text_color(if cloud_enabled {
                                    t.accent
                                } else {
                                    t.muted_foreground
                                });
                            if cloud_enabled {
                                ui.text(format_args!("云端同步文档：{total_docs}份"))
                                    .text_sm()
                                    .font_medium();
                            } else {
                                ui.text("云端同步：未启用")
                                    .text_sm()
                                    .muted();
                            }
                        });
                    });

                ui.separator();

                ui.row().w_fill().items_center().gap(8).children(|ui| {
                    ui.text(&self.sync_status).text_sm().muted().w_fill().truncate();
                    if ui
                        .button(if self.show_cloud_config {
                            "收起同步与备份设置"
                        } else {
                            "云同步与备份设置"
                        })
                        .ghost()
                        .small()
                        .clicked()
                    {
                        self.show_cloud_config = !self.show_cloud_config;
                    }
                });
            });

        // Collapsible Cloud Sync + Local Backup configuration panel
        if self.show_cloud_config {
            self.render_cloud_backup_panel(ui, settings, waker.clone(), act);
        }

        // Build lookup map of installed plugins by id
        let installed_map: HashMap<&str, (usize, &InstalledDynamicPlugin)> = dynamic_plugins
            .iter()
            .enumerate()
            .map(|(i, dp)| (dp.manifest.id.as_str(), (i, dp)))
            .collect();

        // Sort stats: `rtools-core` first as "主程序", then alphabetically by display name
        let mut rows: Vec<NamespaceStat> = self.stats_cache.clone();
        if !rows.iter().any(|s| s.namespace == "rtools-core") {
            rows.insert(
                0,
                NamespaceStat {
                    namespace: "rtools-core".to_string(),
                    active_docs: 0,
                    tombstones: 0,
                    size_bytes: 0,
                    last_updated: 0,
                },
            );
        }
        rows.sort_by(|a, b| {
            let a_main = a.namespace == "rtools-core";
            let b_main = b.namespace == "rtools-core";
            b_main
                .cmp(&a_main)
                .then_with(|| a.namespace.cmp(&b.namespace))
        });

        let mut toggle_expand_ns: Option<String> = None;
        let mut delete_doc_req: Option<(String, String)> = None;

        // Per-plugin data rows (Screenshot 5 style: bespoke icon + name + doc count + action pill + link + list)
        ui.column().w_fill().gap(4).children(|ui| {
            for st in &rows {
                let is_main = st.namespace == "rtools-core";
                let installed_info = installed_map.get(st.namespace.as_str()).copied();
                let display_name = if is_main {
                    "主程序".to_string()
                } else if let Some((_, dp)) = installed_info {
                    dp.manifest.name.clone()
                } else {
                    friendly_plugin_name(&st.namespace)
                };
                let bmp = if is_main {
                    logo.clone()
                } else if let Some((_, dp)) = installed_info {
                    icon_util::get_plugin_bitmap_for(
                        &dp.manifest.id,
                        Some(&dp.dir),
                        Some(&dp.manifest.icon),
                    )
                } else {
                    icon_util::get_plugin_bitmap(&st.namespace)
                };
                let is_expanded = self.expanded_data_ns.as_deref() == Some(st.namespace.as_str());

                ui.column()
                    .w_fill()
                    .rounded_md()
                    .bg(if is_expanded {
                        t.surface
                    } else {
                        Color::hex(0x000000).alpha(0.0)
                    })
                    .children(|ui| {
                        ui.row()
                            .w_fill()
                            .px(12)
                            .py(9)
                            .gap(12)
                            .rounded_md()
                            .items_center()
                            .hover(|s| s.bg(t.surface))
                            .children(|ui| {
                                ui.image(&bmp).size(36, 36);

                                ui.column().w_fill().gap(2).children(|ui| {
                                    ui.text(&display_name).font_medium();
                                    ui.text(format_args!(
                                        "{} 份文档 · {}",
                                        st.active_docs,
                                        format_bytes_human(st.size_bytes)
                                    ))
                                    .text_sm()
                                    .muted();
                                });

                                if !is_main {
                                    if let Some((dyn_idx, _)) = installed_info {
                                        if ui.button("打开").primary().small().clicked() {
                                            act.open_dynamic = Some(dyn_idx);
                                        }
                                    } else if ui
                                        .button("获取")
                                        .icon(IconName::Download)
                                        .primary()
                                        .small()
                                        .clicked()
                                    {
                                        act.open_store_plugin = Some(st.namespace.clone());
                                    }

                                    let ext_btn = ui
                                        .button("")
                                        .icon(IconName::ExternalLink)
                                        .icon_only()
                                        .ghost()
                                        .small()
                                        .tooltip("在资源管理器中定位数据文件")
                                        .response();
                                    if ext_btn.hovered() {
                                        ui.set_cursor(CursorIcon::Pointer);
                                    }
                                    if ext_btn.clicked() {
                                        let p = db::namespace_file_path(&st.namespace);
                                        let _ = win_util::reveal_in_explorer(&p.to_string_lossy());
                                    }
                                }

                                let list_btn = ui
                                    .button("")
                                    .icon(IconName::List)
                                    .icon_only()
                                    .ghost()
                                    .small()
                                    .tooltip(if is_expanded {
                                        "收起文档详情"
                                    } else {
                                        "查看该空间下的文档列表"
                                    })
                                    .response();
                                if list_btn.hovered() {
                                    ui.set_cursor(CursorIcon::Pointer);
                                }
                                if list_btn.clicked() {
                                    toggle_expand_ns = Some(st.namespace.clone());
                                }
                            });

                        // Expanded inline document inspector
                        if is_expanded {
                            ui.separator();
                            ui.column().w_fill().px(14).py(10).gap(6).children(|ui| {
                                if self.expanded_docs_cache.is_empty() {
                                    ui.text("该命名空间暂无有效文档").text_sm().muted();
                                } else {
                                    for doc in &self.expanded_docs_cache {
                                        let preview = doc.data.to_string();
                                        let short_preview: String = preview.chars().take(72).collect();
                                        ui.row()
                                            .w_fill()
                                            .px(10)
                                            .py(6)
                                            .gap(8)
                                            .rounded_md()
                                            .bg(t.background)
                                            .items_center()
                                            .children(|ui| {
                                                ui.column().w_fill().gap(1).children(|ui| {
                                                    ui.text(&doc.id).text_sm().font_medium();
                                                    ui.text(&short_preview)
                                                        .text_sm()
                                                        .muted()
                                                        .truncate();
                                                });
                                                if ui
                                                    .button("")
                                                    .icon(IconName::Copy)
                                                    .icon_only()
                                                    .ghost()
                                                    .small()
                                                    .tooltip("复制文档 JSON")
                                                    .clicked()
                                                {
                                                    let pretty =
                                                        serde_json::to_string_pretty(&doc.data)
                                                            .unwrap_or(preview.clone());
                                                    ui.copy_text(&pretty);
                                                    act.copied_text = true;
                                                    act.toast =
                                                        Some(format!("已复制文档 {}", doc.id));
                                                }
                                                if !is_main
                                                    && ui
                                                        .button("")
                                                        .icon(IconName::Trash)
                                                        .icon_only()
                                                        .ghost()
                                                        .small()
                                                        .tooltip("删除该文档")
                                                        .clicked()
                                                {
                                                    delete_doc_req = Some((
                                                        st.namespace.clone(),
                                                        doc.id.clone(),
                                                    ));
                                                }
                                            });
                                    }
                                }
                            });
                        }
                    });
            }
        });

        if let Some(ns) = toggle_expand_ns {
            if self.expanded_data_ns.as_deref() == Some(ns.as_str()) {
                self.expanded_data_ns = None;
                self.expanded_docs_cache.clear();
            } else {
                self.expanded_docs_cache = PluginDb::new(&ns).all_docs(None);
                self.expanded_data_ns = Some(ns);
            }
        }
        if let Some((ns, doc_id)) = delete_doc_req {
            let res = PluginDb::new(&ns).remove(&doc_id);
            if res.ok {
                self.stats_dirty = true;
                self.expanded_docs_cache = PluginDb::new(&ns).all_docs(None);
                act.toast = Some(format!("已删除文档 {doc_id}"));
            }
        }
    }

    fn render_cloud_backup_panel(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut AppSettings,
        waker: Option<Waker>,
        act: &mut SettingsActions,
    ) {
        let t = ui.theme();
        ui.column()
            .w_fill()
            .p(14)
            .gap(10)
            .rounded_lg()
            .bg(t.surface)
            .border(1.0, t.border)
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
                        self.trigger_cloud_sync(settings, waker.clone());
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

                ui.separator();

                ui.row().w_fill().items_center().gap(8).children(|ui| {
                    ui.text("本地备份:").text_sm().muted().w(76);
                    ui.text_input(&mut self.backup_path).small().w_fill();
                    if ui.button("打开目录").ghost().small().clicked() {
                        let _ = win_util::shell_open(&launcher_core::data_dir().to_string_lossy());
                    }
                    if ui.button("导出").outline().small().clicked() {
                        let p = PathBuf::from(self.backup_path.trim());
                        match db::export_backup_to_file(&p, &settings.cloud_sync.device_id) {
                            Ok(n) => {
                                act.toast = Some(format!("已导出 {n} 条插件文档到备份文件"));
                            }
                            Err(e) => act.toast = Some(e),
                        }
                    }
                    if ui.button("导入合并").primary().small().clicked() {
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
            });
    }

    fn render_appearance(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut AppSettings,
        avatar: &Bitmap,
        act: &mut SettingsActions,
    ) {
        let t = ui.theme();
        ui.text("外观与流畅度").font_semibold();
        ui.text("定制个人头像、深浅外观、主题强调色与呼出动画体验")
            .text_sm()
            .muted();

        let mut pick_avatar = false;
        let mut reset_avatar = false;
        let has_custom_avatar = !settings.user_avatar.trim().is_empty();

        ui.column()
            .w_fill()
            .p(14)
            .gap(12)
            .rounded_lg()
            .bg(t.surface)
            .border(1.0, t.border)
            .children(|ui| {
                // Custom User Avatar row
                ui.row().w_fill().items_center().gap(10).children(|ui| {
                    let (_, av_resp) = ui
                        .row()
                        .size(38, 38)
                        .rounded_full()
                        .items_center()
                        .justify_center()
                        .border(1.5, t.accent.alpha(0.45))
                        .hover(|s| s.border(1.5, t.accent))
                        .children_with_response(|ui| {
                            ui.image(avatar).size(34, 34);
                        });
                    ui.tooltip(&av_resp, "点击更换个人头像");
                    if av_resp.hovered() {
                        ui.set_cursor(CursorIcon::Pointer);
                    }
                    if av_resp.clicked() && !self.avatar_importing {
                        pick_avatar = true;
                    }

                    ui.column().w_fill().gap(2).children(|ui| {
                        ui.text("个人头像").font_medium();
                        ui.text("显示在主搜索框右上角与插件市场个人中心，点击即可更换")
                            .text_sm()
                            .muted();
                    });

                    ui.row().gap(6).items_center().children(|ui| {
                        if ui
                            .button(if self.avatar_importing {
                                "处理中…"
                            } else {
                                "更换头像"
                            })
                            .outline()
                            .small()
                            .clicked()
                            && !self.avatar_importing
                        {
                            pick_avatar = true;
                        }
                        if has_custom_avatar
                            && ui.button("恢复默认").ghost().small().clicked()
                            && !self.avatar_importing
                        {
                            reset_avatar = true;
                        }
                    });
                });

                ui.separator();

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
                                ui.row()
                                    .size(12, 12)
                                    .rounded_full()
                                    .bg(swatch)
                                    .children(|_| {});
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
                        ui.text("呼出过渡模式").font_medium();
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
                        ui.text("默认 9 列网格，可按屏幕宽度与喜好调宽或紧凑")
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

        if pick_avatar {
            ui.show_file_dialog(
                "user_avatar_pick",
                FileDialog::open_file()
                    .title("选择个人头像图片")
                    .filter("图片文件", &["png", "jpg", "jpeg", "bmp", "gif", "webp"]),
            );
        }
        if reset_avatar {
            icon_util::clear_user_avatar_file();
            settings.user_avatar.clear();
            let _ = settings.save();
            act.avatar_reset = true;
            act.toast = Some("已恢复默认头像".to_string());
        }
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
        if let Some([folder]) = ui.file_dialog_result("scan_dir_pick") {
            let dir = folder.to_string_lossy().into_owned();
            if !settings
                .custom_scan_dirs
                .iter()
                .any(|d| d.eq_ignore_ascii_case(&dir))
            {
                settings.custom_scan_dirs.push(dir);
                let _ = settings.save();
                act.dirs_changed = true;
                act.toast = Some("已添加自定义扫描目录并开始重新索引".to_string());
            }
        }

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
            .border(1.0, t.border)
            .children(|ui| {
                ui.column().w_fill().gap(2).children(|ui| {
                    ui.text(format_args!("当前已索引 {app_count} 个本地与系统应用"))
                        .font_semibold();
                    ui.text("包含开始菜单、自定义本地启动、Windows 系统工具及 UWP 商店应用")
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
            .border(1.0, t.border)
            .children(|ui| {
                ui.row().w_fill().items_center().children(|ui| {
                    ui.text("自定义扫描目录（绿色软件 / 工具目录）").font_medium();
                    ui.spacer();
                    if ui
                        .button("选择文件夹")
                        .icon(IconName::FolderOpen)
                        .outline()
                        .small()
                        .clicked()
                    {
                        ui.show_file_dialog(
                            "scan_dir_pick",
                            FileDialog::open_folder().title("选择要索引的软件目录"),
                        );
                    }
                });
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
                        } else if !settings
                            .custom_scan_dirs
                            .iter()
                            .any(|d| d.eq_ignore_ascii_case(&dir))
                        {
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
                .border(1.0, t.border)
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
            let bmp = icon_util::get_plugin_bitmap_for(
                &dp.manifest.id,
                Some(&dp.dir),
                Some(&dp.manifest.icon),
            );
            let mut enabled = !settings.is_plugin_disabled(&dp.manifest.id);
            let prev = enabled;

            ui.row()
                .w_fill()
                .p(12)
                .gap(12)
                .items_center()
                .rounded_lg()
                .bg(t.surface)
                .border(1.0, t.border)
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
                    if ui.button("详情").ghost().small().clicked() {
                        act.open_store_plugin = Some(dp.manifest.id.clone());
                    }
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

    fn render_about(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut AppSettings,
        logo: &Bitmap,
        mirror_prefix: &str,
        waker: Option<Waker>,
        act: &mut SettingsActions,
    ) {
        let t = ui.theme();

        // Auto-check for host updates when visiting About (with 5-minute cooldown, matching Plugin Market)
        if settings.auto_check_update
            && !self.update_checking
            && !self.update_downloading
            && self
                .last_update_check_at
                .is_none_or(|ts| ts.elapsed() >= Duration::from_secs(5 * 60))
        {
            self.trigger_update_check_ex(true, waker.clone());
        }

        ui.text("关于 RTools").font_semibold();

        ui.column()
            .w_fill()
            .p(16)
            .gap(10)
            .rounded_lg()
            .bg(t.surface)
            .border(1.0, t.border)
            .children(|ui| {
                ui.row().w_fill().items_center().gap(10).children(|ui| {
                    ui.image(logo).size(30, 30);
                    ui.text("RTools 效率启动器").font_semibold();
                    ui.badge(concat!("v", env!("CARGO_PKG_VERSION"))).primary();
                    ui.badge("纯 Rust + CPUI · 0 显存");
                    ui.spacer();
                    if ui.button("访问 GitHub 仓库").outline().small().clicked() {
                        let _ = win_util::shell_open("https://github.com/kevinh458/rtools");
                        act.toast = Some("已在浏览器打开 GitHub 仓库".to_string());
                    }
                });
                ui.text("无 Electron / 无 WebView，原生 Win32 + CPU 渲染极速桌面启动器，内置本地启动、桌面悬浮球、超级面板与云同步文档数据库。")
                    .text_sm()
                    .muted();
            });

        // Software update card
        let mut do_check = false;
        let mut do_download: Option<(String, String, Option<String>, bool)> = None;
        let mut open_url: Option<String> = None;

        ui.column()
            .w_fill()
            .p(16)
            .gap(10)
            .rounded_lg()
            .bg(t.surface)
            .border(1.0, t.border)
            .children(|ui| {
                ui.row().w_fill().items_center().gap(8).children(|ui| {
                    ui.text("软件更新").font_semibold();
                    if let Some(ref rel) = self.latest_release {
                        if rel.has_update {
                            if rel.prefers_hot_update(env!("CARGO_PKG_VERSION")) {
                                ui.badge(format_args!("热更新 v{}", rel.version)).primary();
                            } else {
                                ui.badge(format_args!("大版本 v{}", rel.version)).primary();
                            }
                        } else {
                            ui.badge("已是最新");
                        }
                    }
                    if let Some(ref lbl) = self.last_update_check_label {
                        ui.text(format_args!("上次检测 {lbl}")).text_sm().muted();
                    }
                    ui.spacer();
                    let btn_label = if self.update_checking {
                        "检查中…"
                    } else {
                        "立即检查"
                    };
                    if ui.button(btn_label).outline().small().clicked()
                        && !self.update_checking
                        && !self.update_downloading
                    {
                        do_check = true;
                    }
                });

                ui.text(&self.update_status).text_sm().muted();

                ui.separator();

                ui.row().w_fill().items_center().gap(10).children(|ui| {
                    ui.column().w_fill().gap(2).children(|ui| {
                        ui.text("自动检测软件更新").font_medium();
                        ui.text("启动后及后台每 30 分钟自动检测 RTools 新版本（与插件自动更新同步）")
                            .text_sm()
                            .muted();
                    });
                    let prev = settings.auto_check_update;
                    ui.switch(&mut settings.auto_check_update, "");
                    if settings.auto_check_update != prev {
                        let _ = settings.save();
                        if settings.auto_check_update {
                            do_check = true;
                            act.toast = Some("已开启软件自动检测更新".to_string());
                        } else {
                            act.toast = Some("已关闭软件自动检测更新".to_string());
                        }
                    }
                });

                if self.update_downloading
                    && let Some(ref prog) = self.update_progress
                {
                    ui.column().w_fill().gap(4).children(|ui| {
                        ui.progress(prog.fraction()).w_fill();
                        ui.row().w_fill().items_center().children(|ui| {
                            let detail = if let Some(total) = prog.total {
                                format!(
                                    "{} / {}",
                                    format_bytes_human(prog.downloaded),
                                    format_bytes_human(total)
                                )
                            } else {
                                format!("已下载 {}", format_bytes_human(prog.downloaded))
                            };
                            ui.text(detail).text_sm().muted();
                            ui.spacer();
                            if let Some(pct) = prog.percent_u8() {
                                ui.text(format_args!("{pct}%"))
                                    .text_sm()
                                    .font_semibold()
                                    .text_color(t.accent);
                            }
                        });
                    });
                }

                if let Some(ref rel) = self.latest_release
                    && rel.has_update
                {
                    let hot_preferred = rel.prefers_hot_update(env!("CARGO_PKG_VERSION"));
                    if !rel.notes.is_empty() {
                        let preview: String = rel.notes.lines().take(6).collect::<Vec<_>>().join("\n");
                        ui.column()
                            .w_fill()
                            .p(10)
                            .rounded_md()
                            .bg(t.background)
                            .border(1.0, t.border)
                            .children(|ui| {
                                ui.text(format_args!("更新内容 ({})", rel.name))
                                    .text_sm()
                                    .font_medium();
                                ui.text(preview).text_sm().muted();
                            });
                    }
                    ui.row().w_fill().gap(8).items_center().children(|ui| {
                        if hot_preferred
                            && let Some(ref portable_url) = rel.portable_url
                        {
                            let dl_label = if self.update_downloading {
                                "正在下载热更新…".to_string()
                            } else {
                                format!("立即更新并重启 v{}", rel.version)
                            };
                            if ui.button(dl_label).primary().small().clicked()
                                && !self.update_downloading
                            {
                                let fname = format!("RTools-v{}-windows-x64-portable.zip", rel.version);
                                do_download = Some((
                                    portable_url.clone(),
                                    fname,
                                    rel.portable_sha256.clone(),
                                    true,
                                ));
                            }
                            if let Some(ref setup_url) = rel.setup_url
                                && ui.button("下载安装包").outline().small().clicked()
                                && !self.update_downloading
                            {
                                let fname = format!("RTools-v{}-windows-x64-setup.exe", rel.version);
                                do_download = Some((
                                    setup_url.clone(),
                                    fname,
                                    rel.setup_sha256.clone(),
                                    false,
                                ));
                            }
                        } else if let Some(ref setup_url) = rel.setup_url {
                            let dl_label = if self.update_downloading {
                                "正在下载安装包…".to_string()
                            } else if store::is_major_upgrade(env!("CARGO_PKG_VERSION"), &rel.version) {
                                format!("下载大版本安装包 v{}", rel.version)
                            } else {
                                format!("下载并安装 v{}", rel.version)
                            };
                            if ui.button(dl_label).primary().small().clicked()
                                && !self.update_downloading
                            {
                                let fname = format!("RTools-v{}-windows-x64-setup.exe", rel.version);
                                do_download = Some((
                                    setup_url.clone(),
                                    fname,
                                    rel.setup_sha256.clone(),
                                    false,
                                ));
                            }
                        }
                        if ui.button("打开下载页面").ghost().small().clicked() {
                            open_url = Some(rel.html_url.clone());
                        }
                    });
                    if hot_preferred {
                        ui.text("常规小版本支持极速无缝热更新：下载后自动替换并重启，无需运行安装向导")
                            .text_sm()
                            .muted();
                    }
                }
            });

        if do_check {
            self.trigger_update_check(waker.clone());
        }
        if let Some((url, fname, sha256, hot_update)) = do_download {
            self.trigger_download_update(
                url,
                fname,
                mirror_prefix.to_string(),
                sha256,
                hot_update,
                waker,
            );
        }
        if let Some(url) = open_url {
            let _ = win_util::shell_open(&url);
            act.toast = Some("已在浏览器打开 Release 下载页面".to_string());
        }

        ui.column()
            .w_fill()
            .p(16)
            .gap(8)
            .rounded_lg()
            .bg(t.surface)
            .border(1.0, t.border)
            .children(|ui| {
                ui.text("常用快捷键一览").font_semibold();
                let keys = [
                    ("Alt + Space", "全局呼出 / 隐藏 RTools 主搜索框（可在设置修改）"),
                    ("鼠标中键 / 长按右键", "全局呼出超级面板（可在设置开启并自定义响应毫秒）"),
                    ("↑ / ↓ / ← / →", "在搜索结果网格中 2D 导航切换选中项"),
                    ("Enter", "打开当前高亮的应用、本地启动项或插件"),
                    ("Ctrl + ,", "快速打开 RTools 偏好设置中心"),
                    ("Esc", "退出插件 / 清空输入 / 隐藏主窗口或超级面板"),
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

fn format_bytes_human(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.2}MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1}KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes}B")
    }
}

fn friendly_plugin_name(ns: &str) -> String {
    match ns {
        "rtools-core" => "主程序".to_string(),
        "remote-desktop" => "远程桌面管理 (RemoteLI)".to_string(),
        "json-editor" => "JSON 编辑器".to_string(),
        "screen-recorder" => "录屏助手".to_string(),
        "hosts-switcher" => "Hosts 切换".to_string(),
        "kill-process" => "关闭进程".to_string(),
        "pulse-search" => "Pulse 全盘搜索".to_string(),
        "demo-uuid-gen" => "UUID 生成器".to_string(),
        other => other.to_string(),
    }
}

fn wallpaper_display_label(wp: &str) -> String {
    match wp.trim() {
        "" => "无壁纸".to_string(),
        "preset:midnight" => "深邃午夜".to_string(),
        "preset:aurora" => "极光靛蓝".to_string(),
        "preset:carbon" => "碳黑质感".to_string(),
        path => std::path::Path::new(path)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("自定义图片")
            .to_string(),
    }
}

fn next_wallpaper_preset(cur: &str) -> &'static str {
    match cur.trim() {
        "" => "preset:midnight",
        "preset:midnight" => "preset:aurora",
        "preset:aurora" => "preset:carbon",
        _ => "",
    }
}

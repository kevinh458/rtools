use cpui::{Align, Bitmap, Color, CursorIcon, IconName, Ui};
use launcher_core::icon_util;
use launcher_core::plugin::{ContentMatcher, InstalledDynamicPlugin};
use launcher_core::settings::AppSettings;
use launcher_core::store::{
    self, DownloadProgress, RemotePluginEntry, RemoteRegistry, StoreSettings,
};
use launcher_core::win_util;
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DetailTab {
    #[default]
    Features,
    Matchers,
}

#[derive(Default)]
pub struct StoreUiActions {
    pub fetch_registry: bool,
    pub save_store_settings: bool,
    pub reload_installed: bool,
    pub install_entry: Option<RemotePluginEntry>,
    pub uninstall_id: Option<String>,
    pub batch_install: Vec<RemotePluginEntry>,
    pub batch_update: Vec<RemotePluginEntry>,
    pub open_dynamic: Option<(usize, String)>,
    pub open_settings: bool,
    pub open_my_data: bool,
    pub settings_changed: bool,
    pub toast: Option<String>,
}

pub struct StoreUiState {
    pub search_query: String,
    pub selected_plugin_id: Option<String>,
    pub detail_tab: DetailTab,
    pub show_plugin_gear_menu: bool,
    pub show_source_config: bool,
    pub selected_source_filter: Option<String>,
    pub new_source_name: String,
    pub new_source_url: String,
    pub featured_offset: usize,
}

impl Default for StoreUiState {
    fn default() -> Self {
        Self::new()
    }
}

impl StoreUiState {
    pub fn new() -> Self {
        Self {
            search_query: String::new(),
            selected_plugin_id: None,
            detail_tab: DetailTab::Features,
            show_plugin_gear_menu: false,
            show_source_config: false,
            selected_source_filter: None,
            new_source_name: String::new(),
            new_source_url: String::new(),
            featured_offset: 0,
        }
    }

    pub fn select_plugin(&mut self, plugin_id: impl Into<String>) {
        self.selected_plugin_id = Some(plugin_id.into());
        self.detail_tab = DetailTab::Features;
        self.show_plugin_gear_menu = false;
    }

    #[allow(clippy::too_many_arguments)]
    pub fn render(
        &mut self,
        ui: &mut Ui<'_>,
        settings: &mut AppSettings,
        avatar: &Bitmap,
        has_app_update: bool,
        dynamic_plugins: &[InstalledDynamicPlugin],
        remote_registry: Option<&RemoteRegistry>,
        store_settings: &mut StoreSettings,
        store_loading: bool,
        store_status: &str,
        store_progress: Option<&DownloadProgress>,
    ) -> StoreUiActions {
        let mut act = StoreUiActions::default();
        let t = ui.theme();

        let installed_map: HashMap<String, (usize, &InstalledDynamicPlugin)> = dynamic_plugins
            .iter()
            .enumerate()
            .map(|(i, dp)| (dp.manifest.id.clone(), (i, dp)))
            .collect();
        let remote_map: HashMap<String, &RemotePluginEntry> = remote_registry
            .map(|r| r.plugins.iter().map(|p| (p.id.clone(), p)).collect())
            .unwrap_or_default();

        let updatable_entries: Vec<RemotePluginEntry> = remote_registry
            .map(|r| {
                r.plugins
                    .iter()
                    .filter(|e| {
                        installed_map.get(&e.id).is_some_and(|(_, dp)| {
                            store::is_newer_version(&dp.manifest.version, &e.version)
                        })
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();

        let installable_entries: Vec<RemotePluginEntry> = remote_registry
            .map(|r| {
                r.plugins
                    .iter()
                    .filter(|e| !installed_map.contains_key(&e.id))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();

        ui.row().fill().children(|ui| {
            // ---------------------------------------------------------------
            // Left Sidebar: 已安装插件应用 (N) + 底部个人中心与设置 (图6/7/8/9)
            // ---------------------------------------------------------------
            ui.column()
                .w(214)
                .h_fill()
                .bg(t.surface)
                .children(|ui| {
                    // Header: 已安装插件应用 (N)   [...]
                    ui.row()
                        .w_fill()
                        .px(12)
                        .pt(12)
                        .pb(8)
                        .gap(6)
                        .items_center()
                        .children(|ui| {
                            ui.text(format_args!(
                                "已安装 ({})",
                                dynamic_plugins.len()
                            ))
                            .text_sm()
                            .font_semibold()
                            .muted();
                            if !updatable_entries.is_empty() {
                                ui.badge(format_args!("{} 可更", updatable_entries.len()))
                                    .primary();
                            }
                            ui.spacer();
                            let more_resp = ui
                                .button("")
                                .icon(IconName::More)
                                .icon_only()
                                .ghost()
                                .small()
                                .tooltip("更多操作与插件源管理")
                                .response();
                            if more_resp.hovered() {
                                ui.set_cursor(CursorIcon::Pointer);
                            }
                            ui.dropdown_menu(&more_resp)
                                .align(Align::End)
                                .children(|ui| {
                                    if ui
                                        .menu_item("检查全部仓库更新")
                                        .icon(IconName::Refresh)
                                        .clicked()
                                        && !store_loading
                                    {
                                        act.fetch_registry = true;
                                    }
                                    if ui
                                        .menu_item(format!(
                                            "管理插件仓库源 ({})",
                                            store_settings.enabled_sources().len()
                                        ))
                                        .icon(IconName::Settings)
                                        .clicked()
                                    {
                                        self.show_source_config = !self.show_source_config;
                                        self.selected_plugin_id = None;
                                    }
                                    ui.menu_separator();
                                    if ui
                                        .menu_item("刷新本地已装插件")
                                        .icon(IconName::Package)
                                        .clicked()
                                    {
                                        act.reload_installed = true;
                                    }
                                    if ui
                                        .menu_item("打开插件安装目录")
                                        .icon(IconName::FolderOpen)
                                        .clicked()
                                    {
                                        let _ = win_util::shell_open(
                                            &launcher_core::plugins_dir().to_string_lossy(),
                                        );
                                    }
                                    if !updatable_entries.is_empty() {
                                        ui.menu_separator();
                                        if ui
                                            .menu_item(format!(
                                                "一键更新全部 ({})",
                                                updatable_entries.len()
                                            ))
                                            .icon(IconName::Download)
                                            .clicked()
                                            && !store_loading
                                        {
                                            act.batch_update = updatable_entries.clone();
                                        }
                                    }
                                });
                        });

                    // Installed plugins vertical list (each with bespoke icon!)
                    ui.scroll().fill().children(|ui| {
                        ui.column().w_fill().px(8).py(2).gap(2).children(|ui| {
                            if dynamic_plugins.is_empty() {
                                ui.column()
                                    .w_fill()
                                    .p(14)
                                    .gap(4)
                                    .items_center()
                                    .children(|ui| {
                                        ui.text("暂未安装插件").text_sm().muted();
                                        ui.text("可在右侧市场一键下载")
                                            .text_sm()
                                            .muted();
                                    });
                            } else {
                                for dp in dynamic_plugins {
                                    let is_sel = self.selected_plugin_id.as_deref()
                                        == Some(dp.manifest.id.as_str());
                                    let has_update = remote_map
                                        .get(&dp.manifest.id)
                                        .is_some_and(|re| {
                                            store::is_newer_version(
                                                &dp.manifest.version,
                                                &re.version,
                                            )
                                        });
                                    let disabled = settings.is_plugin_disabled(&dp.manifest.id);
                                    let bmp = icon_util::get_plugin_bitmap_for(
                                        &dp.manifest.id,
                                        Some(&dp.dir),
                                        Some(&dp.manifest.icon),
                                    );

                                    let row_bg = if is_sel {
                                        if t.is_dark() {
                                            Color::hex(0x42424a)
                                        } else {
                                            t.accent.alpha(0.14)
                                        }
                                    } else {
                                        Color::hex(0x000000).alpha(0.0)
                                    };
                                    let mut row = ui
                                        .row()
                                        .w_fill()
                                        .px(8)
                                        .py(7)
                                        .gap(9)
                                        .rounded_md()
                                        .items_center();
                                    if is_sel {
                                        row = row.bg(row_bg);
                                    } else {
                                        row = row.hover(|s| s.bg(t.muted.alpha(0.75)));
                                    }

                                    let (_, resp) = row.children_with_response(|ui| {
                                        ui.image(&bmp).size(24, 24);
                                        ui.text(&dp.manifest.name)
                                            .text_sm()
                                            .font_medium()
                                            .text_color(if disabled {
                                                t.muted_foreground
                                            } else {
                                                t.foreground
                                            })
                                            .w_fill()
                                            .truncate();
                                        if has_update {
                                            ui.icon(IconName::Download)
                                                .size(13)
                                                .text_color(t.accent)
                                                .tooltip("有新版本可更新");
                                        } else if settings.plugin_config(&dp.manifest.id).auto_start_with_app {
                                            ui.icon(IconName::Cpu)
                                                .size(13)
                                                .text_color(Color::hex(0xf472b6))
                                                .tooltip("跟随主程序自启");
                                        }
                                    });
                                    if resp.hovered() {
                                        ui.set_cursor(CursorIcon::Pointer);
                                    }
                                    if resp.clicked() {
                                        if is_sel {
                                            self.selected_plugin_id = None;
                                        } else {
                                            self.select_plugin(dp.manifest.id.clone());
                                        }
                                    }
                                }
                            }
                        });
                    });

                    ui.separator();

                    // Bottom bar: Custom Circular Avatar + 个人中心  [⚙] (matching uTools layout)
                    ui.row()
                        .w_fill()
                        .px(10)
                        .py(9)
                        .gap(8)
                        .items_center()
                        .children(|ui| {
                            let (_, prof_resp) = ui
                                .row()
                                .w_fill()
                                .gap(8)
                                .px(4)
                                .py(3)
                                .rounded_md()
                                .items_center()
                                .hover(|s| s.bg(t.muted.alpha(0.7)))
                                .children_with_response(|ui| {
                                    ui.image(avatar).size(26, 26);
                                    ui.text("个人中心").text_sm().font_medium();
                                    if has_app_update {
                                        ui.badge("新版").primary();
                                    }
                                });
                            if prof_resp.hovered() {
                                ui.set_cursor(CursorIcon::Pointer);
                            }
                            if prof_resp.clicked() {
                                act.open_my_data = true;
                            }

                            let gear_resp = ui
                                .button("")
                                .icon(IconName::Settings)
                                .icon_only()
                                .ghost()
                                .small()
                                .tooltip(if has_app_update {
                                    "打开偏好设置（发现主程序新版本）"
                                } else {
                                    "打开偏好设置"
                                })
                                .response();
                            if gear_resp.hovered() {
                                ui.set_cursor(CursorIcon::Pointer);
                            }
                            if gear_resp.clicked() {
                                act.open_settings = true;
                            }
                        });
                });

            ui.vertical_separator();

            // ---------------------------------------------------------------
            // Right Main Panel: Either Plugin Detail (图7/8/9) OR Market Home (图6)
            // ---------------------------------------------------------------
            if let Some(sel_id) = self.selected_plugin_id.clone() {
                self.render_plugin_detail(
                    ui,
                    &sel_id,
                    settings,
                    &installed_map,
                    &remote_map,
                    store_loading,
                    store_status,
                    store_progress,
                    &mut act,
                );
            } else {
                self.render_market_home(
                    ui,
                    &installed_map,
                    remote_registry,
                    store_settings,
                    store_loading,
                    store_status,
                    store_progress,
                    &installable_entries,
                    &updatable_entries,
                    &mut act,
                );
            }
        });

        act
    }

    #[allow(clippy::too_many_arguments)]
    fn render_market_home(
        &mut self,
        ui: &mut Ui<'_>,
        installed_map: &HashMap<String, (usize, &InstalledDynamicPlugin)>,
        remote_registry: Option<&RemoteRegistry>,
        store_settings: &mut StoreSettings,
        store_loading: bool,
        store_status: &str,
        store_progress: Option<&DownloadProgress>,
        installable_entries: &[RemotePluginEntry],
        updatable_entries: &[RemotePluginEntry],
        act: &mut StoreUiActions,
    ) {
        let t = ui.theme();
        let q = self.search_query.trim().to_ascii_lowercase();
        let enabled_repo_count = store_settings.enabled_sources().len();
        let show_source_badges = store_settings.sources.len() > 1;

        ui.scroll().fill().children(|ui| {
            ui.column().w_fill().p(16).gap(14).children(|ui| {
                // Multi-Repository Source Config Drawer
                if self.show_source_config {
                    self.render_source_config_drawer(
                        ui,
                        store_settings,
                        remote_registry,
                        store_loading,
                        store_status,
                        act,
                    );
                }

                // Active download progress banner (single or batch plugin install/update)
                if let Some(prog) = store_progress {
                    render_download_progress_card(ui, prog);
                }

                // Sleek Hero Promo Banner with icon-triggered secondary dropdown menu
                if q.is_empty() {
                    let banner_bg = if t.is_dark() {
                        Color::hex(0x1b2436)
                    } else {
                        Color::hex(0xf0f6ff)
                    };
                    let banner_border = if t.is_dark() {
                        t.accent.alpha(0.30)
                    } else {
                        t.accent.alpha(0.24)
                    };
                    ui.column()
                        .w_fill()
                        .px(18)
                        .py(15)
                        .gap(6)
                        .rounded_lg()
                        .bg(banner_bg)
                        .border(1.0, banner_border)
                        .children(|ui| {
                            ui.row().w_fill().gap(8).items_center().children(|ui| {
                                ui.badge("RTools 原生生态").primary();
                                ui.badge("纯 Rust · 按需启动");
                                if enabled_repo_count > 1 {
                                    ui.badge(format_args!("{enabled_repo_count} 个插件源"));
                                }
                                ui.spacer();

                                if !updatable_entries.is_empty()
                                    && ui
                                        .button(if store_loading {
                                            "更新中…".to_string()
                                        } else {
                                            format!("更新全部 ({})", updatable_entries.len())
                                        })
                                        .icon(IconName::Download)
                                        .primary()
                                        .small()
                                        .clicked()
                                    && !store_loading
                                {
                                    act.batch_update = updatable_entries.to_vec();
                                }

                                let menu_trigger = ui
                                    .button("")
                                    .icon(if store_loading {
                                        IconName::Refresh
                                    } else {
                                        IconName::More
                                    })
                                    .icon_only()
                                    .ghost()
                                    .small()
                                    .tooltip("插件市场操作与仓库源管理")
                                    .response();
                                if menu_trigger.hovered() {
                                    ui.set_cursor(CursorIcon::Pointer);
                                }
                                ui.dropdown_menu(&menu_trigger)
                                    .align(Align::End)
                                    .children(|ui| {
                                        if ui
                                            .menu_item(if store_loading {
                                                "正在刷新插件源…"
                                            } else {
                                                "检查全部仓库更新"
                                            })
                                            .icon(IconName::Refresh)
                                            .clicked()
                                            && !store_loading
                                        {
                                            act.fetch_registry = true;
                                        }
                                        if ui
                                            .menu_item(format!(
                                                "管理插件仓库源 ({enabled_repo_count})"
                                            ))
                                            .icon(IconName::Settings)
                                            .clicked()
                                        {
                                            self.show_source_config = !self.show_source_config;
                                        }
                                        ui.menu_separator();
                                        if !updatable_entries.is_empty()
                                            && ui
                                                .menu_item(format!(
                                                    "一键更新全部 ({})",
                                                    updatable_entries.len()
                                                ))
                                                .icon(IconName::Download)
                                                .clicked()
                                            && !store_loading
                                        {
                                            act.batch_update = updatable_entries.to_vec();
                                        }
                                        if !installable_entries.is_empty()
                                            && ui
                                                .menu_item(format!(
                                                    "一键安装全部 ({})",
                                                    installable_entries.len()
                                                ))
                                                .icon(IconName::Download)
                                                .clicked()
                                            && !store_loading
                                        {
                                            act.batch_install = installable_entries.to_vec();
                                        }
                                        if ui
                                            .menu_item("刷新本地已装插件")
                                            .icon(IconName::Package)
                                            .clicked()
                                        {
                                            act.reload_installed = true;
                                        }
                                        if ui
                                            .menu_item("打开插件安装目录")
                                            .icon(IconName::FolderOpen)
                                            .clicked()
                                        {
                                            let _ = win_util::shell_open(
                                                &launcher_core::plugins_dir().to_string_lossy(),
                                            );
                                        }
                                    });
                            });

                            ui.text("极速扩展你的效率工作台")
                                .font_semibold()
                                .text_color(t.foreground);
                            ui.text(
                                "支持官方与自定义多仓库聚合管理，独立进程按需启动，国内免代理直连下载与校验更新",
                            )
                            .text_sm()
                            .muted();
                        });
                }

                let Some(reg) = remote_registry else {
                    ui.column()
                        .w_fill()
                        .p(24)
                        .gap(8)
                        .items_center()
                        .rounded_lg()
                        .bg(t.surface)
                        .border(1.0, t.border)
                        .children(|ui| {
                            if store_loading {
                                ui.spinner();
                            }
                            ui.text(if store_loading {
                                "正在拉取远程插件应用市场…"
                            } else {
                                "未能加载远程插件列表"
                            })
                            .font_semibold();
                            ui.text(store_status).text_sm().muted();
                            if !store_loading
                                && ui
                                    .button("重新加载")
                                    .icon(IconName::Refresh)
                                    .primary()
                                    .small()
                                    .clicked()
                            {
                                act.fetch_registry = true;
                            }
                        });
                    return;
                };

                // Auto-reset stale source filter if the selected source was disabled/removed
                // or only <= 1 repository remains active.
                if reg.source_statuses.len() <= 1
                    || self.selected_source_filter.as_deref().is_some_and(|sid| {
                        !reg.source_statuses.iter().any(|st| st.source_id == sid)
                    })
                {
                    self.selected_source_filter = None;
                }

                // Multi-repo filter bar (shown whenever >= 2 repositories are active)
                if reg.source_statuses.len() > 1 {
                    ui.row().w_fill().gap(6).items_center().children(|ui| {
                        let all_active = self.selected_source_filter.is_none();
                        let all_btn = ui
                            .button(format!("全部仓库 ({})", reg.plugins.len()))
                            .small();
                        let all_resp = if all_active {
                            all_btn.primary().response()
                        } else {
                            all_btn.ghost().response()
                        };
                        if all_resp.clicked() {
                            self.selected_source_filter = None;
                        }
                        for st in &reg.source_statuses {
                            let is_active =
                                self.selected_source_filter.as_deref() == Some(st.source_id.as_str());
                            let label = if st.error.is_some() {
                                format!("{} (异常)", st.source_name)
                            } else {
                                format!("{} ({})", st.source_name, st.plugin_count)
                            };
                            let b = ui.button(label).small();
                            let r = if is_active {
                                b.primary().response()
                            } else {
                                b.ghost().response()
                            };
                            if r.clicked() {
                                self.selected_source_filter = Some(st.source_id.clone());
                            }
                        }
                    });
                }

                // Filter plugins by selected repository + top search bar
                let filtered: Vec<&RemotePluginEntry> = reg
                    .plugins
                    .iter()
                    .filter(|e| {
                        if let Some(ref sid) = self.selected_source_filter
                            && &e.source_id != sid
                        {
                            return false;
                        }
                        if q.is_empty() {
                            return true;
                        }
                        e.name.to_lowercase().contains(&q)
                            || e.id.to_lowercase().contains(&q)
                            || e.description.to_lowercase().contains(&q)
                            || e.badge.to_lowercase().contains(&q)
                            || e.source_name.to_lowercase().contains(&q)
                            || e.keywords.iter().any(|k| k.to_lowercase().contains(&q))
                    })
                    .collect();

                if filtered.is_empty() {
                    ui.column()
                        .w_fill()
                        .p(28)
                        .gap(6)
                        .items_center()
                        .rounded_lg()
                        .bg(t.surface)
                        .border(1.0, t.border)
                        .children(|ui| {
                            ui.text("没有找到匹配的插件应用").font_semibold();
                            ui.text("试试更换搜索关键词、切换仓库筛选或刷新插件源")
                                .text_sm()
                                .muted();
                        });
                    return;
                }

                if !q.is_empty() {
                    ui.text(format_args!("搜索结果 ({})", filtered.len()))
                        .font_semibold();
                    self.render_plugin_card_grid(
                        ui,
                        &filtered,
                        installed_map,
                        store_loading,
                        show_source_badges,
                        act,
                    );
                } else {
                    // Section 1: 精选 (with 换一批, 2-column grid, up to 6 items)
                    ui.row().w_fill().items_center().children(|ui| {
                        ui.text("精选").font_semibold();
                        ui.spacer();
                        if filtered.len() > 2
                            && ui
                                .button("换一批")
                                .icon(IconName::Refresh)
                                .ghost()
                                .small()
                                .clicked()
                        {
                            self.featured_offset = (self.featured_offset + 2) % filtered.len();
                        }
                    });

                    let feat_count = filtered.len().min(6);
                    let featured_slice: Vec<&RemotePluginEntry> = (0..feat_count)
                        .map(|i| filtered[(self.featured_offset + i) % filtered.len()])
                        .collect();
                    self.render_plugin_card_grid(
                        ui,
                        &featured_slice,
                        installed_map,
                        store_loading,
                        show_source_badges,
                        act,
                    );

                    // Section 2: 必备插件应用 (All available plugins in 2-column grid)
                    ui.row().w_fill().items_center().children(|ui| {
                        ui.text(format_args!("全部插件应用 ({})", filtered.len()))
                            .font_semibold();
                        ui.spacer();
                        ui.text(store_status).text_sm().muted().truncate();
                    });
                    self.render_plugin_card_grid(
                        ui,
                        &filtered,
                        installed_map,
                        store_loading,
                        show_source_badges,
                        act,
                    );
                }
            });
        });
    }

    fn render_source_config_drawer(
        &mut self,
        ui: &mut Ui<'_>,
        store_settings: &mut StoreSettings,
        remote_registry: Option<&RemoteRegistry>,
        store_loading: bool,
        store_status: &str,
        act: &mut StoreUiActions,
    ) {
        let t = ui.theme();
        let status_map: HashMap<&str, &store::RepoFetchStatus> = remote_registry
            .map(|r| {
                r.source_statuses
                    .iter()
                    .map(|s| (s.source_id.as_str(), s))
                    .collect()
            })
            .unwrap_or_default();

        ui.column()
            .w_fill()
            .p(14)
            .gap(10)
            .rounded_lg()
            .bg(t.surface)
            .border(1.0, t.border)
            .children(|ui| {
                ui.row().w_fill().items_center().gap(8).children(|ui| {
                    ui.text("插件仓库源管理").font_semibold();
                    ui.badge(format_args!(
                        "{} / {} 已启用",
                        store_settings.enabled_sources().len(),
                        store_settings.sources.len()
                    ));
                    ui.spacer();
                    if ui
                        .button(if store_loading { "拉取中…" } else { "全部刷新" })
                        .icon(IconName::Refresh)
                        .primary()
                        .small()
                        .clicked()
                        && !store_loading
                    {
                        act.save_store_settings = true;
                        act.fetch_registry = true;
                    }
                    if ui.button("收起").ghost().small().clicked() {
                        self.show_source_config = false;
                    }
                });

                // Existing sources list
                let mut remove_id: Option<String> = None;
                let mut toggled_any = false;
                ui.column().w_fill().gap(6).children(|ui| {
                    for src in &mut store_settings.sources {
                        let prev_en = src.enabled;
                        let st = status_map.get(src.id.as_str()).copied();
                        ui.row()
                            .w_fill()
                            .px(10)
                            .py(8)
                            .gap(8)
                            .rounded_md()
                            .bg(t.background)
                            .border(1.0, t.border)
                            .items_center()
                            .children(|ui| {
                                ui.switch(&mut src.enabled, "");
                                ui.column().w_fill().gap(2).children(|ui| {
                                    ui.row().gap(6).items_center().children(|ui| {
                                        ui.text(&src.name).text_sm().font_medium();
                                        if src.builtin {
                                            ui.badge("官方").primary();
                                        } else {
                                            ui.badge("自定义");
                                        }
                                        if let Some(s) = st {
                                            if let Some(ref err) = s.error {
                                                ui.text("拉取失败")
                                                    .text_sm()
                                                    .text_color(t.danger)
                                                    .tooltip(err);
                                            } else {
                                                ui.text(format_args!("{} 个插件", s.plugin_count))
                                                    .text_sm()
                                                    .muted();
                                            }
                                        }
                                    });
                                    ui.text(&src.url).text_sm().muted().truncate();
                                });
                                if !src.builtin {
                                    let del = ui
                                        .button("")
                                        .icon(IconName::Trash)
                                        .icon_only()
                                        .ghost()
                                        .small()
                                        .tooltip("移除此自定义仓库")
                                        .response();
                                    if del.hovered() {
                                        ui.set_cursor(CursorIcon::Pointer);
                                    }
                                    if del.clicked() {
                                        remove_id = Some(src.id.clone());
                                    }
                                }
                            });
                        if src.enabled != prev_en {
                            toggled_any = true;
                        }
                    }
                });

                if let Some(rid) = remove_id {
                    if self.selected_source_filter.as_deref() == Some(rid.as_str()) {
                        self.selected_source_filter = None;
                    }
                    store_settings.remove_source(&rid);
                    act.save_store_settings = true;
                    act.fetch_registry = true;
                    act.toast = Some("已移除自定义插件仓库".to_string());
                } else if toggled_any {
                    let enabled = store_settings.enabled_sources();
                    if enabled.len() <= 1
                        || self
                            .selected_source_filter
                            .as_deref()
                            .is_some_and(|sid| !enabled.iter().any(|s| s.id == sid))
                    {
                        self.selected_source_filter = None;
                    }
                    act.save_store_settings = true;
                    act.fetch_registry = true;
                }

                ui.separator();

                // Add new custom repository row
                ui.text("添加自定义插件仓库").text_sm().font_medium();
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text_input(&mut self.new_source_name)
                        .placeholder("仓库名称（如 团队内部源）")
                        .small()
                        .w(150);
                    ui.text_input(&mut self.new_source_url)
                        .placeholder("registry.json 地址（HTTPS / GitHub Raw / 本地路径）")
                        .small()
                        .w_fill();
                    if ui
                        .button("添加仓库")
                        .icon(IconName::Plus)
                        .primary()
                        .small()
                        .clicked()
                    {
                        match store_settings
                            .add_custom_source(&self.new_source_name, &self.new_source_url)
                        {
                            Ok(()) => {
                                self.new_source_name.clear();
                                self.new_source_url.clear();
                                act.save_store_settings = true;
                                act.fetch_registry = true;
                                act.toast = Some("已添加自定义插件仓库并开始拉取".to_string());
                            }
                            Err(e) => {
                                act.toast = Some(e);
                            }
                        }
                    }
                });

                // Optional mirror prefix
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text("加速前缀:").text_sm().muted().w(58);
                    ui.text_input(&mut store_settings.mirror_prefix)
                        .placeholder("可选（留空直连，GitHub 超时自动镜像回退）")
                        .small()
                        .w_fill();
                    if ui.button("保存").outline().small().clicked() {
                        act.save_store_settings = true;
                    }
                });

                ui.text(store_status).text_sm().muted().truncate();
            });
    }

    /// Renders a 2-column card grid inside a clean rounded container.
    fn render_plugin_card_grid(
        &mut self,
        ui: &mut Ui<'_>,
        entries: &[&RemotePluginEntry],
        installed_map: &HashMap<String, (usize, &InstalledDynamicPlugin)>,
        store_loading: bool,
        show_source_badges: bool,
        act: &mut StoreUiActions,
    ) {
        let t = ui.theme();
        ui.column()
            .w_fill()
            .p(10)
            .gap(8)
            .rounded_lg()
            .bg(t.surface)
            .border(1.0, t.border)
            .children(|ui| {
                for pair in entries.chunks(2) {
                    ui.row().w_fill().gap(10).children(|ui| {
                        for &entry in pair {
                            let installed = installed_map.get(&entry.id).copied();
                            let has_update = installed.is_some_and(|(_, dp)| {
                                store::is_newer_version(&dp.manifest.version, &entry.version)
                            });
                            let bmp = if let Some((_, dp)) = installed {
                                icon_util::get_plugin_bitmap_for(
                                    &dp.manifest.id,
                                    Some(&dp.dir),
                                    Some(&dp.manifest.icon),
                                )
                            } else {
                                icon_util::get_plugin_bitmap(&entry.id)
                            };

                            let (_, card_resp) = ui
                                .row()
                                .w_fill()
                                .p(10)
                                .gap(10)
                                .rounded_md()
                                .items_center()
                                .hover(|s| s.bg(t.muted.alpha(0.65)))
                                .children_with_response(|ui| {
                                    ui.image(&bmp).size(42, 42);
                                    ui.column().w_fill().gap(3).children(|ui| {
                                        ui.row().gap(5).items_center().children(|ui| {
                                            ui.text(&entry.name)
                                                .font_semibold()
                                                .truncate();
                                            if has_update {
                                                ui.badge("新版").primary();
                                            }
                                            if show_source_badges && !entry.source_name.is_empty() {
                                                ui.badge(&entry.source_name);
                                            }
                                        });
                                        ui.text(&entry.description)
                                            .text_sm()
                                            .muted()
                                            .truncate();
                                    });

                                    // Right download / open / update icon button (matching Screenshot 6 blue down arrow)
                                    if let Some((dyn_idx, _)) = installed {
                                        if has_update {
                                            let r = ui
                                                .button("")
                                                .icon(IconName::DownloadLine)
                                                .icon_only()
                                                .primary()
                                                .small()
                                                .tooltip(if store_loading {
                                                    "正在处理其他任务，请稍候…".to_string()
                                                } else {
                                                    format!("更新到 v{}", entry.version)
                                                })
                                                .response();
                                            if r.hovered() {
                                                ui.set_cursor(CursorIcon::Pointer);
                                            }
                                            if r.clicked() && !store_loading {
                                                act.install_entry = Some(entry.clone());
                                            }
                                        } else {
                                            let r = ui
                                                .button("打开")
                                                .outline()
                                                .small()
                                                .tooltip("已安装，点击立即运行")
                                                .response();
                                            if r.hovered() {
                                                ui.set_cursor(CursorIcon::Pointer);
                                            }
                                            if r.clicked() {
                                                act.open_dynamic =
                                                    Some((dyn_idx, String::new()));
                                            }
                                        }
                                    } else {
                                        let r = ui
                                            .button("")
                                            .icon(IconName::DownloadLine)
                                            .icon_only()
                                            .ghost()
                                            .small()
                                            .tooltip(if store_loading {
                                                "正在处理其他任务，请稍候…".to_string()
                                            } else {
                                                format!(
                                                    "下载安装 v{} ({} KB)",
                                                    entry.version, entry.size_kb
                                                )
                                            })
                                            .response();
                                        if r.hovered() {
                                            ui.set_cursor(CursorIcon::Pointer);
                                        }
                                        if r.clicked() && !store_loading {
                                            act.install_entry = Some(entry.clone());
                                        }
                                    }
                                });

                            if card_resp.hovered() {
                                ui.set_cursor(CursorIcon::Pointer);
                            }
                            if card_resp.clicked() {
                                self.select_plugin(entry.id.clone());
                            }
                        }

                        // Keep odd last row aligned to 2 columns
                        if pair.len() == 1 {
                            ui.row().w_fill().children(|_| {});
                        }
                    });
                }
            });
    }

    // -----------------------------------------------------------------------
    // Plugin Detail View (图7/8/9: 顶栏操作 + 齿轮设置面板 + 功能/匹配 Segmented Tabs)
    // -----------------------------------------------------------------------
    #[allow(clippy::too_many_arguments)]
    fn render_plugin_detail(
        &mut self,
        ui: &mut Ui<'_>,
        plugin_id: &str,
        settings: &mut AppSettings,
        installed_map: &HashMap<String, (usize, &InstalledDynamicPlugin)>,
        remote_map: &HashMap<String, &RemotePluginEntry>,
        store_loading: bool,
        store_status: &str,
        store_progress: Option<&DownloadProgress>,
        act: &mut StoreUiActions,
    ) {
        let t = ui.theme();
        let installed = installed_map.get(plugin_id).copied();
        let remote = remote_map.get(plugin_id).copied();

        if installed.is_none() && remote.is_none() {
            self.selected_plugin_id = None;
            return;
        }

        let name = installed
            .map(|(_, d)| d.manifest.name.as_str())
            .or_else(|| remote.map(|r| r.name.as_str()))
            .unwrap_or(plugin_id)
            .to_string();
        let version = installed
            .map(|(_, d)| d.manifest.version.as_str())
            .or_else(|| remote.map(|r| r.version.as_str()))
            .unwrap_or("1.0.0")
            .to_string();
        let description = installed
            .map(|(_, d)| d.manifest.description.as_str())
            .or_else(|| remote.map(|r| r.description.as_str()))
            .unwrap_or("")
            .to_string();
        let author = installed
            .map(|(_, d)| d.manifest.author.as_str())
            .or_else(|| remote.map(|r| r.author.as_str()))
            .unwrap_or("")
            .to_string();
        let features = installed
            .map(|(_, d)| d.manifest.features.clone())
            .or_else(|| remote.map(|r| r.features.clone()))
            .unwrap_or_default();
        let keywords = installed
            .map(|(_, d)| d.manifest.all_keywords())
            .or_else(|| remote.map(|r| r.keywords.clone()))
            .unwrap_or_default();
        let matchers_raw: Vec<String> = installed
            .map(|(_, d)| d.manifest.matchers.clone())
            .or_else(|| remote.map(|r| r.matchers.clone()))
            .unwrap_or_default();
        let has_update = installed.is_some()
            && remote.is_some_and(|r| store::is_newer_version(&version, &r.version));

        let bmp = if let Some((_, dp)) = installed {
            icon_util::get_plugin_bitmap_for(
                &dp.manifest.id,
                Some(&dp.dir),
                Some(&dp.manifest.icon),
            )
        } else {
            icon_util::get_plugin_bitmap(plugin_id)
        };

        ui.scroll().fill().children(|ui| {
            ui.column().w_fill().p(18).gap(14).children(|ui| {
                // Top action bar: [<]                  [⚙] [⚠] [⊖]  (mirroring Screenshot 7/8/9)
                ui.row().w_fill().items_center().gap(6).children(|ui| {
                    let back = ui
                        .button("")
                        .icon(IconName::ChevronLeft)
                        .icon_only()
                        .ghost()
                        .small()
                        .tooltip("返回应用市场首页")
                        .response();
                    if back.hovered() {
                        ui.set_cursor(CursorIcon::Pointer);
                    }
                    if back.clicked() {
                        self.selected_plugin_id = None;
                        self.show_plugin_gear_menu = false;
                        return;
                    }

                    ui.spacer();

                    if installed.is_some() {
                        let gear = ui
                            .button("")
                            .icon(IconName::Settings)
                            .icon_only()
                            .ghost()
                            .small()
                            .tooltip("插件运行行为设置")
                            .response();
                        if gear.hovered() {
                            ui.set_cursor(CursorIcon::Pointer);
                        }
                        if gear.clicked() {
                            self.show_plugin_gear_menu = !self.show_plugin_gear_menu;
                        }

                        if let Some((_, dp)) = installed {
                            let dir_btn = ui
                                .button("")
                                .icon(IconName::FolderOpen)
                                .icon_only()
                                .ghost()
                                .small()
                                .tooltip("打开插件安装目录")
                                .response();
                            if dir_btn.hovered() {
                                ui.set_cursor(CursorIcon::Pointer);
                            }
                            if dir_btn.clicked() {
                                let _ = win_util::shell_open(&dp.dir.to_string_lossy());
                            }
                        }

                        let rm = ui
                            .button("")
                            .icon(IconName::MinusCircle)
                            .icon_only()
                            .ghost()
                            .small()
                            .tooltip(if store_loading {
                                "请等待当前下载/更新完成后再卸载"
                            } else {
                                "卸载此插件"
                            })
                            .response();
                        if rm.hovered() && !store_loading {
                            ui.set_cursor(CursorIcon::Pointer);
                        }
                        if rm.clicked() && !store_loading {
                            act.uninstall_id = Some(plugin_id.to_string());
                            self.selected_plugin_id = None;
                            self.show_plugin_gear_menu = false;
                        }
                    }
                });

                // Screenshot 9 style dropdown settings panel for this installed plugin
                if self.show_plugin_gear_menu && installed.is_some() {
                    let mut cfg = settings.plugin_config(plugin_id);
                    let prev_cfg = cfg.clone();
                    let mut disabled = settings.is_plugin_disabled(plugin_id);
                    let prev_disabled = disabled;

                    ui.row().w_fill().children(|ui| {
                        ui.spacer();
                        ui.column()
                            .w(280)
                            .p(14)
                            .gap(10)
                            .rounded_lg()
                            .bg(t.surface)
                            .border(1.0, t.border_strong)
                            .children(|ui| {
                                ui.row().w_fill().items_center().gap(10).children(|ui| {
                                    ui.switch(&mut cfg.auto_detach, "");
                                    ui.text("自动分离为独立窗口").text_sm();
                                });
                                ui.row().w_fill().items_center().gap(10).children(|ui| {
                                    ui.switch(&mut cfg.kill_on_exit, "");
                                    ui.text("退出到后台立即结束运行").text_sm();
                                });
                                ui.row().w_fill().items_center().gap(10).children(|ui| {
                                    ui.switch(&mut cfg.auto_start_with_app, "");
                                    ui.text("跟随主程序同时启动运行").text_sm();
                                });
                                ui.row().w_fill().items_center().gap(10).children(|ui| {
                                    ui.switch(&mut cfg.allow_push_search, "");
                                    ui.text("允许推送内容到搜索框（预留）")
                                        .text_sm()
                                        .muted()
                                        .tooltip("预留配置：待插件通信协议支持主动推送搜索后生效");
                                });
                                ui.separator();
                                ui.row().w_fill().items_center().gap(10).children(|ui| {
                                    ui.switch(&mut disabled, "");
                                    ui.text("暂时禁用此插件").text_sm().muted();
                                });
                            });
                    });

                    if cfg != prev_cfg {
                        *settings.plugin_config_mut(plugin_id) = cfg;
                        let _ = settings.save();
                        act.settings_changed = true;
                    }
                    if disabled != prev_disabled {
                        settings.set_plugin_disabled(plugin_id, disabled);
                        let _ = settings.save();
                        act.settings_changed = true;
                        act.toast = Some(format!(
                            "插件「{name}」已{}",
                            if disabled { "禁用" } else { "启用" }
                        ));
                    }
                }

                // Plugin Header Card (Icon + Name + Version + Description + Open/Install Button)
                if let Some(prog) = store_progress {
                    render_download_progress_card(ui, prog);
                } else if !store_loading && store_status.starts_with('✗') {
                    ui.row()
                        .w_fill()
                        .px(12)
                        .py(9)
                        .rounded_md()
                        .bg(t.danger.alpha(0.10))
                        .border(1.0, t.danger.alpha(0.40))
                        .children(|ui| {
                            ui.text(store_status)
                                .text_sm()
                                .font_medium()
                                .text_color(t.danger);
                        });
                } else if !store_loading
                    && store_status.starts_with('✓')
                    && store_status.contains(&name)
                {
                    ui.row()
                        .w_fill()
                        .px(12)
                        .py(9)
                        .rounded_md()
                        .bg(t.accent.alpha(0.10))
                        .border(1.0, t.accent.alpha(0.32))
                        .children(|ui| {
                            ui.text(store_status)
                                .text_sm()
                                .font_medium()
                                .text_color(t.accent);
                        });
                }
                ui.row().w_fill().gap(14).items_center().children(|ui| {
                    ui.image(&bmp).size(56, 56);
                    ui.column().w_fill().gap(4).children(|ui| {
                        ui.row().gap(8).items_center().children(|ui| {
                            ui.text(&name).font_semibold();
                            ui.text(format_args!("v{version}")).text_sm().muted();
                            if !author.is_empty() {
                                ui.text(format_args!("· {author}")).text_sm().muted();
                            }
                            if let Some(re) = remote
                                && !re.source_name.is_empty()
                            {
                                ui.badge(&re.source_name);
                            }
                        });
                        ui.text(&description).text_sm().muted();
                    });

                    ui.row().gap(8).items_center().children(|ui| {
                        if has_update
                            && let Some(re) = remote
                            && ui
                                .button(if store_loading {
                                    "更新中…".to_string()
                                } else {
                                    format!("更新 v{}", re.version)
                                })
                                .primary()
                                .small()
                                .clicked()
                            && !store_loading
                        {
                            act.install_entry = Some(re.clone());
                        }
                        if let Some((dyn_idx, _)) = installed {
                            if ui
                                .button("打开")
                                .icon(IconName::ArrowUp)
                                .primary()
                                .small()
                                .clicked()
                            {
                                act.open_dynamic = Some((dyn_idx, String::new()));
                            }
                        } else if let Some(re) = remote
                            && ui
                                .button(if store_loading { "安装中…" } else { "获取安装" })
                                .icon(IconName::Download)
                                .primary()
                                .small()
                                .clicked()
                            && !store_loading
                        {
                            act.install_entry = Some(re.clone());
                        }
                    });
                });

                ui.separator();

                // Centered Segmented Tabs: 功能 (N) | 匹配 (M) (mirroring Screenshot 7 & 8)
                let feat_count = features.len().max(usize::from(!keywords.is_empty()));
                let match_count = matchers_raw.len();
                ui.row().w_fill().justify_center().children(|ui| {
                    ui.segmented(&mut self.detail_tab).small().children(|g| {
                        g.item(DetailTab::Features, format!("功能 ({feat_count})"));
                        g.item(DetailTab::Matchers, format!("匹配 ({match_count})"));
                    });
                });

                // Tab Content
                match self.detail_tab {
                    DetailTab::Features => {
                        if features.is_empty() {
                            ui.column().w_fill().gap(8).children(|ui| {
                                ui.text(&description).text_sm().muted();
                                for chunk in keywords.chunks(5) {
                                    ui.row().w_fill().gap(8).children(|ui| {
                                        for kw in chunk {
                                            let (_, r) = ui
                                                .row()
                                                .px(12)
                                                .py(5)
                                                .rounded_full()
                                                .bg(t.accent.alpha(0.22))
                                                .border(1.0, t.accent.alpha(0.45))
                                                .children_with_response(|ui| {
                                                    ui.text(kw)
                                                        .text_sm()
                                                        .font_medium()
                                                        .text_color(t.accent);
                                                });
                                            if r.hovered() {
                                                ui.set_cursor(CursorIcon::Pointer);
                                            }
                                            if r.clicked()
                                                && let Some((dyn_idx, _)) = installed
                                            {
                                                act.open_dynamic = Some((dyn_idx, String::new()));
                                            }
                                        }
                                    });
                                }
                            });
                        } else {
                            for feat in &features {
                                ui.column().w_fill().gap(8).py(6).children(|ui| {
                                    let exp = if feat.explain.trim().is_empty() {
                                        feat.code.as_str()
                                    } else {
                                        feat.explain.as_str()
                                    };
                                    ui.text(exp).font_medium();
                                    for chunk in feat.cmds.chunks(5) {
                                        ui.row().w_fill().gap(8).children(|ui| {
                                            for cmd in chunk {
                                                let (_, r) = ui
                                                    .row()
                                                    .px(12)
                                                    .py(5)
                                                    .gap(4)
                                                    .rounded_full()
                                                    .bg(t.accent.alpha(0.22))
                                                    .border(1.0, t.accent.alpha(0.45))
                                                    .items_center()
                                                    .children_with_response(|ui| {
                                                        ui.text(cmd)
                                                            .text_sm()
                                                            .font_medium()
                                                            .text_color(t.accent);
                                                        ui.icon(IconName::ChevronDown)
                                                            .size(12)
                                                            .text_color(t.accent);
                                                    });
                                                if r.hovered() {
                                                    ui.set_cursor(CursorIcon::Pointer);
                                                }
                                                if r.clicked()
                                                    && let Some((dyn_idx, _)) = installed
                                                {
                                                    act.open_dynamic =
                                                        Some((dyn_idx, String::new()));
                                                }
                                            }
                                        });
                                    }
                                });
                            }
                        }
                    }
                    DetailTab::Matchers => {
                        if matchers_raw.is_empty() {
                            ui.column()
                                .w_fill()
                                .p(20)
                                .items_center()
                                .rounded_md()
                                .bg(t.surface)
                                .children(|ui| {
                                    ui.text("此插件未声明自动内容匹配规则")
                                        .text_sm()
                                        .muted();
                                    ui.text("可通过「功能」页中的关键词在主搜索框随时呼出")
                                        .text_sm()
                                        .muted();
                                });
                        } else {
                            for raw in &matchers_raw {
                                let (title, desc) = describe_matcher(raw);
                                ui.column().w_fill().gap(8).py(6).children(|ui| {
                                    ui.text(desc).font_medium();
                                    ui.row().gap(8).items_center().children(|ui| {
                                        ui.row()
                                            .px(12)
                                            .py(5)
                                            .gap(6)
                                            .rounded_full()
                                            .border(1.0, t.accent.alpha(0.5))
                                            .items_center()
                                            .children(|ui| {
                                                ui.icon(IconName::Regex)
                                                    .size(13)
                                                    .text_color(t.accent);
                                                ui.text(title)
                                                    .text_sm()
                                                    .text_color(t.accent);
                                            });
                                    });
                                });
                            }
                        }
                    }
                }
            });
        });
    }
}

fn render_download_progress_card(ui: &mut Ui<'_>, prog: &DownloadProgress) {
    let t = ui.theme();
    ui.column()
        .w_fill()
        .px(14)
        .py(11)
        .gap(6)
        .rounded_lg()
        .bg(t.surface)
        .border(1.0, t.accent.alpha(0.4))
        .children(|ui| {
            ui.row().w_fill().items_center().gap(8).children(|ui| {
                ui.icon(IconName::Download).size(14).text_color(t.accent);
                ui.text(&prog.label).text_sm().font_medium().w_fill().truncate();
                if prog.step_total > 1 {
                    ui.badge(format_args!("{}/{}", prog.step_index, prog.step_total));
                }
                if let Some(pct) = prog.percent_u8() {
                    ui.text(format_args!("{pct}%"))
                        .text_sm()
                        .font_semibold()
                        .text_color(t.accent);
                }
            });
            ui.progress(prog.fraction()).w_fill();
            ui.row().w_fill().items_center().children(|ui| {
                let bytes_txt = if let Some(total) = prog.total {
                    format!(
                        "{} / {}",
                        format_bytes_store(prog.downloaded),
                        format_bytes_store(total)
                    )
                } else {
                    format!("已下载 {}", format_bytes_store(prog.downloaded))
                };
                ui.text(bytes_txt).text_sm().muted();
            });
        });
}

fn format_bytes_store(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    } else if bytes >= 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn describe_matcher(raw: &str) -> (&'static str, &'static str) {
    match ContentMatcher::from_name(raw) {
        Some(ContentMatcher::JsonPayload) => (
            "JSON 文本识别",
            "复制或输入 JSON 对象 / 数组 / 转义 JSON 字符串时自动推荐此插件",
        ),
        Some(ContentMatcher::IpOrHostPort) => (
            "IP / 主机端口匹配",
            "识别 IPv4 地址或 host:port（如 192.168.1.10:3389）一键发起远程连接",
        ),
        Some(ContentMatcher::HostsRule) => (
            "Hosts 映射规则",
            "识别形如 127.0.0.1 api.local 的 Hosts 规则条目并快速管理",
        ),
        Some(ContentMatcher::EbookFile) => (
            "本地电子书文件识别",
            "复制或输入本地 .txt / .epub / .mobi 电子书路径时自动推荐并一键导入阅读",
        ),
        Some(ContentMatcher::OverFallback) => (
            "任意文本回退检索",
            "当主搜索框输入任意非空关键词时，作为兜底检索入口快速搜全盘",
        ),
        None => ("自定义规则", "按插件声明的规则智能匹配输入或剪贴板内容"),
    }
}

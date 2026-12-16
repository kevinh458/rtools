use cpui::{Color, CursorIcon, Ui};
use launcher_core::db::PluginDb;
use launcher_core::plugin::{BuiltinPlugin, ContentMatcher, PluginCtx, PluginMeta};
use launcher_core::win_util::CREATE_NO_WINDOW;
use serde::{Deserialize, Serialize};
use std::os::windows::process::CommandExt;
use std::process::Command;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteHost {
    pub id: String,
    pub code: String,
    pub address: String,
    pub username: String,
    pub password: String,
    pub note: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct RemoteStore {
    hosts: Vec<RemoteHost>,
}

#[derive(Debug, Default, Clone)]
struct EditForm {
    editing_index: Option<usize>,
    code: String,
    address: String,
    username: String,
    password: String,
    note: String,
}

pub struct RemoteDesktopPlugin {
    store: RemoteStore,
    search: String,
    show_password: bool,
    form_open: bool,
    form: EditForm,
}

impl RemoteDesktopPlugin {
    pub fn new() -> Self {
        let db = PluginDb::new("remote-desktop");
        let store: RemoteStore = db.load_or_migrate("hosts", "remote_desktop.json");
        Self {
            store,
            search: String::new(),
            show_password: false,
            form_open: false,
            form: EditForm::default(),
        }
    }

    fn save(&self) -> Result<(), String> {
        let db = PluginDb::new("remote-desktop");
        db.set_item("hosts", &self.store)
    }

    fn open_add(&mut self) {
        self.form = EditForm::default();
        self.form_open = true;
    }

    fn open_edit(&mut self, index: usize) {
        if let Some(h) = self.store.hosts.get(index) {
            self.form = EditForm {
                editing_index: Some(index),
                code: h.code.clone(),
                address: h.address.clone(),
                username: h.username.clone(),
                password: h.password.clone(),
                note: h.note.clone(),
            };
            self.form_open = true;
        }
    }

    fn submit_form(&mut self, ctx: &mut PluginCtx) {
        let code = self.form.code.trim().to_string();
        let address = self.form.address.trim().to_string();
        if code.is_empty() || address.is_empty() {
            ctx.toast("请填写「编号」和「地址/设备代码」");
            return;
        }

        let item = RemoteHost {
            id: format!(
                "rdp_{}",
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis())
                    .unwrap_or(0)
            ),
            code,
            address,
            username: self.form.username.trim().to_string(),
            password: self.form.password.clone(),
            note: self.form.note.trim().to_string(),
        };

        if let Some(idx) = self.form.editing_index
            && idx < self.store.hosts.len()
        {
            self.store.hosts[idx] = item;
        } else {
            self.store.hosts.push(item);
        }

        match self.save() {
            Ok(()) => {
                self.form_open = false;
                ctx.toast("已保存远程桌面配置");
            }
            Err(e) => ctx.toast(format!("保存失败: {e}")),
        }
    }

    fn connect_host(&self, host: &RemoteHost, ctx: &mut PluginCtx) {
        let addr = host.address.trim();
        if addr.is_empty() {
            ctx.toast("地址为空，无法连接");
            return;
        }

        // Extract host without port for cmdkey TERMSRV entry
        let host_only = addr.split(':').next().unwrap_or(addr);
        if !host.username.trim().is_empty() {
            let mut cmd = Command::new("cmdkey.exe");
            cmd.arg(format!("/generic:TERMSRV/{host_only}"))
                .arg(format!("/user:{}", host.username.trim()));
            if !host.password.is_empty() {
                cmd.arg(format!("/pass:{}", host.password));
            }
            let _ = cmd.creation_flags(CREATE_NO_WINDOW).output();
        }

        match Command::new("mstsc.exe")
            .arg(format!("/v:{addr}"))
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
        {
            Ok(_) => {
                ctx.toast(format!("正在连接 {} ({addr})", host.code));
                ctx.hide_window();
            }
            Err(e) => ctx.toast(format!("启动远程桌面失败: {e}")),
        }
    }
}

impl Default for RemoteDesktopPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl BuiltinPlugin for RemoteDesktopPlugin {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: "remote-desktop",
            name: "远程桌面管理 (RemoteLI)",
            description: "管理并一键免密连接 Windows RDP 远程桌面服务器",
            badge: "远程桌面",
            version: "0.2.0",
            author: "RTools",
            keywords: &[
                "remote",
                "remoteli",
                "rdp",
                "mstsc",
                "远程桌面",
                "远程",
                "服务器",
                "yc",
            ],
            matchers: &[ContentMatcher::IpOrHostPort],
            uses_sub_input: false,
            sub_input_placeholder: "",
        }
    }

    fn on_enter(&mut self, initial_query: &str, _ctx: &mut PluginCtx) {
        if !initial_query.trim().is_empty() {
            self.search = initial_query.trim().to_string();
        }
    }

    fn ui(&mut self, ui: &mut Ui<'_>, ctx: &mut PluginCtx) {
        let t = ui.theme();

        // Top table header + toolbar (matching RemoteLI layout)
        ui.row()
            .w_fill()
            .px(14)
            .py(10)
            .gap(8)
            .items_center()
            .bg_surface()
            .children(|ui| {
                ui.text("编号").font_semibold().w(120);
                ui.text("地址/设备代码").font_semibold().w(150);
                ui.text("用户名").font_semibold().w(115);

                if ui
                    .button(if self.show_password { "👁 密码" } else { "⊘ 密码" })
                    .outline()
                    .small()
                    .w(78)
                    .clicked()
                {
                    self.show_password = !self.show_password;
                }

                ui.text("备注").font_semibold().w(88);

                if ui
                    .button(if ctx.dark_mode { "🌙 暗" } else { "☀ 亮" })
                    .outline()
                    .small()
                    .clicked()
                {
                    ctx.toggle_theme();
                }

                ui.spacer();

                if ui.button("+").primary().small().w(34).clicked() {
                    self.open_add();
                }

                ui.text_input(&mut self.search)
                    .placeholder("搜索")
                    .small()
                    .w(150);
            });

        ui.separator();

        // Add / Edit collapsible inline card
        if self.form_open {
            let title = if self.form.editing_index.is_some() {
                "编辑远程连接"
            } else {
                "新增远程连接"
            };
            let mut do_save = false;
            let mut do_cancel = false;

            ui.column()
                .w_fill()
                .p(14)
                .gap(10)
                .bg_muted()
                .children(|ui| {
                    ui.row().w_fill().items_center().children(|ui| {
                        ui.text(title).font_semibold();
                        ui.spacer();
                        if ui.button("取消").ghost().small().clicked() {
                            do_cancel = true;
                        }
                        if ui.button("保存").primary().small().clicked() {
                            do_save = true;
                        }
                    });
                    ui.row().w_fill().gap(8).children(|ui| {
                        ui.text_input(&mut self.form.code)
                            .placeholder("编号 / 名称 (如: 木望服务器)")
                            .w_fill();
                        ui.text_input(&mut self.form.address)
                            .placeholder("地址/端口 (如: 192.168.1.10:3389)")
                            .w_fill();
                    });
                    ui.row().w_fill().gap(8).children(|ui| {
                        ui.text_input(&mut self.form.username)
                            .placeholder("用户名 (如: Administrator)")
                            .w_fill();
                        ui.text_input(&mut self.form.password)
                            .placeholder("密码")
                            .password()
                            .revealable()
                            .w_fill();
                        ui.text_input(&mut self.form.note)
                            .placeholder("备注")
                            .w_fill();
                    });
                });

            ui.separator();

            if do_cancel {
                self.form_open = false;
            } else if do_save {
                self.submit_form(ctx);
            }
        }

        // Filter entries
        let q = self.search.trim().to_lowercase();
        let filtered: Vec<(usize, RemoteHost)> = self
            .store
            .hosts
            .iter()
            .enumerate()
            .filter(|(_, h)| {
                if q.is_empty() {
                    return true;
                }
                h.code.to_lowercase().contains(&q)
                    || h.address.to_lowercase().contains(&q)
                    || h.username.to_lowercase().contains(&q)
                    || h.note.to_lowercase().contains(&q)
            })
            .map(|(i, h)| (i, h.clone()))
            .collect();

        if filtered.is_empty() {
            ui.column()
                .fill()
                .p(32)
                .gap(10)
                .items_center()
                .children(|ui| {
                    ui.text(if self.store.hosts.is_empty() {
                        "还没有远程桌面记录"
                    } else {
                        "未找到匹配的服务器"
                    })
                    .font_semibold();
                    ui.text("点击右上角「+」添加服务器地址、用户名和密码，支持一键免密连接 mstsc")
                        .text_sm()
                        .muted();
                    if self.store.hosts.is_empty() && ui.button("+ 添加第一台服务器").primary().clicked() {
                        self.open_add();
                    }
                });
            return;
        }

        let mut connect_idx: Option<usize> = None;
        let mut edit_idx: Option<usize> = None;
        let mut delete_idx: Option<usize> = None;
        let show_pw = self.show_password;

        ui.list(filtered.len())
            .row_height(46)
            .fill()
            .show(|ui, row_i| {
                let (orig_idx, host) = &filtered[row_i];
                let bg = if row_i % 2 == 1 {
                    t.background.mix(t.foreground, 0.025)
                } else {
                    t.background
                };

                ui.row()
                    .fill()
                    .px(14)
                    .gap(8)
                    .items_center()
                    .bg(bg)
                    .children(|ui| {
                        ui.text(&host.code)
                            .font_semibold()
                            .text_color(Color::hex(0x2563eb))
                            .w(120);
                        ui.text(&host.address).w(150);
                        ui.text(&host.username).w(115);

                        let pw_display = if host.password.is_empty() {
                            "-"
                        } else if show_pw {
                            &host.password
                        } else {
                            "*"
                        };
                        ui.text(pw_display).w(78).muted();

                        ui.text(&host.note).w_fill().muted();

                        // Green connect button (matching screenshot)
                        let (_, conn_resp) = ui
                            .row()
                            .w(52)
                            .h(26)
                            .rounded_sm()
                            .bg(Color::hex(0x52c41a))
                            .hover(|s| s.bg(Color::hex(0x73d13d)))
                            .justify_center()
                            .items_center()
                            .children_with_response(|ui| {
                                ui.text("连接").text_sm().font_medium().text_color(Color::hex(0xffffff));
                            });
                        if conn_resp.hovered() {
                            ui.set_cursor(CursorIcon::Pointer);
                        }
                        if conn_resp.clicked() {
                            connect_idx = Some(*orig_idx);
                        }
                        // Orange edit button (matching screenshot)
                        let (_, edit_resp) = ui
                            .row()
                            .w(52)
                            .h(26)
                            .rounded_sm()
                            .bg(Color::hex(0xfaad14))
                            .hover(|s| s.bg(Color::hex(0xffc53d)))
                            .justify_center()
                            .items_center()
                            .children_with_response(|ui| {
                                ui.text("编辑").text_sm().font_medium().text_color(Color::hex(0xffffff));
                            });
                        if edit_resp.hovered() {
                            ui.set_cursor(CursorIcon::Pointer);
                        }
                        if edit_resp.clicked() {
                            edit_idx = Some(*orig_idx);
                        }
                        // Red delete button (matching screenshot)
                        let (_, del_resp) = ui
                            .row()
                            .w(52)
                            .h(26)
                            .rounded_sm()
                            .bg(Color::hex(0xff4d4f))
                            .hover(|s| s.bg(Color::hex(0xff7875)))
                            .justify_center()
                            .items_center()
                            .children_with_response(|ui| {
                                ui.text("删除").text_sm().font_medium().text_color(Color::hex(0xffffff));
                            });
                        if del_resp.hovered() {
                            ui.set_cursor(CursorIcon::Pointer);
                        }
                        if del_resp.clicked() {
                            delete_idx = Some(*orig_idx);
                        }
                    });
            });

        if let Some(idx) = connect_idx
            && let Some(host) = self.store.hosts.get(idx).cloned()
        {
            self.connect_host(&host, ctx);
        }
        if let Some(idx) = edit_idx {
            self.open_edit(idx);
        }
        if let Some(idx) = delete_idx
            && idx < self.store.hosts.len()
        {
            let removed = self.store.hosts.remove(idx);
            let _ = self.save();
            ctx.toast(format!("已删除 {}", removed.code));
        }
    }
}

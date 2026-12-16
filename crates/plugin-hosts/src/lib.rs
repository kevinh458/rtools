use cpui::{Color, Ui};
use launcher_core::db::PluginDb;
use launcher_core::plugin::{BuiltinPlugin, ContentMatcher, PluginCtx, PluginMeta};
use launcher_core::win_util;
use serde::{Deserialize, Serialize};
use std::sync::mpsc::{self, Receiver, Sender};

const SYSTEM_HOSTS_PATH: &str = r"C:\Windows\System32\drivers\etc\hosts";
const MARKER_START: &str = "# >>> cpui-tools managed hosts START >>>";
const MARKER_END: &str = "# <<< cpui-tools managed hosts END <<<";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostsProfile {
    pub name: String,
    pub enabled: bool,
    pub content: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct HostsStore {
    profiles: Vec<HostsProfile>,
}

impl Default for HostsStore {
    fn default() -> Self {
        Self {
            profiles: vec![
                HostsProfile {
                    name: "本地开发".to_string(),
                    enabled: false,
                    content: "# 本地开发环境映射\n127.0.0.1 local.dev\n".to_string(),
                },
                HostsProfile {
                    name: "测试环境".to_string(),
                    enabled: false,
                    content: "# 测试环境示例\n# 192.168.1.100 api.test.local\n".to_string(),
                },
            ],
        }
    }
}

pub struct HostsPlugin {
    store: HostsStore,
    /// `None` means viewing the raw system hosts file; `Some(idx)` edits profile `idx`.
    selected: Option<usize>,
    system_hosts_cache: String,
    new_profile_name: String,
    adding: bool,
    applying: bool,
    status_msg: String,
    apply_tx: Sender<Result<(usize, String), String>>,
    apply_rx: Receiver<Result<(usize, String), String>>,
}

impl HostsPlugin {
    pub fn new() -> Self {
        let db = PluginDb::new("hosts-switcher");
        let store: HostsStore = db.load_or_migrate("profiles", "hosts_profiles.json");
        let system_hosts_cache = read_system_hosts();
        let (apply_tx, apply_rx) = mpsc::channel();
        Self {
            store,
            selected: None,
            system_hosts_cache,
            new_profile_name: String::new(),
            adding: false,
            applying: false,
            status_msg: format!("系统 Hosts: {SYSTEM_HOSTS_PATH}"),
            apply_tx,
            apply_rx,
        }
    }

    fn save_profiles(&self) {
        let db = PluginDb::new("hosts-switcher");
        let _ = db.set_item("profiles", &self.store);
    }

    fn reload_system_hosts(&mut self) {
        self.system_hosts_cache = read_system_hosts();
    }

    fn apply_to_system(&mut self, ctx: &mut PluginCtx) {
        if self.applying {
            return;
        }
        self.save_profiles();
        let current = read_system_hosts();
        let base = strip_managed_block(&current);

        let mut merged = String::new();
        merged.push_str(base.trim_end());
        merged.push_str("\r\n\r\n");
        merged.push_str(MARKER_START);
        merged.push_str("\r\n");

        let mut active_count = 0usize;
        for p in &self.store.profiles {
            if p.enabled {
                active_count += 1;
                merged.push_str(&format!("# --- Profile: {} ---\r\n", p.name));
                for line in p.content.lines() {
                    merged.push_str(line.trim_end_matches('\r'));
                    merged.push_str("\r\n");
                }
                merged.push_str("\r\n");
            }
        }
        merged.push_str(MARKER_END);
        merged.push_str("\r\n");

        // Perform elevated write + DNS flush on a background thread so UI never freezes during UAC prompt!
        self.applying = true;
        self.status_msg = "正在写入系统 Hosts 并刷新 DNS…".to_string();
        let tx = self.apply_tx.clone();
        let waker = ctx.waker.clone();
        std::thread::spawn(move || {
            let res = win_util::write_file_elevated(SYSTEM_HOSTS_PATH, &merged).map(|()| {
                let _ = win_util::flush_dns();
                (active_count, read_system_hosts())
            });
            let _ = tx.send(res);
            if let Some(w) = waker {
                w.wake();
            }
        });
    }
}

impl Default for HostsPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl BuiltinPlugin for HostsPlugin {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: "hosts-switcher",
            name: "Hosts 切换",
            description: "多方案切换 Windows Hosts 文件，自动 UAC 提权写入并刷新 DNS",
            badge: "网络工具",
            version: "0.2.0",
            author: "RTools",
            keywords: &["hosts", "host", "switchhosts", "dns", "域名", "切换"],
            matchers: &[ContentMatcher::HostsRule],
            uses_sub_input: false,
            sub_input_placeholder: "",
        }
    }

    fn on_enter(&mut self, _initial_query: &str, _ctx: &mut PluginCtx) {
        self.reload_system_hosts();
    }

    fn poll(&mut self, ctx: &mut PluginCtx) {
        while let Ok(res) = self.apply_rx.try_recv() {
            self.applying = false;
            match res {
                Ok((active_count, latest_sys)) => {
                    self.system_hosts_cache = latest_sys;
                    self.status_msg = format!("✓ 已应用 {active_count} 个启用的 Hosts 方案并刷新 DNS");
                    ctx.toast(self.status_msg.clone());
                }
                Err(e) => {
                    self.status_msg = format!("✗ 应用失败: {e}");
                    ctx.toast(self.status_msg.clone());
                }
            }
        }
    }

    fn ui(&mut self, ui: &mut Ui<'_>, ctx: &mut PluginCtx) {
        // Top toolbar
        ui.row()
            .w_fill()
            .px(14)
            .py(8)
            .gap(8)
            .items_center()
            .bg_surface()
            .children(|ui| {
                ui.text("Hosts 方案管理").font_semibold();
                ui.spacer();
                if ui.button("刷新 DNS").outline().small().clicked() {
                    match win_util::flush_dns() {
                        Ok(msg) => ctx.toast(msg),
                        Err(e) => ctx.toast(e),
                    }
                }
                if ui.button("重新读取系统 Hosts").outline().small().clicked() {
                    self.reload_system_hosts();
                    ctx.toast("已刷新系统 Hosts");
                }
                if ui.button("✓ 应用到系统 Hosts").primary().small().clicked() {
                    self.apply_to_system(ctx);
                }
            });

        ui.separator();

        // Split view: left profile list + right editor
        ui.row().fill().children(|ui| {
            // Left sidebar
            ui.column()
                .w(210)
                .h_fill()
                .p(10)
                .gap(6)
                .bg_surface()
                .children(|ui| {
                    let sys_btn = ui.button("📄 系统 Hosts (只读)").w_fill().small();
                    let sys_clicked = if self.selected.is_none() {
                        sys_btn.primary().clicked()
                    } else {
                        sys_btn.outline().clicked()
                    };
                    if sys_clicked {
                        self.selected = None;
                        self.reload_system_hosts();
                    }

                    ui.separator();

                    let mut toggled = false;
                    let mut delete_idx: Option<usize> = None;

                    for i in 0..self.store.profiles.len() {
                        let name = self.store.profiles[i].name.clone();
                        let is_sel = self.selected == Some(i);
                        ui.row().w_fill().gap(4).items_center().children(|ui| {
                            let prev = self.store.profiles[i].enabled;
                            ui.checkbox(&mut self.store.profiles[i].enabled, "");
                            if self.store.profiles[i].enabled != prev {
                                toggled = true;
                            }

                            let btn = ui.button(&name).w_fill().small();
                            let clicked = if is_sel {
                                btn.primary().clicked()
                            } else {
                                btn.ghost().clicked()
                            };
                            if clicked {
                                self.selected = Some(i);
                            }

                            if ui.button("×").ghost().small().clicked() {
                                delete_idx = Some(i);
                            }
                        });
                    }

                    if toggled {
                        self.apply_to_system(ctx);
                    }
                    if let Some(idx) = delete_idx {
                        let removed = self.store.profiles.remove(idx);
                        if self.selected == Some(idx) {
                            self.selected = None;
                        } else if let Some(s) = self.selected
                            && s > idx
                        {
                            self.selected = Some(s - 1);
                        }
                        self.save_profiles();
                        ctx.toast(format!("已删除方案 {}", removed.name));
                    }

                    ui.spacer();

                    if self.adding {
                        ui.text_input(&mut self.new_profile_name)
                            .placeholder("新方案名称")
                            .small()
                            .w_fill();
                        ui.row().w_fill().gap(4).children(|ui| {
                            if ui.button("添加").primary().small().w_fill().clicked() {
                                let name = self.new_profile_name.trim().to_string();
                                if !name.is_empty() {
                                    self.store.profiles.push(HostsProfile {
                                        name,
                                        enabled: false,
                                        content: "# 127.0.0.1 example.local\n".to_string(),
                                    });
                                    self.selected = Some(self.store.profiles.len() - 1);
                                    self.new_profile_name.clear();
                                    self.adding = false;
                                    self.save_profiles();
                                }
                            }
                            if ui.button("取消").ghost().small().clicked() {
                                self.adding = false;
                            }
                        });
                    } else if ui.button("+ 新建方案").outline().small().w_fill().clicked() {
                        self.adding = true;
                    }
                });

            ui.vertical_separator();

            // Right editor
            ui.column().fill().p(10).gap(8).children(|ui| match self.selected {
                None => {
                    ui.text(format_args!("当前系统文件: {SYSTEM_HOSTS_PATH}"))
                        .text_sm()
                        .muted();
                    ui.textarea(&mut self.system_hosts_cache)
                        .mono()
                        .read_only()
                        .w_fill()
                        .h_fill();
                }
                Some(idx) if idx < self.store.profiles.len() => {
                    let pname = self.store.profiles[idx].name.clone();
                    let enabled = self.store.profiles[idx].enabled;
                    ui.row().w_fill().items_center().gap(8).children(|ui| {
                        ui.text(format_args!("编辑方案: {pname}")).font_semibold();
                        if enabled {
                            ui.badge("已启用").success();
                        } else {
                            ui.badge("未启用");
                        }
                        ui.spacer();
                        if ui.button("保存草稿").outline().small().clicked() {
                            self.save_profiles();
                            ctx.toast("方案已保存（点击右上角「应用到系统 Hosts」生效）");
                        }
                    });
                    ui.textarea(&mut self.store.profiles[idx].content)
                        .mono()
                        .placeholder("每行一条，例如: 127.0.0.1 api.local")
                        .w_fill()
                        .h_fill();
                }
                _ => {
                    self.selected = None;
                }
            });
        });

        ui.separator();
        ui.row().w_fill().px(14).py(6).bg_surface().children(|ui| {
            let color = if self.status_msg.starts_with('✓') {
                Color::hex(0x16a34a)
            } else if self.status_msg.starts_with('✗') {
                Color::hex(0xdc2626)
            } else {
                ui.theme().muted_foreground
            };
            ui.text(&self.status_msg).text_sm().text_color(color);
        });
    }
}

fn read_system_hosts() -> String {
    std::fs::read_to_string(SYSTEM_HOSTS_PATH)
        .unwrap_or_else(|e| format!("# 无法读取系统 Hosts: {e}"))
}

fn strip_managed_block(content: &str) -> String {
    if let (Some(start), Some(end)) = (content.find(MARKER_START), content.find(MARKER_END))
        && start < end
    {
        let after = end + MARKER_END.len();
        let mut res = String::new();
        res.push_str(content[..start].trim_end());
        if after < content.len() {
            let tail = content[after..].trim_start();
            if !tail.is_empty() {
                res.push_str("\r\n");
                res.push_str(tail);
            }
        }
        return res;
    }
    content.to_string()
}

use cpui::{Align, Color, Ui, Waker};
use launcher_core::plugin::{BuiltinPlugin, PluginCtx, PluginMeta};
use launcher_core::win_util::{self, CREATE_NO_WINDOW};
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};

#[derive(Debug, Clone)]
struct ProcRow {
    pid: u32,
    name: String,
    memory_mb: f64,
    cpu_percent: f32,
    exe_path: String,
}

enum WorkerCmd {
    Refresh(Option<Waker>),
}

struct Snapshot {
    rows: Vec<ProcRow>,
    total_mem_gb: f64,
}

pub struct KillProcessPlugin {
    cmd_tx: Sender<WorkerCmd>,
    snap_rx: Receiver<Snapshot>,
    rows: Vec<ProcRow>,
    query: String,
    sort_by: usize, // 0: 内存↓, 1: CPU↓, 2: 名称A-Z, 3: PID
    last_refresh: Instant,
    refreshing: bool,
    total_mem_gb: f64,
}

impl KillProcessPlugin {
    pub fn new() -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<WorkerCmd>();
        let (snap_tx, snap_rx) = mpsc::channel::<Snapshot>();

        // Dedicated background worker so process enumeration NEVER stalls the UI thread!
        std::thread::spawn(move || {
            let mut sys = System::new();
            while let Ok(WorkerCmd::Refresh(waker)) = cmd_rx.recv() {
                // Drain coalesced duplicate refresh requests
                let mut latest_waker = waker;
                while let Ok(WorkerCmd::Refresh(w)) = cmd_rx.try_recv() {
                    if w.is_some() {
                        latest_waker = w;
                    }
                }
                sys.refresh_processes_specifics(
                    ProcessesToUpdate::All,
                    true,
                    ProcessRefreshKind::everything(),
                );
                let mut list = Vec::with_capacity(sys.processes().len());
                let mut mem_sum = 0u64;
                for (pid, proc_) in sys.processes() {
                    let mem = proc_.memory();
                    mem_sum += mem;
                    list.push(ProcRow {
                        pid: pid.as_u32(),
                        name: proc_.name().to_string_lossy().into_owned(),
                        memory_mb: mem as f64 / (1024.0 * 1024.0),
                        cpu_percent: proc_.cpu_usage(),
                        exe_path: proc_
                            .exe()
                            .map(|p| p.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                    });
                }
                let _ = snap_tx.send(Snapshot {
                    rows: list,
                    total_mem_gb: mem_sum as f64 / (1024.0 * 1024.0 * 1024.0),
                });
                if let Some(w) = latest_waker {
                    w.wake();
                }
            }
        });

        Self {
            cmd_tx,
            snap_rx,
            rows: Vec::new(),
            query: String::new(),
            sort_by: 0,
            last_refresh: Instant::now() - Duration::from_secs(10),
            refreshing: false,
            total_mem_gb: 0.0,
        }
    }

    fn request_refresh(&mut self, waker: Option<Waker>) {
        self.last_refresh = Instant::now();
        self.refreshing = true;
        let _ = self.cmd_tx.send(WorkerCmd::Refresh(waker));
    }

    fn kill_pid(&mut self, pid: u32, tree: bool, name: &str, ctx: &mut PluginCtx) {
        let mut args = vec!["/F"];
        if tree {
            args.push("/T");
        }
        let pid_str = pid.to_string();
        args.extend(["/PID", &pid_str]);

        let ok = Command::new("taskkill.exe")
            .args(&args)
            .creation_flags(CREATE_NO_WINDOW)
            .status()
            .is_ok_and(|s| s.success());

        if ok {
            ctx.toast(format!(
                "已{}结束进程 {name} (PID {pid})",
                if tree { "强制(含子进程)" } else { "" }
            ));
            self.request_refresh(ctx.waker.clone());
        } else {
            ctx.toast(format!("结束进程 {name} (PID {pid}) 失败（可能需要管理员权限）"));
        }
    }
}

impl Default for KillProcessPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl BuiltinPlugin for KillProcessPlugin {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: "kill-process",
            name: "关闭进程",
            description: "后台无卡顿搜索系统进程、查看内存/CPU 占用并一键结束进程或进程树",
            badge: "系统管理",
            version: "0.2.0",
            author: "RTools",
            keywords: &[
                "kill",
                "process",
                "taskkill",
                "关闭进程",
                "结束进程",
                "杀进程",
                "进程",
                "jc",
            ],
            matchers: &[],
            uses_sub_input: true,
            sub_input_placeholder: "输入进程名、PID 或路径过滤（例如: node / chrome / 1234）...",
        }
    }

    fn on_enter(&mut self, initial_query: &str, ctx: &mut PluginCtx) {
        self.query = initial_query.trim().to_string();
        self.request_refresh(ctx.waker.clone());
    }

    fn on_query_change(&mut self, query: &str, _ctx: &mut PluginCtx) {
        self.query = query.to_string();
    }

    fn poll(&mut self, _ctx: &mut PluginCtx) {
        while let Ok(snap) = self.snap_rx.try_recv() {
            self.rows = snap.rows;
            self.total_mem_gb = snap.total_mem_gb;
            self.refreshing = false;
        }
    }

    fn ui(&mut self, ui: &mut Ui<'_>, ctx: &mut PluginCtx) {
        if !self.refreshing && self.last_refresh.elapsed() >= Duration::from_secs(3) {
            self.request_refresh(ctx.waker.clone());
        }
        ui.request_repaint_after(Duration::from_secs(3));

        let t = ui.theme();

        ui.row()
            .w_fill()
            .px(14)
            .py(8)
            .gap(8)
            .items_center()
            .bg_surface()
            .children(|ui| {
                ui.text("排序:").text_sm().muted();
                let sort_opts = [
                    (0usize, "内存 ↓"),
                    (1usize, "CPU ↓"),
                    (2usize, "名称 A-Z"),
                    (3usize, "PID ↑"),
                ];
                ui.select(&mut self.sort_by, &sort_opts).small().w(104);

                if ui
                    .button(if self.refreshing { "刷新中…" } else { "立即刷新" })
                    .outline()
                    .small()
                    .clicked()
                {
                    self.request_refresh(ctx.waker.clone());
                }

                ui.spacer();
                ui.text(format_args!(
                    "共 {} 个进程 · 内存总计 {:.1} GB",
                    self.rows.len(),
                    self.total_mem_gb
                ))
                .text_sm()
                .muted();
            });

        ui.separator();

        let q = self.query.trim().to_lowercase();
        let mut filtered: Vec<ProcRow> = self
            .rows
            .iter()
            .filter(|r| {
                if q.is_empty() {
                    return true;
                }
                r.name.to_lowercase().contains(&q)
                    || r.pid.to_string().contains(&q)
                    || r.exe_path.to_lowercase().contains(&q)
            })
            .cloned()
            .collect();

        match self.sort_by {
            1 => filtered.sort_by(|a, b| b.cpu_percent.total_cmp(&a.cpu_percent)),
            2 => filtered.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
            3 => filtered.sort_by_key(|a| a.pid),
            _ => filtered.sort_by(|a, b| b.memory_mb.total_cmp(&a.memory_mb)),
        }

        if filtered.is_empty() {
            ui.column()
                .fill()
                .p(32)
                .items_center()
                .children(|ui| {
                    ui.text(if self.refreshing {
                        "正在后台读取系统进程列表…"
                    } else {
                        "未找到匹配的运行中进程"
                    })
                    .muted();
                });
            return;
        }

        let mut action_kill: Option<(u32, bool, String)> = None;
        let mut action_reveal: Option<String> = None;

        ui.list(filtered.len())
            .row_height(44)
            .fill()
            .show(|ui, i| {
                let row = &filtered[i];
                let bg = if i % 2 == 1 {
                    t.background.mix(t.foreground, 0.025)
                } else {
                    t.background
                };
                let mem_color = if row.memory_mb >= 300.0 {
                    Color::hex(0xdc2626)
                } else if row.memory_mb >= 100.0 {
                    Color::hex(0xd97706)
                } else {
                    t.foreground
                };

                ui.row()
                    .fill()
                    .px(14)
                    .gap(8)
                    .items_center()
                    .bg(bg)
                    .children(|ui| {
                        ui.text(format_args!("{}", row.pid)).text_sm().muted().w(58);
                        ui.column().w_fill().gap(1).children(|ui| {
                            ui.text(&row.name).font_medium();
                            if !row.exe_path.is_empty() {
                                ui.text(&row.exe_path).text_sm().muted().truncate();
                            }
                        });
                        ui.text(format_args!("{:.1} MB", row.memory_mb))
                            .text_sm()
                            .font_medium()
                            .text_color(mem_color)
                            .w(80)
                            .text_align(Align::End);
                        ui.text(format_args!("{:.1}%", row.cpu_percent))
                            .text_sm()
                            .muted()
                            .w(50)
                            .text_align(Align::End);

                        if !row.exe_path.is_empty()
                            && ui.button("定位").ghost().small().clicked()
                        {
                            action_reveal = Some(row.exe_path.clone());
                        }
                        if ui.button("结束").danger().small().clicked() {
                            action_kill = Some((row.pid, false, row.name.clone()));
                        }
                        if ui.button("结束树").outline().small().clicked() {
                            action_kill = Some((row.pid, true, row.name.clone()));
                        }
                    });
            });

        if let Some((pid, tree, name)) = action_kill {
            self.kill_pid(pid, tree, &name, ctx);
        }
        if let Some(p) = action_reveal
            && win_util::reveal_in_explorer(&p).is_ok()
        {
            ctx.hide_window();
        }
    }
}

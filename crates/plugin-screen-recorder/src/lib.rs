use chrono::Local;
use cpui::{Color, Ui};
use launcher_core::plugin::{BuiltinPlugin, PluginCtx, PluginMeta};
use launcher_core::win_util::{self, CREATE_NO_WINDOW};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RecorderConfig {
    ffmpeg_path: String,
    output_dir: String,
    fps: usize,
    format: usize, // 0: MP4, 1: GIF, 2: WebM
    region_mode: bool,
    offset_x: String,
    offset_y: String,
    width: String,
    height: String,
    recent_files: Vec<String>,
}

impl Default for RecorderConfig {
    fn default() -> Self {
        let output_dir = std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."))
            .join("Videos")
            .join("cpui-recordings");
        Self {
            ffmpeg_path: detect_ffmpeg(),
            output_dir: output_dir.to_string_lossy().into_owned(),
            fps: 1, // 30 FPS
            format: 0,
            region_mode: false,
            offset_x: "0".to_string(),
            offset_y: "0".to_string(),
            width: "1280".to_string(),
            height: "720".to_string(),
            recent_files: Vec::new(),
        }
    }
}

struct ActiveRecording {
    child: Child,
    output_file: PathBuf,
    started_at: Instant,
}

pub struct ScreenRecorderPlugin {
    cfg: RecorderConfig,
    recording: Option<ActiveRecording>,
    last_error: Option<String>,
}

impl ScreenRecorderPlugin {
    pub fn new() -> Self {
        let mut cfg: RecorderConfig = launcher_core::load_json("screen_recorder.json");
        if cfg.ffmpeg_path.trim().is_empty() {
            cfg.ffmpeg_path = detect_ffmpeg();
        }
        if cfg.output_dir.trim().is_empty() {
            cfg.output_dir = RecorderConfig::default().output_dir;
        }
        Self {
            cfg,
            recording: None,
            last_error: None,
        }
    }

    fn save_cfg(&self) {
        let _ = launcher_core::save_json("screen_recorder.json", &self.cfg);
    }

    fn fps_value(&self) -> u32 {
        match self.cfg.fps {
            0 => 15,
            2 => 60,
            _ => 30,
        }
    }

    fn start_recording(&mut self, ctx: &mut PluginCtx) {
        if self.recording.is_some() {
            return;
        }
        let out_dir = PathBuf::from(self.cfg.output_dir.trim());
        if let Err(e) = std::fs::create_dir_all(&out_dir) {
            self.last_error = Some(format!("创建输出目录失败: {e}"));
            return;
        }

        let ext = match self.cfg.format {
            1 => "gif",
            2 => "webm",
            _ => "mp4",
        };
        let ts = Local::now().format("%Y%m%d_%H%M%S");
        let output_file = out_dir.join(format!("rec_{ts}.{ext}"));
        let fps = self.fps_value().to_string();

        let mut args: Vec<String> = vec![
            "-y".into(),
            "-f".into(),
            "gdigrab".into(),
            "-framerate".into(),
            fps,
        ];

        if self.cfg.region_mode {
            let ox = self.cfg.offset_x.trim().parse::<u32>().unwrap_or(0);
            let oy = self.cfg.offset_y.trim().parse::<u32>().unwrap_or(0);
            let w = self.cfg.width.trim().parse::<u32>().unwrap_or(1280).max(64);
            let h = self.cfg.height.trim().parse::<u32>().unwrap_or(720).max(64);
            // H.264 requires even width/height
            let w_even = w - (w % 2);
            let h_even = h - (h % 2);
            args.extend([
                "-offset_x".into(),
                ox.to_string(),
                "-offset_y".into(),
                oy.to_string(),
                "-video_size".into(),
                format!("{w_even}x{h_even}"),
            ]);
        }

        args.extend(["-i".into(), "desktop".into()]);

        match self.cfg.format {
            1 => {
                // High quality compact GIF
                args.extend([
                    "-vf".into(),
                    "fps=15,scale=960:-1:flags=lanczos".into(),
                ]);
            }
            2 => {
                args.extend([
                    "-c:v".into(),
                    "libvpx".into(),
                    "-b:v".into(),
                    "2M".into(),
                ]);
            }
            _ => {
                // Fast H.264 MP4 compatible with WeChat/Windows Player
                args.extend([
                    "-c:v".into(),
                    "libx264".into(),
                    "-preset".into(),
                    "ultrafast".into(),
                    "-pix_fmt".into(),
                    "yuv420p".into(),
                    "-vf".into(),
                    "pad=ceil(iw/2)*2:ceil(ih/2)*2".into(),
                ]);
            }
        }
        args.push(output_file.to_string_lossy().into_owned());

        let ffmpeg = if self.cfg.ffmpeg_path.trim().is_empty() {
            "ffmpeg.exe"
        } else {
            self.cfg.ffmpeg_path.trim()
        };

        match Command::new(ffmpeg)
            .args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
        {
            Ok(child) => {
                self.last_error = None;
                self.recording = Some(ActiveRecording {
                    child,
                    output_file,
                    started_at: Instant::now(),
                });
                self.save_cfg();
                ctx.toast("已开始录屏（随时点「停止录制」保存）");
            }
            Err(e) => {
                self.last_error = Some(format!(
                    "无法启动 ffmpeg ({ffmpeg}): {e}。请确认已安装 ffmpeg 并配置正确路径。"
                ));
            }
        }
    }

    fn stop_recording(&mut self, ctx: &mut PluginCtx) {
        let Some(mut rec) = self.recording.take() else {
            return;
        };
        // Send 'q' to ffmpeg stdin so MP4/GIF writes clean trailer
        if let Some(mut stdin) = rec.child.stdin.take() {
            let _ = stdin.write_all(b"q\n");
            let _ = stdin.flush();
        }
        let path_str = rec.output_file.to_string_lossy().into_owned();
        // Wait briefly in a background thread so UI never freezes while finalizing GIF/MP4
        std::thread::spawn(move || {
            for _ in 0..40 {
                if let Ok(Some(_)) = rec.child.try_wait() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            let _ = rec.child.kill();
        });

        self.cfg.recent_files.retain(|x| x != &path_str);
        self.cfg.recent_files.insert(0, path_str.clone());
        self.cfg.recent_files.truncate(12);
        self.save_cfg();
        ctx.toast(format!("录屏已保存: {path_str}"));
    }
}

impl Default for ScreenRecorderPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for ScreenRecorderPlugin {
    fn drop(&mut self) {
        if let Some(mut rec) = self.recording.take() {
            if let Some(mut stdin) = rec.child.stdin.take() {
                let _ = stdin.write_all(b"q\n");
            }
            let _ = rec.child.wait();
        }
    }
}

impl BuiltinPlugin for ScreenRecorderPlugin {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: "screen-recorder",
            name: "录屏助手",
            description: "基于 FFmpeg gdigrab 的轻量极速录屏（支持全屏/区域、MP4/GIF/WebM）",
            badge: "效率工具",
            keywords: &[
                "record",
                "screen",
                "luping",
                "lp",
                "录屏",
                "录屏助手",
                "录制",
                "gif",
            ],
            uses_sub_input: false,
            sub_input_placeholder: "",
        }
    }

    fn ui(&mut self, ui: &mut Ui<'_>, ctx: &mut PluginCtx) {
        let is_recording = self.recording.is_some();
        if is_recording {
            ui.request_repaint_after(Duration::from_millis(250));
        }

        // Top action bar
        ui.row()
            .w_fill()
            .px(16)
            .py(12)
            .gap(10)
            .items_center()
            .bg_surface()
            .children(|ui| {
                if let Some(ref rec) = self.recording {
                    let secs = rec.started_at.elapsed().as_secs();
                    let mm = secs / 60;
                    let ss = secs % 60;
                    ui.text(format_args!("● 正在录制  {mm:02}:{ss:02}"))
                        .font_semibold()
                        .text_color(Color::hex(0xdc2626));
                    ui.spacer();
                    if ui.button("■ 停止并保存").danger().clicked() {
                        self.stop_recording(ctx);
                    }
                } else {
                    ui.text("录屏助手").font_semibold();
                    ui.badge("FFmpeg gdigrab").primary();
                    ui.spacer();
                    if ui.button("打开保存目录").outline().small().clicked() {
                        let _ = std::fs::create_dir_all(self.cfg.output_dir.trim());
                        let _ = win_util::shell_open(self.cfg.output_dir.trim());
                    }
                    if ui.button("● 开始录屏").primary().clicked() {
                        self.start_recording(ctx);
                    }
                }
            });

        ui.separator();

        ui.column().fill().p(16).gap(12).children(|ui| {
            if let Some(ref err) = self.last_error {
                ui.alert(err).danger();
            }

            // Format / FPS / Mode row
            ui.row().w_fill().gap(12).items_center().children(|ui| {
                ui.text("输出格式:").text_sm().muted();
                let fmt_opts = [
                    (0usize, "MP4 (H.264)"),
                    (1usize, "GIF 动图"),
                    (2usize, "WebM"),
                ];
                ui.select(&mut self.cfg.format, &fmt_opts).small().w(130);

                ui.text("帧率:").text_sm().muted();
                let fps_opts = [(0usize, "15 FPS"), (1usize, "30 FPS"), (2usize, "60 FPS")];
                ui.select(&mut self.cfg.fps, &fps_opts).small().w(96);

                ui.checkbox(&mut self.cfg.region_mode, "自定义区域录制");
            });

            if self.cfg.region_mode {
                ui.row().w_fill().gap(8).items_center().children(|ui| {
                    ui.text("X:").text_sm().muted();
                    ui.text_input(&mut self.cfg.offset_x).small().w(70);
                    ui.text("Y:").text_sm().muted();
                    ui.text_input(&mut self.cfg.offset_y).small().w(70);
                    ui.text("宽:").text_sm().muted();
                    ui.text_input(&mut self.cfg.width).small().w(80);
                    ui.text("高:").text_sm().muted();
                    ui.text_input(&mut self.cfg.height).small().w(80);
                });
            }

            // Paths
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                ui.text("保存目录:").text_sm().muted().w(68);
                ui.text_input(&mut self.cfg.output_dir).small().w_fill();
            });
            ui.row().w_fill().gap(8).items_center().children(|ui| {
                ui.text("FFmpeg:").text_sm().muted().w(68);
                ui.text_input(&mut self.cfg.ffmpeg_path).small().w_fill();
                if ui.button("保存设置").outline().small().clicked() {
                    self.save_cfg();
                    ctx.toast("录屏配置已保存");
                }
            });

            ui.separator();

            // Recent recordings
            ui.row().w_fill().items_center().children(|ui| {
                ui.text("最近录制记录").font_semibold();
                ui.spacer();
                if !self.cfg.recent_files.is_empty()
                    && ui.button("清空记录").ghost().small().clicked()
                {
                    self.cfg.recent_files.clear();
                    self.save_cfg();
                }
            });

            if self.cfg.recent_files.is_empty() {
                ui.text("暂无录制记录 · 点击右上角「开始录屏」即可录制屏幕")
                    .text_sm()
                    .muted();
            } else {
                let files = self.cfg.recent_files.clone();
                let mut open_path: Option<String> = None;
                let mut reveal_path: Option<String> = None;
                let mut copy_path: Option<String> = None;

                ui.list(files.len()).row_height(38).fill().show(|ui, i| {
                    let f = &files[i];
                    ui.row()
                        .fill()
                        .px(8)
                        .gap(8)
                        .items_center()
                        .children(|ui| {
                            ui.text(f).text_sm().w_fill();
                            if ui.button("播放").primary().small().clicked() {
                                open_path = Some(f.clone());
                            }
                            if ui.button("定位").outline().small().clicked() {
                                reveal_path = Some(f.clone());
                            }
                            if ui.button("复制路径").ghost().small().clicked() {
                                copy_path = Some(f.clone());
                            }
                        });
                });

                if let Some(p) = open_path {
                    let _ = win_util::shell_open(&p);
                }
                if let Some(p) = reveal_path {
                    let _ = win_util::reveal_in_explorer(&p);
                }
                if let Some(p) = copy_path {
                    ui.copy_text(&p);
                    ctx.toast("已复制录屏文件路径");
                }
            }
        });
    }
}

fn detect_ffmpeg() -> String {
    if let Ok(out) = Command::new("where.exe")
        .arg("ffmpeg")
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        && out.status.success()
    {
        let stdout = String::from_utf8_lossy(&out.stdout);
        if let Some(first) = stdout.lines().next() {
            let trimmed = first.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    "ffmpeg.exe".to_string()
}

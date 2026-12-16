use cpui::{Color, Ui};
use launcher_core::plugin::{BuiltinPlugin, PluginCtx, PluginMeta};
use serde_json::{Map, Value};

pub struct JsonEditorPlugin {
    content: String,
    status_ok: Option<bool>,
    status_msg: String,
}

impl JsonEditorPlugin {
    pub fn new() -> Self {
        Self {
            content: String::new(),
            status_ok: None,
            status_msg: "输入或粘贴 JSON 即可自动校验与格式化".to_string(),
        }
    }

    fn validate_now(&mut self) {
        let trimmed = self.content.trim();
        if trimmed.is_empty() {
            self.status_ok = None;
            self.status_msg = "空白内容 · 点击「从剪贴板」或「示例」快速开始".to_string();
            return;
        }
        match serde_json::from_str::<Value>(trimmed) {
            Ok(v) => {
                let kind = match &v {
                    Value::Object(m) => format!("Object ({} 个键)", m.len()),
                    Value::Array(a) => format!("Array ({} 项)", a.len()),
                    Value::String(_) => "String".to_string(),
                    Value::Number(_) => "Number".to_string(),
                    Value::Bool(_) => "Bool".to_string(),
                    Value::Null => "Null".to_string(),
                };
                self.status_ok = Some(true);
                self.status_msg = format!("✓ JSON 有效 · {kind} · {} 字节", self.content.len());
            }
            Err(e) => {
                self.status_ok = Some(false);
                self.status_msg = format!(
                    "✗ 第 {} 行 第 {} 列: {}",
                    e.line(),
                    e.column(),
                    e
                );
            }
        }
    }

    fn format_pretty(&mut self, indent: usize, ctx: &mut PluginCtx) {
        match serde_json::from_str::<Value>(self.content.trim()) {
            Ok(v) => {
                let formatted = if indent == 2 {
                    serde_json::to_string_pretty(&v)
                } else {
                    let mut buf = Vec::new();
                    let formatter = serde_json::ser::PrettyFormatter::with_indent(b"    ");
                    let mut ser = serde_json::Serializer::with_formatter(&mut buf, formatter);
                    serde::Serialize::serialize(&v, &mut ser)
                        .map(|()| String::from_utf8(buf).unwrap_or_default())
                };
                match formatted {
                    Ok(s) => {
                        self.content = s;
                        self.validate_now();
                        ctx.toast(format!("已格式化 ({indent} 空格)"));
                    }
                    Err(e) => ctx.toast(format!("格式化失败: {e}")),
                }
            }
            Err(e) => {
                self.validate_now();
                ctx.toast(format!("JSON 语法错误: 第{}行第{}列", e.line(), e.column()));
            }
        }
    }

    fn minify(&mut self, ctx: &mut PluginCtx) {
        match serde_json::from_str::<Value>(self.content.trim()) {
            Ok(v) => {
                if let Ok(s) = serde_json::to_string(&v) {
                    self.content = s;
                    self.validate_now();
                    ctx.toast("已压缩为单行 JSON");
                }
            }
            Err(e) => {
                self.validate_now();
                ctx.toast(format!("JSON 语法错误: 第{}行第{}列", e.line(), e.column()));
            }
        }
    }

    fn sort_keys(&mut self, ctx: &mut PluginCtx) {
        match serde_json::from_str::<Value>(self.content.trim()) {
            Ok(v) => {
                let sorted = sort_value_keys(v);
                if let Ok(s) = serde_json::to_string_pretty(&sorted) {
                    self.content = s;
                    self.validate_now();
                    ctx.toast("已按字典序递归排序全部 Key");
                }
            }
            Err(e) => {
                self.validate_now();
                ctx.toast(format!("JSON 语法错误: 第{}行第{}列", e.line(), e.column()));
            }
        }
    }

    fn escape_string(&mut self, ctx: &mut PluginCtx) {
        if let Ok(escaped) = serde_json::to_string(&self.content) {
            self.content = escaped;
            self.validate_now();
            ctx.toast("已转义为 JSON 字符串");
        }
    }

    fn unescape_string(&mut self, ctx: &mut PluginCtx) {
        let trimmed = self.content.trim();
        let candidate = if trimmed.starts_with('"') && trimmed.ends_with('"') {
            trimmed.to_string()
        } else {
            format!("\"{trimmed}\"")
        };
        match serde_json::from_str::<String>(&candidate) {
            Ok(unescaped) => {
                self.content = unescaped;
                self.validate_now();
                ctx.toast("已反转义");
            }
            Err(e) => ctx.toast(format!("反转义失败: {e}")),
        }
    }
}

impl Default for JsonEditorPlugin {
    fn default() -> Self {
        Self::new()
    }
}

fn sort_value_keys(v: Value) -> Value {
    match v {
        Value::Object(map) => {
            let mut entries: Vec<(String, Value)> = map.into_iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            let mut sorted = Map::new();
            for (k, val) in entries {
                sorted.insert(k, sort_value_keys(val));
            }
            Value::Object(sorted)
        }
        Value::Array(arr) => Value::Array(arr.into_iter().map(sort_value_keys).collect()),
        other => other,
    }
}

impl BuiltinPlugin for JsonEditorPlugin {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: "json-editor",
            name: "JSON 编辑器",
            description: "JSON 格式化、压缩、语法校验（定位行列）、键排序与转义",
            badge: "开发工具",
            keywords: &["json", "json编辑器", "格式化", "format", "pretty"],
            uses_sub_input: false,
            sub_input_placeholder: "",
        }
    }

    fn on_enter(&mut self, initial_query: &str, _ctx: &mut PluginCtx) {
        let trimmed = initial_query.trim();
        if (trimmed.starts_with('{') || trimmed.starts_with('[')) && !trimmed.is_empty() {
            self.content = trimmed.to_string();
        }
        self.validate_now();
    }

    fn ui(&mut self, ui: &mut Ui<'_>, ctx: &mut PluginCtx) {
        // Toolbar
        ui.row()
            .w_fill()
            .px(12)
            .py(8)
            .gap(6)
            .items_center()
            .bg_surface()
            .children(|ui| {
                if ui.button("格式化(2)").primary().small().clicked() {
                    self.format_pretty(2, ctx);
                }
                if ui.button("4空格").outline().small().clicked() {
                    self.format_pretty(4, ctx);
                }
                if ui.button("压缩").outline().small().clicked() {
                    self.minify(ctx);
                }
                if ui.button("键排序").outline().small().clicked() {
                    self.sort_keys(ctx);
                }
                if ui.button("转义").outline().small().clicked() {
                    self.escape_string(ctx);
                }
                if ui.button("反转义").outline().small().clicked() {
                    self.unescape_string(ctx);
                }

                ui.spacer();

                if ui.button("从剪贴板").outline().small().clicked() {
                    if let Some(clip) = ui.clipboard_text() {
                        self.content = clip;
                        self.validate_now();
                        ctx.toast("已从剪贴板导入");
                    } else {
                        ctx.toast("剪贴板中没有文本");
                    }
                }
                if ui.button("复制").outline().small().clicked() {
                    ui.copy_text(&self.content);
                    ctx.toast("已复制 JSON 内容");
                }
                if ui.button("示例").ghost().small().clicked() {
                    self.content = r#"{"app":"cpui-tools","renderer":"CPU","memoryMB":28,"plugins":["pulse-search","remote-desktop","json-editor","screen-recorder","hosts","kill-process"]}"#.to_string();
                    self.format_pretty(2, ctx);
                }
                if ui.button("清空").ghost().small().clicked() {
                    self.content.clear();
                    self.validate_now();
                }
            });

        ui.separator();

        // Main monospace textarea
        let prev_len = self.content.len();
        ui.column().fill().p(10).children(|ui| {
            ui.textarea(&mut self.content)
                .mono()
                .placeholder("在此输入或粘贴 JSON 文本…")
                .w_fill()
                .h_fill();
        });
        if self.content.len() != prev_len {
            self.validate_now();
        }

        ui.separator();

        // Status bar
        ui.row()
            .w_fill()
            .px(14)
            .py(6)
            .gap(10)
            .items_center()
            .bg_surface()
            .children(|ui| {
                let color = match self.status_ok {
                    Some(true) => Color::hex(0x16a34a),
                    Some(false) => Color::hex(0xdc2626),
                    None => ui.theme().muted_foreground,
                };
                ui.text(&self.status_msg).text_sm().text_color(color);
            });
    }
}

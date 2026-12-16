mod codegen;
mod js_filter;

use cpui::{Color, CursorIcon, IconName, Ui};
use launcher_core::db::PluginDb;
use launcher_core::plugin::{BuiltinPlugin, ContentMatcher, PluginCtx, PluginMeta};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::HashSet;

const PLUGIN_ID: &str = "json-editor";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditorView {
    Code,
    Tree,
    Diff,
    Convert,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct JsonTab {
    id: u64,
    title: String,
    content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct JsonWorkspaceStore {
    tabs: Vec<JsonTab>,
    active_tab: usize,
    indent_spaces: usize,
}

impl Default for JsonWorkspaceStore {
    fn default() -> Self {
        Self {
            tabs: vec![JsonTab {
                id: 1,
                title: "Json".to_string(),
                content: "{\n  \n}".to_string(),
            }],
            active_tab: 0,
            indent_spaces: 2,
        }
    }
}

#[derive(Debug, Clone)]
struct TreeRow {
    path: String,
    depth: usize,
    key_label: String,
    value_preview: String,
    value_color: Color,
    is_container: bool,
    collapsed: bool,
    raw_value: String,
}

pub struct JsonEditorPlugin {
    store: JsonWorkspaceStore,
    next_tab_id: u64,
    view: EditorView,

    // Validation & parsed cache
    parsed: Option<Value>,
    status_ok: Option<bool>,
    status_msg: String,
    error_context: Option<String>,
    last_validated_hash: u64,

    // uTools-style bottom `this | JS 过滤` bar
    js_expr: String,
    js_last_expr: String,
    js_result: Option<Result<String, String>>,
    js_preview_open: bool,

    // Tree view collapse set & flattened rows cache
    collapsed_paths: HashSet<String>,
    tree_rows: Vec<TreeRow>,
    tree_dirty: bool,
    tree_search: String,

    // Diff view right-hand JSON
    diff_right: String,
    diff_items: Vec<codegen::DiffItem>,
    diff_error: Option<String>,
    diff_dirty: bool,

    // Convert view (TS / Rust / Go / YAML)
    convert_lang: usize, // 0: TypeScript, 1: Rust, 2: Go, 3: YAML
    convert_output: String,
}

impl JsonEditorPlugin {
    pub fn new() -> Self {
        let db = PluginDb::new(PLUGIN_ID);
        let mut store: JsonWorkspaceStore = db.get_item("workspace").unwrap_or_default();
        if store.tabs.is_empty() {
            store = JsonWorkspaceStore::default();
        }
        if store.active_tab >= store.tabs.len() {
            store.active_tab = 0;
        }
        let next_tab_id = store.tabs.iter().map(|t| t.id).max().unwrap_or(1) + 1;

        let mut this = Self {
            store,
            next_tab_id,
            view: EditorView::Code,
            parsed: None,
            status_ok: None,
            status_msg: "输入或粘贴 JSON 即可自动校验与格式化".to_string(),
            error_context: None,
            last_validated_hash: 0,
            js_expr: String::new(),
            js_last_expr: String::new(),
            js_result: None,
            js_preview_open: false,
            collapsed_paths: HashSet::new(),
            tree_rows: Vec::new(),
            tree_dirty: true,
            tree_search: String::new(),
            diff_right: String::new(),
            diff_items: Vec::new(),
            diff_error: None,
            diff_dirty: true,
            convert_lang: 0,
            convert_output: String::new(),
        };
        this.revalidate_force();
        this
    }

    fn save_workspace(&self) {
        let db = PluginDb::new(PLUGIN_ID);
        let _ = db.set_item("workspace", &self.store);
    }

    fn current_content(&self) -> &str {
        self.store
            .tabs
            .get(self.store.active_tab)
            .map(|t| t.content.as_str())
            .unwrap_or("")
    }

    fn current_content_mut(&mut self) -> &mut String {
        let idx = self.store.active_tab.min(self.store.tabs.len() - 1);
        &mut self.store.tabs[idx].content
    }

    fn add_tab(&mut self, initial: Option<String>) {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let title = format!("Json {}", self.store.tabs.len() + 1);
        self.store.tabs.push(JsonTab {
            id,
            title,
            content: initial.unwrap_or_else(|| "{\n  \n}".to_string()),
        });
        self.store.active_tab = self.store.tabs.len() - 1;
        self.collapsed_paths.clear();
        self.revalidate_force();
        self.save_workspace();
    }

    fn close_tab(&mut self, idx: usize) {
        if self.store.tabs.len() <= 1 {
            self.store.tabs[0].content.clear();
            self.revalidate_force();
            self.save_workspace();
            return;
        }
        self.store.tabs.remove(idx);
        if self.store.active_tab >= self.store.tabs.len() {
            self.store.active_tab = self.store.tabs.len() - 1;
        }
        self.collapsed_paths.clear();
        self.revalidate_force();
        self.save_workspace();
    }

    fn content_hash(s: &str) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        s.hash(&mut h);
        h.finish()
    }

    fn revalidate_if_needed(&mut self) {
        let h = Self::content_hash(self.current_content());
        if h != self.last_validated_hash {
            self.revalidate_force();
        }
    }

    fn revalidate_force(&mut self) {
        let text = self.current_content().to_string();
        self.last_validated_hash = Self::content_hash(&text);
        let trimmed = text.trim();
        self.tree_dirty = true;
        self.diff_dirty = true;

        if trimmed.is_empty() {
            self.parsed = None;
            self.status_ok = None;
            self.error_context = None;
            self.status_msg = "空白内容 · 支持直接粘贴 JSON / 转义字符串".to_string();
            self.js_result = None;
            return;
        }

        match serde_json::from_str::<Value>(trimmed) {
            Ok(v) => {
                let kind = match &v {
                    Value::Object(m) => format!("Object · {} 个键", m.len()),
                    Value::Array(a) => format!("Array · {} 项", a.len()),
                    Value::String(_) => "String".to_string(),
                    Value::Number(_) => "Number".to_string(),
                    Value::Bool(_) => "Bool".to_string(),
                    Value::Null => "Null".to_string(),
                };
                let lines = text.lines().count().max(1);
                self.status_ok = Some(true);
                self.error_context = None;
                self.status_msg = format!("✓ JSON 有效 · {kind} · {lines} 行 · {} B", text.len());
                self.parsed = Some(v);
                self.recompute_js_filter();
                if self.view == EditorView::Convert {
                    self.recompute_convert();
                }
            }
            Err(e) => {
                self.parsed = None;
                self.status_ok = Some(false);
                let line = e.line();
                let col = e.column();
                self.status_msg = format!("✗ 语法错误 第 {line} 行 第 {col} 列: {e}");
                self.error_context = text
                    .lines()
                    .nth(line.saturating_sub(1))
                    .map(|l| format!("L{line}: {}", l.trim()));
                self.js_result = None;
            }
        }
    }

    fn recompute_js_filter(&mut self) {
        self.js_last_expr = self.js_expr.clone();
        let expr = self.js_expr.trim();
        if expr.is_empty() {
            self.js_result = None;
            self.js_preview_open = false;
            return;
        }
        let Some(ref root) = self.parsed else {
            self.js_result = Some(Err("请先输入有效的 JSON 内容".to_string()));
            self.js_preview_open = true;
            return;
        };
        match js_filter::eval_js_filter(root, expr) {
            Ok(v) => {
                let formatted = serde_json::to_string_pretty(&v).unwrap_or_else(|_| v.to_string());
                self.js_result = Some(Ok(formatted));
                self.js_preview_open = true;
            }
            Err(e) => {
                self.js_result = Some(Err(e));
                self.js_preview_open = true;
            }
        }
    }

    fn smart_parse_or_unescape(&self) -> Result<Value, String> {
        let trimmed = self.current_content().trim();
        if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
            // If the root value is a JSON string whose inner content is JSON, unwrap it seamlessly!
            if let Value::String(ref inner) = v {
                let it = inner.trim();
                if (it.starts_with('{') || it.starts_with('['))
                    && let Ok(parsed_inner) = serde_json::from_str::<Value>(it)
                {
                    return Ok(parsed_inner);
                }
            }
            return Ok(v);
        }
        // Try wrapping unquoted escaped JSON string like `{\"a\":1}`
        if trimmed.contains("\\\"") {
            let wrapped = format!("\"{trimmed}\"");
            if let Ok(unescaped) = serde_json::from_str::<String>(&wrapped)
                && let Ok(v) = serde_json::from_str::<Value>(unescaped.trim())
            {
                return Ok(v);
            }
        }
        serde_json::from_str::<Value>(trimmed)
            .map_err(|e| format!("第 {} 行 第 {} 列: {e}", e.line(), e.column()))
    }

    fn format_pretty(&mut self, ctx: &mut PluginCtx) {
        let indent = self.store.indent_spaces;
        match self.smart_parse_or_unescape() {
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
                if let Ok(s) = formatted {
                    *self.current_content_mut() = s;
                    self.revalidate_force();
                    self.save_workspace();
                    ctx.toast(format!("已格式化 ({indent} 空格缩进)"));
                }
            }
            Err(e) => {
                self.revalidate_force();
                ctx.toast(format!("格式化失败 · {e}"));
            }
        }
    }

    fn minify(&mut self, ctx: &mut PluginCtx) {
        match self.smart_parse_or_unescape() {
            Ok(v) => {
                if let Ok(s) = serde_json::to_string(&v) {
                    *self.current_content_mut() = s;
                    self.revalidate_force();
                    self.save_workspace();
                    ctx.toast("已压缩为单行 JSON");
                }
            }
            Err(e) => ctx.toast(format!("压缩失败 · {e}")),
        }
    }

    fn sort_keys(&mut self, descending: bool, ctx: &mut PluginCtx) {
        match self.smart_parse_or_unescape() {
            Ok(v) => {
                let sorted = sort_value_keys(v, descending);
                if let Ok(s) = serde_json::to_string_pretty(&sorted) {
                    *self.current_content_mut() = s;
                    self.revalidate_force();
                    self.save_workspace();
                    ctx.toast(if descending {
                        "已按 Key 降序 (Z→A) 递归排序"
                    } else {
                        "已按 Key 升序 (A→Z) 递归排序"
                    });
                }
            }
            Err(e) => ctx.toast(format!("排序失败 · {e}")),
        }
    }

    fn toggle_escape(&mut self, ctx: &mut PluginCtx) {
        let text = self.current_content().trim().to_string();
        if text.is_empty() {
            return;
        }
        // Smart detect: if it looks escaped, unescape; otherwise escape!
        if (text.starts_with('"') && text.ends_with('"') && text.contains("\\\""))
            || text.contains("\\\"")
        {
            let candidate = if text.starts_with('"') && text.ends_with('"') {
                text
            } else {
                format!("\"{text}\"")
            };
            if let Ok(unescaped) = serde_json::from_str::<String>(&candidate) {
                *self.current_content_mut() = unescaped;
                self.revalidate_force();
                self.save_workspace();
                ctx.toast("已智能去除转义符");
                return;
            }
        }
        if let Ok(escaped) = serde_json::to_string(self.current_content()) {
            *self.current_content_mut() = escaped;
            self.revalidate_force();
            self.save_workspace();
            ctx.toast("已转义为 JSON 字符串");
        }
    }

    fn toggle_unicode(&mut self, ctx: &mut PluginCtx) {
        let cur = self.current_content().to_string();
        if cur.contains("\\u") || cur.contains("\\U") {
            let decoded = codegen::decode_unicode(&cur);
            *self.current_content_mut() = decoded;
            self.revalidate_force();
            self.save_workspace();
            ctx.toast("已将 \\uXXXX Unicode 解码为中文");
        } else {
            let encoded = codegen::encode_unicode(&cur);
            *self.current_content_mut() = encoded;
            self.revalidate_force();
            self.save_workspace();
            ctx.toast("已将非 ASCII 字符编码为 \\uXXXX");
        }
    }

    fn rebuild_tree_rows(&mut self) {
        self.tree_rows.clear();
        self.tree_dirty = false;
        let Some(ref root) = self.parsed else {
            return;
        };
        let search_q = self.tree_search.trim().to_lowercase();
        flatten_tree(
            root,
            "$",
            "root",
            0,
            &self.collapsed_paths,
            &search_q,
            &mut self.tree_rows,
        );
    }

    fn recompute_diff(&mut self) {
        self.diff_dirty = false;
        self.diff_items.clear();
        self.diff_error = None;
        let Some(ref left) = self.parsed else {
            self.diff_error = Some("左侧当前标签 JSON 无效，无法对比".to_string());
            return;
        };
        let rtrim = self.diff_right.trim();
        if rtrim.is_empty() {
            return;
        }
        match serde_json::from_str::<Value>(rtrim) {
            Ok(right) => {
                self.diff_items = codegen::compute_json_diff(left, &right);
            }
            Err(e) => {
                self.diff_error = Some(format!(
                    "右侧对比 JSON 语法错误（第 {} 行 第 {} 列）: {e}",
                    e.line(),
                    e.column()
                ));
            }
        }
    }

    fn recompute_convert(&mut self) {
        let Some(ref val) = self.parsed else {
            self.convert_output = "// 当前标签内容不是有效的 JSON，请先修正语法错误".to_string();
            return;
        };
        self.convert_output = match self.convert_lang {
            0 => codegen::to_typescript(val, "Root"),
            1 => codegen::to_rust_structs(val, "Root"),
            2 => codegen::to_go_structs(val, "Root"),
            _ => codegen::to_yaml(val),
        };
    }

    fn collapse_all_tree(&mut self) {
        self.collapsed_paths.clear();
        if let Some(ref root) = self.parsed {
            collect_container_paths(root, "$", 0, &mut self.collapsed_paths);
        }
        self.tree_dirty = true;
    }
}

impl Default for JsonEditorPlugin {
    fn default() -> Self {
        Self::new()
    }
}

fn sort_value_keys(v: Value, desc: bool) -> Value {
    match v {
        Value::Object(map) => {
            let mut entries: Vec<(String, Value)> = map.into_iter().collect();
            if desc {
                entries.sort_by(|a, b| b.0.cmp(&a.0));
            } else {
                entries.sort_by(|a, b| a.0.cmp(&b.0));
            }
            let mut sorted = Map::new();
            for (k, val) in entries {
                sorted.insert(k, sort_value_keys(val, desc));
            }
            Value::Object(sorted)
        }
        Value::Array(arr) => Value::Array(arr.into_iter().map(|x| sort_value_keys(x, desc)).collect()),
        other => other,
    }
}

fn collect_container_paths(v: &Value, path: &str, depth: usize, set: &mut HashSet<String>) {
    if depth >= 1 {
        match v {
            Value::Object(m) if !m.is_empty() => {
                set.insert(path.to_string());
            }
            Value::Array(a) if !a.is_empty() => {
                set.insert(path.to_string());
            }
            _ => {}
        }
    }
    match v {
        Value::Object(m) => {
            for (k, child) in m {
                collect_container_paths(child, &format!("{path}.{k}"), depth + 1, set);
            }
        }
        Value::Array(a) => {
            for (i, child) in a.iter().enumerate() {
                collect_container_paths(child, &format!("{path}[{i}]"), depth + 1, set);
            }
        }
        _ => {}
    }
}

fn flatten_tree(
    val: &Value,
    path: &str,
    key_label: &str,
    depth: usize,
    collapsed: &HashSet<String>,
    search: &str,
    out: &mut Vec<TreeRow>,
) {
    let is_collapsed = collapsed.contains(path);
    let (is_container, preview, color) = match val {
        Value::Object(m) => (
            true,
            format!("{{ {} keys }}", m.len()),
            Color::hex(0x94a3b8),
        ),
        Value::Array(a) => (
            true,
            format!("[ {} items ]", a.len()),
            Color::hex(0x94a3b8),
        ),
        Value::String(s) => (
            false,
            format!("\"{}\"", truncate_str(s, 72)),
            Color::hex(0x4ade80),
        ),
        Value::Number(n) => (false, n.to_string(), Color::hex(0x38bdf8)),
        Value::Bool(b) => (false, b.to_string(), Color::hex(0xc084fc)),
        Value::Null => (false, "null".to_string(), Color::hex(0x9ca3af)),
    };

    let matches_search = search.is_empty()
        || key_label.to_lowercase().contains(search)
        || preview.to_lowercase().contains(search)
        || path.to_lowercase().contains(search);

    if matches_search || is_container {
        out.push(TreeRow {
            path: path.to_string(),
            depth,
            key_label: key_label.to_string(),
            value_preview: preview,
            value_color: color,
            is_container,
            collapsed: is_collapsed,
            raw_value: serde_json::to_string_pretty(val).unwrap_or_default(),
        });
    }

    if is_container && !is_collapsed {
        match val {
            Value::Object(m) => {
                for (k, child) in m {
                    flatten_tree(
                        child,
                        &format!("{path}.{k}"),
                        k,
                        depth + 1,
                        collapsed,
                        search,
                        out,
                    );
                }
            }
            Value::Array(a) => {
                for (i, child) in a.iter().enumerate() {
                    flatten_tree(
                        child,
                        &format!("{path}[{i}]"),
                        &format!("[{i}]"),
                        depth + 1,
                        collapsed,
                        search,
                        out,
                    );
                }
            }
            _ => {}
        }
    }
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

impl BuiltinPlugin for JsonEditorPlugin {
    fn meta(&self) -> PluginMeta {
        PluginMeta {
            id: PLUGIN_ID,
            name: "JSON 编辑器",
            description: "多标签、JS 过滤求值、可折叠树形视图、JSON 对比与 TS/Rust/Go/YAML 转换",
            badge: "开发工具",
            version: "0.2.0",
            author: "RTools",
            keywords: &[
                "json",
                "json编辑器",
                "json格式化",
                "格式化",
                "format",
                "pretty",
                "diff",
            ],
            matchers: &[ContentMatcher::JsonPayload],
            uses_sub_input: false,
            sub_input_placeholder: "",
        }
    }

    fn on_enter(&mut self, initial_query: &str, ctx: &mut PluginCtx) {
        let trimmed = initial_query.trim();
        if !trimmed.is_empty()
            && (trimmed.starts_with('{')
                || trimmed.starts_with('[')
                || trimmed.starts_with("\"{\\"))
        {
            if let Ok(v) = serde_json::from_str::<Value>(trimmed)
                && let Ok(pretty) = serde_json::to_string_pretty(&v)
            {
                *self.current_content_mut() = pretty;
            } else {
                *self.current_content_mut() = trimmed.to_string();
            }
            self.revalidate_force();
            self.save_workspace();
            ctx.toast("已自动识别并载入 JSON 内容");
        }
    }

    fn on_exit(&mut self) {
        self.save_workspace();
    }

    fn ui(&mut self, ui: &mut Ui<'_>, ctx: &mut PluginCtx) {
        let t = ui.theme();

        // 1. Top uTools-style Multi-Tab + View Switcher Bar
        let mut switch_tab: Option<usize> = None;
        let mut close_tab_idx: Option<usize> = None;
        let mut add_new_tab = false;

        ui.row()
            .w_fill()
            .px(10)
            .py(6)
            .gap(6)
            .items_center()
            .bg(t.surface)
            .children(|ui| {
                for (i, tab) in self.store.tabs.iter().enumerate() {
                    let is_active = i == self.store.active_tab;
                    let mut pill = ui
                        .row()
                        .px(8)
                        .py(4)
                        .gap(6)
                        .rounded_md()
                        .items_center();
                    if is_active {
                        pill = pill
                            .bg(t.background)
                            .border(1.0, t.accent.alpha(0.55));
                    } else {
                        pill = pill.hover(|s| s.bg(t.muted));
                    }
                    let (_, resp) = pill.children_with_response(|ui| {
                        ui.text(&tab.title)
                            .text_sm()
                            .font_medium()
                            .text_color(if is_active { t.foreground } else { t.muted_foreground });
                        if self.store.tabs.len() > 1 {
                            let x_btn = ui.button("×").ghost().small().response();
                            if x_btn.clicked() {
                                close_tab_idx = Some(i);
                            }
                        }
                    });
                    if resp.hovered() {
                        ui.set_cursor(CursorIcon::Pointer);
                    }
                    if resp.clicked() && close_tab_idx.is_none() {
                        switch_tab = Some(i);
                    }
                }

                let plus_resp = ui
                    .button("+")
                    .ghost()
                    .small()
                    .tooltip("新建 JSON 标签页")
                    .response();
                if plus_resp.hovered() {
                    ui.set_cursor(CursorIcon::Pointer);
                }
                if plus_resp.clicked() {
                    add_new_tab = true;
                }

                ui.spacer();

                // View mode segmented buttons: 代码 / 树形 / 对比 / 代码生成
                let views = [
                    (EditorView::Code, "代码"),
                    (EditorView::Tree, "树形"),
                    (EditorView::Diff, "对比"),
                    (EditorView::Convert, "转换"),
                ];
                for (v, label) in views {
                    let btn = ui.button(label).small();
                    let clicked = if self.view == v {
                        btn.primary().clicked()
                    } else {
                        btn.outline().clicked()
                    };
                    if clicked {
                        self.view = v;
                        if v == EditorView::Tree {
                            self.tree_dirty = true;
                        } else if v == EditorView::Diff {
                            self.diff_dirty = true;
                        } else if v == EditorView::Convert {
                            self.recompute_convert();
                        }
                    }
                }
            });

        if let Some(ci) = close_tab_idx {
            self.close_tab(ci);
        } else if let Some(si) = switch_tab
            && si != self.store.active_tab
        {
            self.store.active_tab = si;
            self.collapsed_paths.clear();
            self.revalidate_force();
            self.save_workspace();
        }
        if add_new_tab {
            self.add_tab(None);
        }

        ui.separator();

        // 2. Main Body according to active view
        match self.view {
            EditorView::Code => self.render_code_view(ui, ctx),
            EditorView::Tree => self.render_tree_view(ui, ctx),
            EditorView::Diff => self.render_diff_view(ui, ctx),
            EditorView::Convert => self.render_convert_view(ui, ctx),
        }

        // 3. Optional live JS filter preview drawer (appears when user types into bottom `this` bar)
        if self.js_preview_open
            && let Some(ref res) = self.js_result.clone()
        {
            ui.separator();
            ui.column()
                .w_fill()
                .h(145)
                .px(12)
                .py(6)
                .gap(4)
                .bg(t.surface)
                .children(|ui| {
                    ui.row().w_fill().items_center().gap(8).children(|ui| {
                        ui.text("JS 过滤实时结果").text_sm().font_semibold();
                        ui.spacer();
                        if let Ok(ok_str) = res {
                            if ui.button("复制结果").outline().small().clicked() {
                                ui.copy_text(ok_str);
                                ctx.toast("已复制 JS 过滤结果");
                            }
                            if ui.button("应用到编辑器").primary().small().clicked() {
                                *self.current_content_mut() = ok_str.clone();
                                self.js_expr.clear();
                                self.js_last_expr.clear();
                                self.js_result = None;
                                self.js_preview_open = false;
                                self.revalidate_force();
                                self.save_workspace();
                                ctx.toast("已将过滤结果应用到当前标签");
                            }
                        }
                        if ui.button("收起").ghost().small().clicked() {
                            self.js_preview_open = false;
                        }
                    });
                    match res {
                        Ok(ok_str) => {
                            let mut preview = ok_str.clone();
                            ui.textarea(&mut preview)
                                .mono()
                                .read_only()
                                .w_fill()
                                .h_fill();
                        }
                        Err(err) => {
                            ui.text(format_args!("✗ {err}"))
                                .text_sm()
                                .text_color(Color::hex(0xf87171));
                        }
                    }
                });
        }

        ui.separator();

        // 4. Bottom uTools-style `this | JS 过滤` + Compact Icon Toolbar (mirroring screenshot 2!)
        ui.row()
            .w_fill()
            .h(40)
            .px(8)
            .gap(6)
            .items_center()
            .bg(t.surface)
            .children(|ui| {
                // `this` badge pill
                ui.row()
                    .px(8)
                    .py(4)
                    .rounded_sm()
                    .bg(t.background)
                    .items_center()
                    .children(|ui| {
                        ui.text("this")
                            .text_sm()
                            .font_semibold()
                            .text_color(t.muted_foreground);
                    });

                // Live JS Filter input
                let prev_expr = self.js_expr.clone();
                ui.text_input(&mut self.js_expr)
                    .placeholder(r#"JS 过滤; 示例 ".key.subkey"、"[0][1]"、".filter(x=>x.ok)"、".map(x=>x.val)""#)
                    .small()
                    .w_fill();
                if self.js_expr != prev_expr {
                    self.recompute_js_filter();
                }

                // Compact uTools-style action buttons on right
                if ui
                    .button("{ }")
                    .ghost()
                    .small()
                    .tooltip(format!(
                        "格式化 JSON（当前 {} 空格缩进）",
                        self.store.indent_spaces
                    ))
                    .clicked()
                {
                    self.format_pretty(ctx);
                }
                if ui
                    .button(if self.store.indent_spaces == 2 { "2sp" } else { "4sp" })
                    .ghost()
                    .small()
                    .tooltip("切换 2 空格 / 4 空格缩进")
                    .clicked()
                {
                    self.store.indent_spaces = if self.store.indent_spaces == 2 { 4 } else { 2 };
                    self.format_pretty(ctx);
                }
                if ui
                    .button("><")
                    .ghost()
                    .small()
                    .tooltip("压缩为单行")
                    .clicked()
                {
                    self.minify(ctx);
                }
                if ui
                    .button("⇅")
                    .ghost()
                    .small()
                    .tooltip("按 Key 字典序递归排序")
                    .clicked()
                {
                    self.sort_keys(false, ctx);
                }
                if ui
                    .button("\\\"")
                    .ghost()
                    .small()
                    .tooltip("智能转义 / 去除转义")
                    .clicked()
                {
                    self.toggle_escape(ctx);
                }
                if ui
                    .button("\\u")
                    .ghost()
                    .small()
                    .tooltip("Unicode (\\uXXXX) 与中文互转")
                    .clicked()
                {
                    self.toggle_unicode(ctx);
                }
                if ui
                    .button("粘贴")
                    .ghost()
                    .small()
                    .tooltip("从剪贴板导入并自动格式化")
                    .clicked()
                {
                    if let Some(clip) = ui.clipboard_text() {
                        *self.current_content_mut() = clip;
                        self.format_pretty(ctx);
                    } else {
                        ctx.toast("剪贴板中没有文本");
                    }
                }
                if ui
                    .button("")
                    .icon(IconName::Copy)
                    .icon_only()
                    .ghost()
                    .small()
                    .tooltip("复制当前 JSON 内容")
                    .clicked()
                {
                    ui.copy_text(self.current_content());
                    ctx.toast("已复制 JSON 到剪贴板");
                }
                if ui
                    .button("示例")
                    .ghost()
                    .small()
                    .tooltip("载入示例 JSON")
                    .clicked()
                {
                    *self.current_content_mut() = r#"{"app":"RTools","version":"0.2.0","renderer":"CPU (0 VRAM)","users":[{"id":1,"name":"Alice","age":28,"active":true},{"id":2,"name":"Bob","age":16,"active":false},{"id":3,"name":"Charlie","age":32,"active":true}],"sync":{"protocol":"uTools-db","cloudReady":true}}"#.to_string();
                    self.format_pretty(ctx);
                }
            });
    }
}

impl JsonEditorPlugin {
    fn render_code_view(&mut self, ui: &mut Ui<'_>, _ctx: &mut PluginCtx) {
        let t = ui.theme();
        let status_color = match self.status_ok {
            Some(true) => Color::hex(0x22c55e),
            Some(false) => Color::hex(0xef4444),
            None => t.muted_foreground,
        };

        // Main monospace code editor
        let idx = self.store.active_tab.min(self.store.tabs.len() - 1);
        let prev_len = self.store.tabs[idx].content.len();
        ui.column().fill().px(10).pt(8).pb(4).gap(4).children(|ui| {
            ui.textarea(&mut self.store.tabs[idx].content)
                .mono()
                .placeholder("在此输入或粘贴 JSON 文本（支持转义字符串自动识别）…")
                .w_fill()
                .h_fill();

            // Compact inline status line
            ui.row().w_fill().px(4).gap(10).items_center().children(|ui| {
                ui.text(&self.status_msg).text_sm().text_color(status_color);
                if let Some(ref err_line) = self.error_context {
                    ui.text(err_line)
                        .text_sm()
                        .text_color(Color::hex(0xf87171))
                        .truncate();
                }
                ui.spacer();
                if ui.button("清空").ghost().small().clicked() {
                    self.store.tabs[idx].content.clear();
                }
            });
        });

        if self.store.tabs[idx].content.len() != prev_len {
            self.revalidate_if_needed();
        } else {
            // Also catch same-length edits
            self.revalidate_if_needed();
        }
    }

    fn render_tree_view(&mut self, ui: &mut Ui<'_>, ctx: &mut PluginCtx) {
        let t = ui.theme();
        if self.tree_dirty {
            self.rebuild_tree_rows();
        }

        // Tree toolbar
        ui.row()
            .w_fill()
            .px(12)
            .py(6)
            .gap(8)
            .items_center()
            .bg(t.background)
            .children(|ui| {
                let prev = self.tree_search.clone();
                ui.text_input(&mut self.tree_search)
                    .placeholder("搜索 Key / Value / JSONPath…")
                    .small()
                    .w(240);
                if self.tree_search != prev {
                    self.tree_dirty = true;
                }
                if ui.button("全部展开").outline().small().clicked() {
                    self.collapsed_paths.clear();
                    self.tree_dirty = true;
                }
                if ui.button("全部折叠").outline().small().clicked() {
                    self.collapse_all_tree();
                }
                ui.spacer();
                ui.text(format_args!("共 {} 个可见节点", self.tree_rows.len()))
                    .text_sm()
                    .muted();
            });

        ui.separator();

        if self.parsed.is_none() {
            ui.column()
                .fill()
                .p(28)
                .items_center()
                .children(|ui| {
                    ui.text("当前 JSON 存在语法错误或为空，无法生成树形视图")
                        .muted();
                });
            return;
        }

        let rows = self.tree_rows.clone();
        let mut toggle_path: Option<String> = None;
        let mut copy_path_str: Option<String> = None;
        let mut copy_val_str: Option<String> = None;

        ui.list(rows.len()).row_height(30).fill().show(|ui, i| {
            let row = &rows[i];
            let indent_px = (row.depth as f32 * 18.0).min(240.0);
            let row_bg = if i % 2 == 1 {
                t.background.mix(t.foreground, 0.02)
            } else {
                t.background
            };
            ui.row()
                .fill()
                .pl(12.0 + indent_px)
                .pr(10)
                .gap(6)
                .items_center()
                .bg(row_bg)
                .children(|ui| {
                    if row.is_container {
                        let arrow = if row.collapsed { "▸" } else { "▾" };
                        let btn = ui.button(arrow).ghost().small().w(24).response();
                        if btn.hovered() {
                            ui.set_cursor(CursorIcon::Pointer);
                        }
                        if btn.clicked() {
                            toggle_path = Some(row.path.clone());
                        }
                    } else {
                        ui.row().w(24).children(|_| {});
                    }

                    ui.text(&row.key_label)
                        .text_sm()
                        .font_semibold()
                        .text_color(if t.is_dark() {
                            Color::hex(0x93c5fd)
                        } else {
                            Color::hex(0x1d4ed8)
                        });
                    ui.text(":").text_sm().muted();
                    ui.text(&row.value_preview)
                        .text_sm()
                        .text_color(row.value_color)
                        .w_fill()
                        .truncate();

                    if ui.button("路径").ghost().small().tooltip(&row.path).clicked() {
                        copy_path_str = Some(row.path.clone());
                    }
                    if ui.button("复制值").ghost().small().clicked() {
                        copy_val_str = Some(row.raw_value.clone());
                    }
                });
        });

        if let Some(p) = toggle_path {
            if !self.collapsed_paths.remove(&p) {
                self.collapsed_paths.insert(p);
            }
            self.tree_dirty = true;
        }
        if let Some(p) = copy_path_str {
            let js_path = p.strip_prefix('$').unwrap_or(&p);
            ui.copy_text(js_path);
            ctx.toast(format!("已复制路径: {js_path}"));
        }
        if let Some(v) = copy_val_str {
            ui.copy_text(&v);
            ctx.toast("已复制节点 JSON 值");
        }
    }

    fn render_diff_view(&mut self, ui: &mut Ui<'_>, ctx: &mut PluginCtx) {
        let t = ui.theme();
        if self.diff_dirty {
            self.recompute_diff();
        }

        ui.row().fill().p(10).gap(10).children(|ui| {
            // Left column: Right-side comparison JSON input
            ui.column().w(340).h_fill().gap(6).children(|ui| {
                ui.row().w_fill().items_center().gap(6).children(|ui| {
                    ui.text("对比目标 JSON (右侧)").text_sm().font_semibold();
                    ui.spacer();
                    if ui.button("粘贴").outline().small().clicked() {
                        if let Some(c) = ui.clipboard_text() {
                            self.diff_right = c;
                            self.diff_dirty = true;
                            ctx.toast("已粘贴对比 JSON");
                        }
                    }
                    if ui.button("同步左侧").ghost().small().clicked() {
                        self.diff_right = self.current_content().to_string();
                        self.diff_dirty = true;
                    }
                });
                let prev = self.diff_right.clone();
                ui.textarea(&mut self.diff_right)
                    .mono()
                    .placeholder("在此粘贴待对比的第二份 JSON…")
                    .w_fill()
                    .h_fill();
                if self.diff_right != prev {
                    self.diff_dirty = true;
                }
            });

            ui.vertical_separator();

            // Right column: Structured Diff Result
            ui.column().fill().gap(6).children(|ui| {
                ui.row().w_fill().items_center().gap(8).children(|ui| {
                    ui.text("结构化差异结果").text_sm().font_semibold();
                    if self.diff_error.is_none() && !self.diff_right.trim().is_empty() {
                        if self.diff_items.is_empty() {
                            ui.badge("✓ 两份 JSON 完全一致").success();
                        } else {
                            ui.badge(format_args!("共 {} 处差异", self.diff_items.len()))
                                .primary();
                        }
                    }
                });

                if let Some(ref err) = self.diff_error {
                    ui.text(err).text_sm().text_color(Color::hex(0xef4444));
                } else if self.diff_right.trim().is_empty() {
                    ui.text("请在左侧输入框粘贴另一份 JSON，即可实时逐字段比对差异")
                        .text_sm()
                        .muted();
                } else if self.diff_items.is_empty() {
                    ui.text("✓ 结构与所有字段值均完全相同（忽略空格与键顺序）")
                        .text_sm()
                        .text_color(Color::hex(0x22c55e));
                } else {
                    let diffs = self.diff_items.clone();
                    ui.list(diffs.len()).row_height(48).fill().show(|ui, i| {
                        let d = &diffs[i];
                        let (tag, col) = match d.kind {
                            codegen::DiffKind::Added => ("+ 新增", Color::hex(0x22c55e)),
                            codegen::DiffKind::Removed => ("- 删除", Color::hex(0xef4444)),
                            codegen::DiffKind::Changed => ("~ 修改", Color::hex(0xf59e0b)),
                        };
                        ui.column()
                            .fill()
                            .px(8)
                            .py(4)
                            .gap(2)
                            .bg(if i % 2 == 1 {
                                t.surface
                            } else {
                                t.background
                            })
                            .children(|ui| {
                                ui.row().w_fill().gap(8).items_center().children(|ui| {
                                    ui.text(tag).text_sm().font_semibold().text_color(col);
                                    ui.text(&d.path).text_sm().font_medium().truncate();
                                });
                                ui.text(format_args!("{}  →  {}", d.left, d.right))
                                    .text_sm()
                                    .muted()
                                    .truncate();
                            });
                    });
                }
            });
        });
    }

    fn render_convert_view(&mut self, ui: &mut Ui<'_>, ctx: &mut PluginCtx) {
        let t = ui.theme();
        ui.row()
            .w_fill()
            .px(12)
            .py(8)
            .gap(8)
            .items_center()
            .bg(t.background)
            .children(|ui| {
                ui.text("目标格式:").text_sm().muted();
                let langs = [
                    (0usize, "TypeScript Interface"),
                    (1usize, "Rust Struct (serde)"),
                    (2usize, "Go Struct"),
                    (3usize, "YAML"),
                ];
                for (id, label) in langs {
                    let btn = ui.button(label).small();
                    let clicked = if self.convert_lang == id {
                        btn.primary().clicked()
                    } else {
                        btn.outline().clicked()
                    };
                    if clicked {
                        self.convert_lang = id;
                        self.recompute_convert();
                    }
                }
                ui.spacer();
                if ui.button("复制生成代码").primary().small().clicked() {
                    ui.copy_text(&self.convert_output);
                    ctx.toast("已复制转换结果");
                }
            });
        ui.separator();
        ui.column().fill().p(10).children(|ui| {
            let mut out = self.convert_output.clone();
            ui.textarea(&mut out).mono().read_only().w_fill().h_fill();
        });
    }
}

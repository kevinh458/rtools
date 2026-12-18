//! Native CPUI renderer for lightweight `mode: "panel"` plugins.
//!
//! All high-frequency UI interactions (virtual list scrolling, hover states, local text input
//! and textarea editing) run natively at 60/120fps inside RTools' single CPUI instance with
//! zero per-frame IPC overhead.

use cpui::{Align, Color, CursorIcon, IconName, Key, Shortcut, Theme, Ui};
use launcher_core::icon_util;
use launcher_core::panel::{
    AlignMode, BadgeVariant, ButtonVariant, HostToPanelMsg, NodeStyle, PanelNode, PanelView,
};
use std::collections::{HashMap, HashSet};

/// Maintains host-local input buffers so typing into plugin `TextInput` / `TextArea` fields is
/// instant and 100% lag-free, syncing cleanly whenever the plugin bumps an input's `rev`.
#[derive(Default)]
pub struct PanelUiState {
    input_buffers: HashMap<String, (u64, String)>,
    last_dark_mode: Option<bool>,
}

impl PanelUiState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn new_with_dark_mode(initial_dark: bool) -> Self {
        Self {
            input_buffers: HashMap::new(),
            last_dark_mode: Some(initial_dark),
        }
    }

    pub fn reset(&mut self) {
        self.input_buffers.clear();
        self.last_dark_mode = None;
    }

    pub fn reset_with_dark_mode(&mut self, initial_dark: bool) {
        self.input_buffers.clear();
        self.last_dark_mode = Some(initial_dark);
    }

    /// Intercepts navigation keys declared in `view.capture_keys` BEFORE the top sub-input consumes them.
    /// Modified shortcuts (e.g. `"Ctrl+Enter"`) are always checked before bare keys (e.g. `"Enter"`)
    /// regardless of declaration order so a bare `"Enter"` can never steal `"Ctrl+Enter"`.
    pub fn capture_pre_input_keys(ui: &mut Ui<'_>, view: &PanelView, out: &mut Vec<HostToPanelMsg>) {
        // Pass 1: Modified key combinations first.
        for spec in &view.capture_keys {
            if !spec.contains('+') {
                continue;
            }
            if spec.as_str() == "Ctrl+Enter"
                && ui.shortcut_pressed(Shortcut::command(Key::Enter))
            {
                ui.take_key(Key::Enter);
                out.push(HostToPanelMsg::Key {
                    key: "Enter".into(),
                    ctrl: true,
                    shift: false,
                    alt: false,
                });
            }
        }

        // Pass 2: Bare keys after modified combos have had priority.
        for spec in &view.capture_keys {
            if spec.contains('+') {
                continue;
            }
            match spec.as_str() {
                "Tab" if ui.take_key(Key::Tab) => {
                    out.push(HostToPanelMsg::Key {
                        key: "Tab".into(),
                        ctrl: false,
                        shift: false,
                        alt: false,
                    });
                }
                "Down" if ui.take_key(Key::Down) => {
                    out.push(HostToPanelMsg::Key {
                        key: "Down".into(),
                        ctrl: false,
                        shift: false,
                        alt: false,
                    });
                }
                "Up" if ui.take_key(Key::Up) => {
                    out.push(HostToPanelMsg::Key {
                        key: "Up".into(),
                        ctrl: false,
                        shift: false,
                        alt: false,
                    });
                }
                "PageDown" if ui.take_key(Key::PageDown) => {
                    out.push(HostToPanelMsg::Key {
                        key: "PageDown".into(),
                        ctrl: false,
                        shift: false,
                        alt: false,
                    });
                }
                "PageUp" if ui.take_key(Key::PageUp) => {
                    out.push(HostToPanelMsg::Key {
                        key: "PageUp".into(),
                        ctrl: false,
                        shift: false,
                        alt: false,
                    });
                }
                "Enter" if ui.take_key(Key::Enter) => {
                    out.push(HostToPanelMsg::Key {
                        key: "Enter".into(),
                        ctrl: false,
                        shift: false,
                        alt: false,
                    });
                }
                _ => {}
            }
        }
    }

    /// Renders `view` natively using CPUI and collects outgoing events to send over IPC.
    pub fn render(
        &mut self,
        ui: &mut Ui<'_>,
        view: &PanelView,
        out: &mut Vec<HostToPanelMsg>,
    ) {
        let dark = ui.theme().is_dark();
        if self.last_dark_mode.is_some_and(|prev| prev != dark) {
            out.push(HostToPanelMsg::ThemeChange { dark_mode: dark });
        }
        self.last_dark_mode = Some(dark);

        let dropped = ui.dropped_files();
        if !dropped.is_empty() {
            let paths = dropped
                .iter()
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            out.push(HostToPanelMsg::DropFiles { paths });
        }

        let mut seen_inputs = HashSet::new();
        self.render_node(ui, &view.root, out, &mut seen_inputs);
        self.input_buffers.retain(|k, _| seen_inputs.contains(k));
    }

    fn render_node(
        &mut self,
        ui: &mut Ui<'_>,
        node: &PanelNode,
        out: &mut Vec<HostToPanelMsg>,
        seen_inputs: &mut HashSet<String>,
    ) {
        let t = ui.theme();
        match node {
            PanelNode::Row {
                style,
                children,
                click_action,
                click_value,
            } => {
                let mut row = ui.row();
                row = apply_style(row, style, &t);
                if let Some(action_id) = click_action {
                    let before_len = out.len();
                    let (_, resp) = row.children_with_response(|ui| {
                        for child in children {
                            self.render_node(ui, child, out, seen_inputs);
                        }
                    });
                    if resp.hovered() {
                        ui.set_cursor(CursorIcon::Pointer);
                    }
                    // Only trigger row click if no nested button already emitted an event.
                    if resp.clicked() && out.len() == before_len {
                        out.push(HostToPanelMsg::Action {
                            id: action_id.clone(),
                            value: click_value.clone(),
                        });
                    }
                } else {
                    row.children(|ui| {
                        for child in children {
                            self.render_node(ui, child, out, seen_inputs);
                        }
                    });
                }
            }
            PanelNode::Column { style, children } => {
                let mut col = ui.column();
                col = apply_style(col, style, &t);
                col.children(|ui| {
                    for child in children {
                        self.render_node(ui, child, out, seen_inputs);
                    }
                });
            }
            PanelNode::Flow {
                gap,
                w_fill,
                children,
            } => {
                let mut flow = ui.flow();
                if *w_fill {
                    flow = flow.w_fill();
                }
                if let Some(g) = gap {
                    flow = flow.gap(*g);
                }
                flow.children(|ui| {
                    for child in children {
                        self.render_node(ui, child, out, seen_inputs);
                    }
                });
            }
            PanelNode::Scroll { fill, child } => {
                let mut scroll = ui.scroll();
                if *fill {
                    scroll = scroll.fill();
                }
                scroll.children(|ui| {
                    self.render_node(ui, child, out, seen_inputs);
                });
            }
            PanelNode::List {
                row_height,
                fill,
                items,
            } => {
                let mut list = ui.list(items.len()).row_height(*row_height);
                if *fill {
                    list = list.fill();
                }
                list.show(|ui, idx| {
                    if let Some(item) = items.get(idx) {
                        self.render_node(ui, item, out, seen_inputs);
                    }
                });
            }
            PanelNode::Text {
                text,
                sm,
                semibold,
                medium,
                muted,
                mono,
                truncate,
                color,
                align,
                w,
                w_fill,
            } => {
                let mut tx = ui.text(text);
                if *sm {
                    tx = tx.text_sm();
                }
                if *semibold {
                    tx = tx.font_semibold();
                } else if *medium {
                    tx = tx.font_medium();
                }
                if *muted {
                    tx = tx.muted();
                }
                if *mono {
                    tx = tx.mono();
                }
                if *truncate {
                    tx = tx.truncate();
                }
                if let Some(c) = color.as_deref().and_then(|s| resolve_color(s, &t)) {
                    tx = tx.text_color(c);
                }
                if let Some(a) = align {
                    tx = tx.text_align(match a {
                        AlignMode::Start => Align::Start,
                        AlignMode::Center => Align::Center,
                        AlignMode::End => Align::End,
                    });
                }
                if let Some(width) = w {
                    tx = tx.w(*width);
                }
                if *w_fill {
                    tx = tx.w_fill();
                }
                let _ = tx;
            }
            PanelNode::Badge {
                text,
                variant,
                close_action,
            } => {
                let mut b = ui.badge(text);
                b = match variant {
                    BadgeVariant::Default => b,
                    BadgeVariant::Primary => b.primary(),
                    BadgeVariant::Success => b.success(),
                    BadgeVariant::Danger => b.danger(),
                };
                if let Some(act_id) = close_action {
                    if b.closable().closed() {
                        out.push(HostToPanelMsg::Action {
                            id: act_id.clone(),
                            value: None,
                        });
                    }
                }
            }
            PanelNode::Button {
                id,
                label,
                value,
                variant,
                small,
                w,
                h,
                w_fill,
                bg,
                hover_bg,
                text_color,
                disabled,
            } => {
                if *variant == ButtonVariant::Custom {
                    let fill_bg = bg
                        .as_deref()
                        .and_then(|s| resolve_color(s, &t))
                        .unwrap_or(t.accent);
                    let hov = hover_bg
                        .as_deref()
                        .and_then(|s| resolve_color(s, &t))
                        .unwrap_or(fill_bg);
                    let fg = text_color
                        .as_deref()
                        .and_then(|s| resolve_color(s, &t))
                        .unwrap_or(Color::hex(0xffffff));

                    let mut box_row = ui
                        .row()
                        .rounded_sm()
                        .bg(fill_bg)
                        .hover(|s| s.bg(hov))
                        .justify_center()
                        .items_center();
                    if let Some(width) = w {
                        box_row = box_row.w(*width);
                    }
                    if let Some(height) = h {
                        box_row = box_row.h(*height);
                    }
                    if *w_fill {
                        box_row = box_row.w_fill();
                    }
                    let (_, resp) = box_row.children_with_response(|ui| {
                        let mut tx = ui.text(label).font_medium().text_color(fg);
                        if *small {
                            tx = tx.text_sm();
                        }
                        let _ = tx;
                    });
                    if resp.hovered() && !*disabled {
                        ui.set_cursor(CursorIcon::Pointer);
                    }
                    if resp.clicked() && !*disabled {
                        out.push(HostToPanelMsg::Action {
                            id: id.clone(),
                            value: value.clone(),
                        });
                    }
                } else {
                    let mut btn = ui.button(label);
                    btn = match variant {
                        ButtonVariant::Primary => btn.primary(),
                        ButtonVariant::Outline => btn.outline(),
                        ButtonVariant::Ghost => btn.ghost(),
                        ButtonVariant::Danger => btn.danger(),
                        ButtonVariant::Custom => btn,
                    };
                    if *small {
                        btn = btn.small();
                    }
                    if let Some(width) = w {
                        btn = btn.w(*width);
                    }
                    if *w_fill {
                        btn = btn.w_fill();
                    }
                    if *disabled {
                        btn = btn.disabled(true);
                    }
                    if btn.clicked() {
                        out.push(HostToPanelMsg::Action {
                            id: id.clone(),
                            value: value.clone(),
                        });
                    }
                }
            }
            PanelNode::Checkbox {
                id,
                checked,
                label,
                value,
            } => {
                let mut cur = *checked;
                ui.checkbox(&mut cur, label);
                if cur != *checked {
                    out.push(HostToPanelMsg::Action {
                        id: id.clone(),
                        value: Some(match value {
                            Some(v) => format!("{v}:{}", if cur { "1" } else { "0" }),
                            None => if cur { "1" } else { "0" }.to_string(),
                        }),
                    });
                }
            }
            PanelNode::Select {
                id,
                selected,
                options,
                small,
                w,
            } => {
                let mut cur = *selected;
                let opts: Vec<(usize, &str)> = options
                    .iter()
                    .enumerate()
                    .map(|(i, s)| (i, s.as_str()))
                    .collect();
                let mut sel = ui.select(&mut cur, &opts);
                if *small {
                    sel = sel.small();
                }
                if let Some(width) = w {
                    sel = sel.w(*width);
                }
                drop(sel);
                if cur != *selected {
                    out.push(HostToPanelMsg::InputChange {
                        id: id.clone(),
                        value: cur.to_string(),
                    });
                }
            }
            PanelNode::TextInput {
                id,
                value,
                rev,
                placeholder,
                password,
                revealable,
                small,
                w,
                w_fill,
            } => {
                seen_inputs.insert(id.clone());
                let entry = self
                    .input_buffers
                    .entry(id.clone())
                    .or_insert_with(|| (*rev, value.clone()));
                if *rev != entry.0 {
                    entry.0 = *rev;
                    entry.1 = value.clone();
                }
                let before = entry.1.clone();
                let mut inp = ui.text_input(&mut entry.1);
                if !placeholder.is_empty() {
                    inp = inp.placeholder(placeholder);
                }
                if *password {
                    inp = inp.password();
                }
                if *revealable {
                    inp = inp.revealable();
                }
                if *small {
                    inp = inp.small();
                }
                if let Some(width) = w {
                    inp = inp.w(*width);
                }
                if *w_fill {
                    inp = inp.w_fill();
                }
                drop(inp);
                if entry.1 != before {
                    out.push(HostToPanelMsg::InputChange {
                        id: id.clone(),
                        value: entry.1.clone(),
                    });
                }
            }
            PanelNode::TextArea {
                id,
                value,
                rev,
                placeholder,
                mono,
                read_only,
                w_fill,
                h_fill,
            } => {
                seen_inputs.insert(id.clone());
                let entry = self
                    .input_buffers
                    .entry(id.clone())
                    .or_insert_with(|| (*rev, value.clone()));
                if *read_only {
                    if entry.1 != *value {
                        entry.1 = value.clone();
                    }
                    entry.0 = *rev;
                } else if *rev != entry.0 {
                    entry.0 = *rev;
                    entry.1 = value.clone();
                }
                let before = entry.1.clone();
                let mut ta = ui.textarea(&mut entry.1);
                if !placeholder.is_empty() {
                    ta = ta.placeholder(placeholder);
                }
                if *mono {
                    ta = ta.mono();
                }
                if *read_only {
                    ta = ta.read_only();
                }
                if *w_fill {
                    ta = ta.w_fill();
                }
                if *h_fill {
                    ta = ta.h_fill();
                }
                drop(ta);
                if !*read_only && entry.1 != before {
                    out.push(HostToPanelMsg::InputChange {
                        id: id.clone(),
                        value: entry.1.clone(),
                    });
                }
            }
            PanelNode::FileIcon { path, is_dir, size } => {
                if let Some(bmp) = icon_util::get_file_icon_fast(path, *is_dir) {
                    ui.image(&bmp).size(*size, *size);
                } else if *is_dir {
                    ui.icon(IconName::Folder)
                        .size((*size - 2.0).max(12.0))
                        .text_color(Color::hex(0xf59e0b));
                } else {
                    ui.icon(IconName::File)
                        .size((*size - 2.0).max(12.0))
                        .text_color(Color::hex(0x94a3b8));
                }
            }
            PanelNode::Kbd { text } => {
                ui.kbd(text);
            }
            PanelNode::Spinner => {
                ui.spinner();
            }
            PanelNode::Separator { vertical } => {
                if *vertical {
                    ui.vertical_separator();
                } else {
                    ui.separator();
                }
            }
            PanelNode::Spacer => {
                ui.spacer();
            }
            PanelNode::Unknown => {}
        }
    }
}

fn apply_style<'u, 'a>(
    mut c: cpui::Container<'u, 'a>,
    style: &NodeStyle,
    t: &Theme,
) -> cpui::Container<'u, 'a> {
    if style.fill {
        c = c.fill();
    }
    if style.w_fill {
        c = c.w_fill();
    }
    if style.h_fill {
        c = c.h_fill();
    }
    if let Some(w) = style.w {
        c = c.w(w);
    }
    if let Some(h) = style.h {
        c = c.h(h);
    }
    if let Some(p) = style.p {
        c = c.p(p);
    }
    if let Some(px) = style.px {
        c = c.px(px);
    }
    if let Some(py) = style.py {
        c = c.py(py);
    }
    if let Some(gap) = style.gap {
        c = c.gap(gap);
    }
    if let Some(items) = style.items {
        c = match items {
            AlignMode::Start => c.items_start(),
            AlignMode::Center => c.items_center(),
            AlignMode::End => c.items_end(),
        };
    }
    if let Some(justify) = style.justify {
        c = match justify {
            AlignMode::Start => c.justify_start(),
            AlignMode::Center => c.justify_center(),
            AlignMode::End => c.justify_end(),
        };
    }
    if let Some(bg) = style.bg.as_deref().and_then(|s| resolve_color(s, t)) {
        c = c.bg(bg);
    }
    if let Some(hbg) = style.hover_bg.as_deref().and_then(|s| resolve_color(s, t)) {
        c = c.hover(|s| s.bg(hbg));
    }
    if let Some(r) = style.rounded.as_deref() {
        c = match r {
            "sm" => c.rounded_sm(),
            "md" => c.rounded_md(),
            "lg" => c.rounded_lg(),
            "full" => c.rounded_full(),
            _ => c,
        };
        if matches!(r, "md" | "lg") && matches!(style.bg.as_deref(), Some("surface")) {
            c = c.border(1.0, t.border);
        }
    }
    c
}

fn resolve_color(spec: &str, t: &Theme) -> Option<Color> {
    match spec.trim() {
        "surface" => Some(t.surface),
        "muted" => Some(t.muted),
        "background" => Some(t.background),
        "accent" => Some(t.accent),
        "fg" | "foreground" => Some(t.foreground),
        "muted_fg" => Some(t.muted_foreground),
        "zebra" => Some(t.background.mix(t.foreground, 0.025)),
        "selected" => Some(t.accent.alpha(if t.is_dark() { 0.22 } else { 0.14 })),
        "hover_row" => Some(t.foreground.alpha(0.05)),
        "selected_text" => Some(if t.is_dark() {
            Color::hex(0x93c5fd)
        } else {
            Color::hex(0x1d4ed8)
        }),
        "success" => Some(Color::hex(0x16a34a)),
        "warning" => Some(Color::hex(0xd97706)),
        "danger" => Some(Color::hex(0xdc2626)),
        s if s.starts_with('#') => {
            let hex = &s[1..];
            if hex.len() == 6 {
                u32::from_str_radix(hex, 16).ok().map(Color::hex)
            } else if hex.len() == 8 {
                let rgb = u32::from_str_radix(&hex[..6], 16).ok()?;
                let a = u8::from_str_radix(&hex[6..8], 16).ok()? as f32 / 255.0;
                Some(Color::hex(rgb).alpha(a))
            } else {
                None
            }
        }
        _ => None,
    }
}

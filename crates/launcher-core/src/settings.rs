use cpui::Color;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::db::{CloudSyncConfig, PluginDb, deserialize_or_default};

fn deserialize_bool_true<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let v = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value::<bool>(v).unwrap_or(true))
}

fn deserialize_placeholder<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let v = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value::<String>(v).unwrap_or_else(|_| default_placeholder()))
}

fn deserialize_nickname<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let v = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value::<String>(v).unwrap_or_else(|_| default_nickname()))
}

fn deserialize_clear_delay<'de, D>(deserializer: D) -> Result<u32, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let v = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value::<u32>(v).unwrap_or_else(|_| default_clear_delay()))
}

fn deserialize_grid_cols<'de, D>(deserializer: D) -> Result<usize, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let v = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value::<usize>(v).unwrap_or_else(|_| default_grid_cols()))
}

fn deserialize_long_press_ms<'de, D>(deserializer: D) -> Result<u32, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let v = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value::<u32>(v).unwrap_or_else(|_| default_long_press_ms()))
}

fn deserialize_vec_lenient<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: DeserializeOwned,
{
    let v = serde_json::Value::deserialize(deserializer)?;
    match v {
        serde_json::Value::Array(arr) => Ok(arr
            .into_iter()
            .filter_map(|item| serde_json::from_value::<T>(item).ok())
            .collect()),
        _ => Ok(Vec::new()),
    }
}

fn deserialize_super_panel_items<'de, D>(
    deserializer: D,
) -> Result<Vec<SuperPanelItem>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let v = serde_json::Value::deserialize(deserializer)?;
    match v {
        serde_json::Value::Array(arr) => Ok(arr
            .into_iter()
            .filter_map(|item| serde_json::from_value::<SuperPanelItem>(item).ok())
            .collect()),
        _ => Ok(default_super_panel_items()),
    }
}

fn deserialize_map_lenient<'de, D, V>(deserializer: D) -> Result<BTreeMap<String, V>, D::Error>
where
    D: serde::Deserializer<'de>,
    V: DeserializeOwned,
{
    let v = serde_json::Value::deserialize(deserializer)?;
    match v {
        serde_json::Value::Object(map) => Ok(map
            .into_iter()
            .filter_map(|(k, val)| serde_json::from_value::<V>(val).ok().map(|v| (k, v)))
            .collect()),
        _ => Ok(BTreeMap::new()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AppearanceMode {
    #[default]
    Dark,
    Light,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AccentPreset {
    #[default]
    Blue,
    Emerald,
    Violet,
    Amber,
    Rose,
    Cyan,
}

impl AccentPreset {
    pub const ALL: &'static [AccentPreset] = &[
        AccentPreset::Blue,
        AccentPreset::Emerald,
        AccentPreset::Violet,
        AccentPreset::Amber,
        AccentPreset::Rose,
        AccentPreset::Cyan,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            Self::Blue => "科技蓝",
            Self::Emerald => "翡翠绿",
            Self::Violet => "极光紫",
            Self::Amber => "琥珀橙",
            Self::Rose => "玫瑰红",
            Self::Cyan => "青瓷蓝",
        }
    }

    pub fn color_dark(&self) -> Color {
        match self {
            Self::Blue => Color::hex(0x3b82f6),
            Self::Emerald => Color::hex(0x10b981),
            Self::Violet => Color::hex(0x8b5cf6),
            Self::Amber => Color::hex(0xf59e0b),
            Self::Rose => Color::hex(0xf43f5e),
            Self::Cyan => Color::hex(0x06b6d4),
        }
    }

    pub fn color_light(&self) -> Color {
        match self {
            Self::Blue => Color::hex(0x2563eb),
            Self::Emerald => Color::hex(0x059669),
            Self::Violet => Color::hex(0x7c3aed),
            Self::Amber => Color::hex(0xd97706),
            Self::Rose => Color::hex(0xe11d48),
            Self::Cyan => Color::hex(0x0891b2),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum HotkeyPreset {
    #[default]
    AltSpace,
    CtrlSpace,
    CtrlAltSpace,
    AltQ,
    AltR,
}

impl HotkeyPreset {
    pub const ALL: &'static [HotkeyPreset] = &[
        HotkeyPreset::AltSpace,
        HotkeyPreset::CtrlSpace,
        HotkeyPreset::CtrlAltSpace,
        HotkeyPreset::AltQ,
        HotkeyPreset::AltR,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            Self::AltSpace => "Alt + Space",
            Self::CtrlSpace => "Ctrl + Space",
            Self::CtrlAltSpace => "Ctrl + Alt + Space",
            Self::AltQ => "Alt + Q",
            Self::AltR => "Alt + R",
        }
    }

    /// Returns `(vk_code, alt, ctrl, shift)` for Win32 low-level hotkey interception.
    pub fn to_win32_vk_mods(&self) -> (u32, bool, bool, bool) {
        match self {
            Self::AltSpace => (0x20, true, false, false),
            Self::CtrlSpace => (0x20, false, true, false),
            Self::CtrlAltSpace => (0x20, true, true, false),
            Self::AltQ => (b'Q' as u32, true, false, false),
            Self::AltR => (b'R' as u32, true, false, false),
        }
    }

    pub fn to_shortcut(&self) -> cpui::Shortcut {
        use cpui::{Key, Mods, Shortcut};
        match self {
            Self::AltSpace => Shortcut {
                mods: Mods {
                    alt: true,
                    ..Mods::default()
                },
                key: Key::Space.into(),
            },
            Self::CtrlSpace => Shortcut {
                mods: Mods {
                    ctrl: true,
                    ..Mods::default()
                },
                key: Key::Space.into(),
            },
            Self::CtrlAltSpace => Shortcut {
                mods: Mods {
                    ctrl: true,
                    alt: true,
                    ..Mods::default()
                },
                key: Key::Space.into(),
            },
            Self::AltQ => Shortcut {
                mods: Mods {
                    alt: true,
                    ..Mods::default()
                },
                key: 'q'.into(),
            },
            Self::AltR => Shortcut {
                mods: Mods {
                    alt: true,
                    ..Mods::default()
                },
                key: 'r'.into(),
            },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ShowAnimationMode {
    #[default]
    Instant,
    SmoothFade,
}

impl ShowAnimationMode {
    pub fn label(&self) -> &'static str {
        match self {
            Self::Instant => "极速瞬现（零延迟，最跟手）",
            Self::SmoothFade => "丝滑淡入（约 90ms 硬件合成）",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum WindowPlaceMode {
    #[default]
    CursorScreenCenter,
    PrimaryCenter,
    RememberLast,
}

impl WindowPlaceMode {
    pub fn label(&self) -> &'static str {
        match self {
            Self::CursorScreenCenter => "跟随鼠标所在屏幕居中",
            Self::PrimaryCenter => "主屏幕居中上方",
            Self::RememberLast => "记忆上次拖动位置",
        }
    }
}

/// A user-configured custom local file/executable launch entry.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LocalLaunchItem {
    pub id: String,
    pub name: String,
    pub path: String,
    #[serde(default)]
    pub pinned: bool,
}

impl LocalLaunchItem {
    pub fn from_path(path: impl Into<String>) -> Self {
        let path_str = path.into();
        let name = std::path::Path::new(&path_str)
            .file_stem()
            .and_then(|s| s.to_str())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&path_str)
            .to_string();
        let id = format!(
            "ll:{}",
            path_str.to_ascii_lowercase().replace('\\', "/")
        );
        Self {
            id,
            name,
            path: path_str,
            pinned: false,
        }
    }
}

/// Mouse trigger mode for invoking the Super Panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SuperPanelTrigger {
    #[default]
    MiddleClick,
    LongRightClick,
    XButton1,
    XButton2,
}

impl SuperPanelTrigger {
    pub const ALL: &'static [SuperPanelTrigger] = &[
        SuperPanelTrigger::MiddleClick,
        SuperPanelTrigger::LongRightClick,
        SuperPanelTrigger::XButton1,
        SuperPanelTrigger::XButton2,
    ];

    pub fn label(&self) -> &'static str {
        match self {
            Self::MiddleClick => "按下鼠标中键",
            Self::LongRightClick => "长按鼠标右键",
            Self::XButton1 => "按下鼠标侧键 (后退)",
            Self::XButton2 => "按下鼠标侧键 (前进)",
        }
    }

    pub fn to_hook_mode(&self) -> u32 {
        match self {
            Self::MiddleClick => 1,
            Self::LongRightClick => 2,
            Self::XButton1 => 3,
            Self::XButton2 => 4,
        }
    }
}

/// Target action of an item pinned inside the Super Panel.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum SuperPanelItemKind {
    Builtin(String),
    Plugin(String),
    LocalFile(String),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SuperPanelItem {
    pub id: String,
    pub title: String,
    pub kind: SuperPanelItemKind,
}

pub fn default_super_panel_items() -> Vec<SuperPanelItem> {
    vec![
        SuperPanelItem {
            id: "sp:show_desktop".into(),
            title: "显示桌面".into(),
            kind: SuperPanelItemKind::Builtin("show_desktop".into()),
        },
        SuperPanelItem {
            id: "sp:lock_screen".into(),
            title: "锁屏".into(),
            kind: SuperPanelItemKind::Builtin("lock_screen".into()),
        },
        SuperPanelItem {
            id: "sp:calculator".into(),
            title: "计算器".into(),
            kind: SuperPanelItemKind::Builtin("calculator".into()),
        },
        SuperPanelItem {
            id: "sp:notepad".into(),
            title: "记事本".into(),
            kind: SuperPanelItemKind::Builtin("notepad".into()),
        },
        SuperPanelItem {
            id: "sp:screenshot".into(),
            title: "截图".into(),
            kind: SuperPanelItemKind::Builtin("screenshot".into()),
        },
        SuperPanelItem {
            id: "sp:screenshot_pin".into(),
            title: "截图悬浮".into(),
            kind: SuperPanelItemKind::Builtin("screenshot_pin".into()),
        },
        SuperPanelItem {
            id: "sp:color_picker".into(),
            title: "取色".into(),
            kind: SuperPanelItemKind::Builtin("color_picker".into()),
        },
    ]
}

/// Super Panel configuration and pinned actions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuperPanelConfig {
    #[serde(default, deserialize_with = "deserialize_or_default")]
    pub enabled: bool,
    #[serde(default, deserialize_with = "deserialize_or_default")]
    pub trigger: SuperPanelTrigger,
    #[serde(
        default = "default_long_press_ms",
        deserialize_with = "deserialize_long_press_ms"
    )]
    pub long_press_ms: u32,
    #[serde(default, deserialize_with = "deserialize_or_default")]
    pub wallpaper: String,
    #[serde(default, deserialize_with = "deserialize_or_default")]
    pub quick_translate: bool,
    #[serde(default, deserialize_with = "deserialize_or_default")]
    pub voice_interact: bool,
    #[serde(default, deserialize_with = "deserialize_or_default")]
    pub auto_pin_features: bool,
    #[serde(default, deserialize_with = "deserialize_vec_lenient")]
    pub blocked_apps: Vec<String>,
    #[serde(
        default = "default_super_panel_items",
        deserialize_with = "deserialize_super_panel_items"
    )]
    pub items: Vec<SuperPanelItem>,
}

fn default_long_press_ms() -> u32 {
    300
}

impl Default for SuperPanelConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            trigger: SuperPanelTrigger::MiddleClick,
            long_press_ms: default_long_press_ms(),
            wallpaper: String::new(),
            quick_translate: false,
            voice_interact: false,
            auto_pin_features: false,
            blocked_apps: Vec::new(),
            items: default_super_panel_items(),
        }
    }
}

/// Per-plugin runtime behavior preferences.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct PluginBehaviorConfig {
    #[serde(default)]
    pub auto_detach: bool,
    #[serde(default)]
    pub kill_on_exit: bool,
    #[serde(default)]
    pub auto_start_with_app: bool,
    #[serde(default)]
    pub allow_push_search: bool,
}

/// Complete RTools user preferences,
/// persisted inside `PluginDb::new("rtools-core")` so it automatically participates in cloud sync.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    #[serde(default, deserialize_with = "deserialize_or_default")]
    pub hotkey: HotkeyPreset,
    #[serde(default, deserialize_with = "deserialize_or_default")]
    pub appearance: AppearanceMode,
    #[serde(default, deserialize_with = "deserialize_or_default")]
    pub accent: AccentPreset,
    #[serde(default = "default_true", deserialize_with = "deserialize_bool_true")]
    pub auto_hide_on_blur: bool,
    #[serde(default = "default_true", deserialize_with = "deserialize_bool_true")]
    pub auto_paste_clipboard: bool,
    #[serde(default, deserialize_with = "deserialize_or_default")]
    pub auto_start: bool,
    #[serde(
        default = "default_placeholder",
        deserialize_with = "deserialize_placeholder"
    )]
    pub search_placeholder: String,
    #[serde(default, deserialize_with = "deserialize_or_default")]
    pub show_animation: ShowAnimationMode,
    #[serde(default, deserialize_with = "deserialize_or_default")]
    pub window_place: WindowPlaceMode,
    /// Seconds before auto-clearing search query after hiding (0 = immediate, 180 = 3 min, u32::MAX = never).
    #[serde(
        default = "default_clear_delay",
        deserialize_with = "deserialize_clear_delay"
    )]
    pub clear_query_delay_secs: u32,
    #[serde(
        default = "default_grid_cols",
        deserialize_with = "deserialize_grid_cols"
    )]
    pub grid_cols: usize,
    #[serde(default, deserialize_with = "deserialize_vec_lenient")]
    pub disabled_plugins: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_vec_lenient")]
    pub custom_scan_dirs: Vec<String>,
    #[serde(default, deserialize_with = "deserialize_or_default")]
    pub cloud_sync: CloudSyncConfig,
    /// Optional remembered window top-left position `(x, y)`.
    #[serde(default, deserialize_with = "deserialize_or_default")]
    pub last_window_pos: Option<(i32, i32)>,
    /// Whether custom local file launch is enabled.
    #[serde(default = "default_true", deserialize_with = "deserialize_bool_true")]
    pub local_launch_enabled: bool,
    /// User-added custom executables / shortcuts / files for instant launch.
    #[serde(default, deserialize_with = "deserialize_vec_lenient")]
    pub local_launch_items: Vec<LocalLaunchItem>,
    /// Whether the desktop floating ball widget is shown.
    #[serde(default, deserialize_with = "deserialize_or_default")]
    pub float_ball_enabled: bool,
    /// Remembered desktop floating ball logical position `(x, y)`.
    #[serde(default, deserialize_with = "deserialize_or_default")]
    pub float_ball_pos: Option<(f32, f32)>,
    /// Super Panel preferences and pinned items.
    #[serde(default, deserialize_with = "deserialize_or_default")]
    pub super_panel: SuperPanelConfig,
    /// Per-plugin runtime behavior settings (detach, kill on exit, auto-start, push to search).
    #[serde(default, deserialize_with = "deserialize_map_lenient")]
    pub plugin_configs: BTreeMap<String, PluginBehaviorConfig>,
    /// Items pinned to the launcher home search grid (e.g. `"app:<id>"` or `"plugin:<id>"`).
    #[serde(default, deserialize_with = "deserialize_vec_lenient")]
    pub pinned_items: Vec<String>,
    /// Optional custom user avatar PNG file path (persisted inside `data_dir()/user_avatar.png`).
    #[serde(default, deserialize_with = "deserialize_or_default")]
    pub user_avatar: String,
    /// Optional user display nickname shown in Personal Center.
    #[serde(
        default = "default_nickname",
        deserialize_with = "deserialize_nickname"
    )]
    pub user_nickname: String,
    /// Whether RTools automatically checks for host application updates on startup and periodically.
    #[serde(default = "default_true", deserialize_with = "deserialize_bool_true")]
    pub auto_check_update: bool,
}

fn default_true() -> bool {
    true
}

fn default_placeholder() -> String {
    "Hi, RTools".to_string()
}

fn default_nickname() -> String {
    "RTools 用户".to_string()
}

fn default_clear_delay() -> u32 {
    180
}

fn default_grid_cols() -> usize {
    9
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            hotkey: HotkeyPreset::AltSpace,
            appearance: AppearanceMode::Dark,
            accent: AccentPreset::Blue,
            auto_hide_on_blur: true,
            auto_paste_clipboard: true,
            auto_start: false,
            search_placeholder: default_placeholder(),
            show_animation: ShowAnimationMode::Instant,
            window_place: WindowPlaceMode::CursorScreenCenter,
            clear_query_delay_secs: 180,
            grid_cols: 9,
            disabled_plugins: Vec::new(),
            custom_scan_dirs: Vec::new(),
            cloud_sync: CloudSyncConfig::default(),
            last_window_pos: None,
            local_launch_enabled: true,
            local_launch_items: Vec::new(),
            float_ball_enabled: false,
            float_ball_pos: None,
            super_panel: SuperPanelConfig::default(),
            plugin_configs: BTreeMap::new(),
            pinned_items: Vec::new(),
            user_avatar: String::new(),
            user_nickname: default_nickname(),
            auto_check_update: true,
        }
    }
}

impl AppSettings {
    const DB_NS: &'static str = "rtools-core";
    const DOC_KEY: &'static str = "app_settings";
    const BACKUP_KEY: &'static str = "app_settings_backup";

    pub fn load() -> Self {
        let db = PluginDb::new(Self::DB_NS);
        let Some(doc) = db.get(Self::DOC_KEY) else {
            return Self::default();
        };
        match serde_json::from_value::<Self>(doc.data.clone()) {
            Ok(settings) => settings,
            Err(err) => {
                eprintln!(
                    "[RTools][settings] 解析用户配置失败，已备份原始配置至 {}: {err}",
                    Self::BACKUP_KEY
                );
                let _ = db.put(Self::BACKUP_KEY, doc.data, None);
                Self::default()
            }
        }
    }

    pub fn save(&self) -> Result<(), String> {
        let db = PluginDb::new(Self::DB_NS);
        db.set_item(Self::DOC_KEY, self)
    }

    pub fn is_plugin_disabled(&self, id: &str) -> bool {
        self.disabled_plugins.iter().any(|x| x == id)
    }

    pub fn set_plugin_disabled(&mut self, id: &str, disabled: bool) {
        self.disabled_plugins.retain(|x| x != id);
        if disabled {
            self.disabled_plugins.push(id.to_string());
        }
    }

    pub fn plugin_config(&self, id: &str) -> PluginBehaviorConfig {
        self.plugin_configs.get(id).cloned().unwrap_or_default()
    }

    pub fn plugin_config_mut(&mut self, id: &str) -> &mut PluginBehaviorConfig {
        self.plugin_configs.entry(id.to_string()).or_default()
    }

    pub fn is_pinned(&self, key: &str) -> bool {
        self.pinned_items.iter().any(|k| k == key)
    }

    /// Toggles pin state for `key` and returns the new pinned state (`true` = pinned).
    pub fn toggle_pin(&mut self, key: &str) -> bool {
        if let Some(pos) = self.pinned_items.iter().position(|k| k == key) {
            self.pinned_items.remove(pos);
            false
        } else {
            self.pinned_items.push(key.to_string());
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_roundtrip_with_local_launch_and_super_panel() {
        let mut s = AppSettings::default();
        s.local_launch_enabled = true;
        s.local_launch_items
            .push(LocalLaunchItem::from_path(r"D:\Software\geek.exe"));
        s.float_ball_enabled = true;
        s.super_panel.enabled = true;
        s.super_panel.trigger = SuperPanelTrigger::LongRightClick;
        s.super_panel.long_press_ms = 350;
        s.plugin_config_mut("json-editor").auto_detach = true;

        let json = serde_json::to_string(&s).unwrap();
        let parsed: AppSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.local_launch_items.len(), 1);
        assert_eq!(parsed.local_launch_items[0].name, "geek");
        assert!(parsed.float_ball_enabled);
        assert_eq!(parsed.super_panel.trigger, SuperPanelTrigger::LongRightClick);
        assert_eq!(parsed.super_panel.long_press_ms, 350);
        assert!(parsed.plugin_config("json-editor").auto_detach);
        assert_eq!(parsed.super_panel.items.len(), 7);
    }

    #[test]
    fn legacy_settings_json_deserializes_with_defaults() {
        let legacy = r#"{"hotkey":"alt_space","appearance":"dark"}"#;
        let parsed: AppSettings = serde_json::from_str(legacy).unwrap();
        assert!(parsed.local_launch_enabled);
        assert!(!parsed.float_ball_enabled);
        assert!(!parsed.super_panel.enabled);
        assert_eq!(parsed.super_panel.items.len(), 7);
        assert!(parsed.auto_check_update);
        assert_eq!(parsed.user_nickname, "RTools 用户");
        assert!(parsed.user_avatar.is_empty());
    }

    #[test]
    fn unknown_enum_variants_fallback_without_losing_other_settings() {
        let future_json = r#"{
            "hotkey": "super_future_chord",
            "appearance": "oled_midnight",
            "accent": "neon_magenta",
            "show_animation": "spring_bounce",
            "window_place": "top_right_corner",
            "search_placeholder": "My Custom Prompt",
            "custom_scan_dirs": ["D:\\Apps", "E:\\Tools"],
            "pinned_items": ["plugin:json-editor", "app:vscode"],
            "cloud_sync": {
                "provider": "future_icloud_drive",
                "endpoint": "https://dav.example.com/dav",
                "username_or_key": "alice",
                "secret_or_token": "s3cr3t-pass",
                "auto_sync": true
            },
            "super_panel": {
                "enabled": true,
                "trigger": "future_gesture",
                "long_press_ms": 420,
                "items": [
                    { "id": "sp:calc", "title": "计算器", "kind": { "type": "builtin", "value": "calculator" } },
                    { "id": "sp:future", "title": "未来动作", "kind": { "type": "future_ai_agent", "value": "x" } },
                    { "id": "sp:plug", "title": "插件", "kind": { "type": "plugin", "value": "json-editor" } }
                ]
            }
        }"#;

        let parsed: AppSettings = serde_json::from_str(future_json).unwrap();
        // Unknown enum fields gracefully fall back to defaults
        assert_eq!(parsed.hotkey, HotkeyPreset::default());
        assert_eq!(parsed.appearance, AppearanceMode::default());
        assert_eq!(parsed.accent, AccentPreset::default());
        assert_eq!(parsed.show_animation, ShowAnimationMode::default());
        assert_eq!(parsed.window_place, WindowPlaceMode::default());
        assert_eq!(parsed.cloud_sync.provider, crate::db::CloudSyncProvider::Disabled);
        assert_eq!(parsed.super_panel.trigger, SuperPanelTrigger::default());

        // All other user settings remain completely intact
        assert_eq!(parsed.search_placeholder, "My Custom Prompt");
        assert_eq!(parsed.custom_scan_dirs, vec![r"D:\Apps", r"E:\Tools"]);
        assert_eq!(parsed.pinned_items, vec!["plugin:json-editor", "app:vscode"]);
        assert_eq!(parsed.cloud_sync.endpoint, "https://dav.example.com/dav");
        assert_eq!(parsed.cloud_sync.username_or_key, "alice");
        assert_eq!(parsed.cloud_sync.secret_or_token, "s3cr3t-pass");
        assert!(parsed.cloud_sync.auto_sync);
        assert!(parsed.super_panel.enabled);
        assert_eq!(parsed.super_panel.long_press_ms, 420);
        // Only the unknown item was dropped; valid items were preserved
        assert_eq!(parsed.super_panel.items.len(), 2);
        assert_eq!(parsed.super_panel.items[0].id, "sp:calc");
        assert_eq!(parsed.super_panel.items[1].id, "sp:plug");
    }
}

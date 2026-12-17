use cpui::Color;
use serde::{Deserialize, Serialize};

use crate::db::{CloudSyncConfig, PluginDb};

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

/// Complete RTools user preferences (mirroring uTools Settings / Personal Center),
/// persisted inside `PluginDb::new("rtools-core")` so it automatically participates in cloud sync.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    #[serde(default)]
    pub hotkey: HotkeyPreset,
    #[serde(default)]
    pub appearance: AppearanceMode,
    #[serde(default)]
    pub accent: AccentPreset,
    #[serde(default = "default_true")]
    pub auto_hide_on_blur: bool,
    #[serde(default = "default_true")]
    pub auto_paste_clipboard: bool,
    #[serde(default)]
    pub auto_start: bool,
    #[serde(default = "default_placeholder")]
    pub search_placeholder: String,
    #[serde(default)]
    pub show_animation: ShowAnimationMode,
    #[serde(default)]
    pub window_place: WindowPlaceMode,
    /// Seconds before auto-clearing search query after hiding (0 = immediate, 180 = 3 min, u32::MAX = never).
    #[serde(default = "default_clear_delay")]
    pub clear_query_delay_secs: u32,
    #[serde(default = "default_grid_cols")]
    pub grid_cols: usize,
    #[serde(default)]
    pub disabled_plugins: Vec<String>,
    #[serde(default)]
    pub custom_scan_dirs: Vec<String>,
    #[serde(default)]
    pub cloud_sync: CloudSyncConfig,
    /// Optional remembered window top-left position `(x, y)`.
    #[serde(default)]
    pub last_window_pos: Option<(i32, i32)>,
}

fn default_true() -> bool {
    true
}

fn default_placeholder() -> String {
    "Hi, RTools".to_string()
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
        }
    }
}

impl AppSettings {
    const DB_NS: &'static str = "rtools-core";
    const DOC_KEY: &'static str = "app_settings";

    pub fn load() -> Self {
        let db = PluginDb::new(Self::DB_NS);
        db.get_item::<Self>(Self::DOC_KEY).unwrap_or_default()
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
}

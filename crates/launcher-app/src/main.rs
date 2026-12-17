#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;
mod panel_ui;
mod settings_ui;
mod store_ui;
mod super_panel;

use cpui::{Appearance, Color, Locale, Options, Theme};
use cpui_desktop::{Acquired, SingleInstance};
use launcher_core::icon_util;
use launcher_core::settings::{AccentPreset, AppSettings, AppearanceMode};

pub fn rtools_dark_theme(accent: AccentPreset) -> Theme {
    let mut t = Theme::dark()
        .with_accent(accent.color_dark())
        .with_radius(8.0);
    t.background = Color::hex(0x26262a);
    t.surface = Color::hex(0x1f1f23);
    t.muted = Color::hex(0x34343a);
    t.border = Color::hex(0x3c3c43);
    t.border_strong = Color::hex(0x52525b);
    t.foreground = Color::hex(0xf2f2f6);
    t.muted_foreground = Color::hex(0x9a9aa8);
    t
}

pub fn rtools_light_theme(accent: AccentPreset) -> Theme {
    let mut t = Theme::light()
        .with_accent(accent.color_light())
        .with_radius(8.0);
    t.background = Color::hex(0xfbfbfd);
    t.surface = Color::hex(0xf2f3f7);
    t.muted = Color::hex(0xe8ebf0);
    t.border = Color::hex(0xdcdfe6);
    t
}

pub fn to_cpui_appearance(mode: AppearanceMode) -> Appearance {
    match mode {
        AppearanceMode::Dark => Appearance::Dark,
        AppearanceMode::Light => Appearance::Light,
        AppearanceMode::System => Appearance::System,
    }
}

fn main() -> Result<(), cpui::Error> {
    let instance = match SingleInstance::acquire("io.rtools.launcher") {
        Ok(Acquired::Held(inst)) => Some(inst),
        Ok(Acquired::Forwarded) => return Ok(()),
        Err(_) => None,
    };

    let settings = AppSettings::load();
    let app_icon = icon_util::generate_rtools_bitmap(64);
    let options = Options::new("RTools")
        .size(860, 460)
        .min_size(640, 220)
        .centered()
        .decorations(false)
        .skip_taskbar(true)
        .icon(app_icon)
        .themes(
            rtools_light_theme(settings.accent),
            rtools_dark_theme(settings.accent),
        )
        .appearance(to_cpui_appearance(settings.appearance))
        .locale(Locale::zh_cn());

    cpui::run(options, app::RToolsApp::new(instance, settings))
}

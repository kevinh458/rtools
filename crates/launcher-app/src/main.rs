#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod app;

use cpui::{Appearance, Color, Locale, Options, Theme};
use cpui_desktop::{Acquired, SingleInstance};
use launcher_core::icon_util;

pub fn rtools_dark_theme() -> Theme {
    let mut t = Theme::dark()
        .with_accent(Color::hex(0x3b82f6))
        .with_radius(8.0);
    t.background = Color::hex(0x2b2b2e);
    t.surface = Color::hex(0x232326);
    t.muted = Color::hex(0x37373c);
    t.border = Color::hex(0x3e3e44);
    t.border_strong = Color::hex(0x52525b);
    t.foreground = Color::hex(0xf0f0f4);
    t.muted_foreground = Color::hex(0x9a9aa6);
    t
}

pub fn rtools_light_theme() -> Theme {
    let mut t = Theme::light()
        .with_accent(Color::hex(0x2563eb))
        .with_radius(8.0);
    t.background = Color::hex(0xfafafb);
    t.surface = Color::hex(0xf2f3f5);
    t.muted = Color::hex(0xe8eaef);
    t.border = Color::hex(0xdcdde2);
    t
}

fn main() -> Result<(), cpui::Error> {
    let instance = match SingleInstance::acquire("io.rtools.launcher") {
        Ok(Acquired::Held(inst)) => Some(inst),
        Ok(Acquired::Forwarded) => return Ok(()),
        Err(_) => None,
    };

    let app_icon = icon_util::generate_rtools_bitmap(64);
    let options = Options::new("RTools")
        .size(800, 440)
        .min_size(640, 220)
        .centered()
        .decorations(false)
        .icon(app_icon)
        .themes(rtools_light_theme(), rtools_dark_theme())
        .appearance(Appearance::Dark)
        .locale(Locale::zh_cn());

    cpui::run(options, app::RToolsApp::new(instance))
}

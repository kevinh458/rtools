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
        .with_radius(9.0);
    t.background = Color::hex(0x1e1f24);
    t.surface = Color::hex(0x25272e);
    t.muted = Color::hex(0x2f323c);
    t.border = Color::hex(0x363945);
    t.border_strong = Color::hex(0x4b4f5e);
    t.foreground = Color::hex(0xf3f4f8);
    t.muted_foreground = Color::hex(0x9499ad);
    t
}

pub fn rtools_light_theme(accent: AccentPreset) -> Theme {
    let mut t = Theme::light()
        .with_accent(accent.color_light())
        .with_radius(9.0);
    t.background = Color::hex(0xfafbfe);
    t.surface = Color::hex(0xf2f4f8);
    t.muted = Color::hex(0xe7ebf2);
    t.border = Color::hex(0xdbe0ea);
    t.border_strong = Color::hex(0xc5cddb);
    t
}

pub fn to_cpui_appearance(mode: AppearanceMode) -> Appearance {
    match mode {
        AppearanceMode::Dark => Appearance::Dark,
        AppearanceMode::Light => Appearance::Light,
        AppearanceMode::System => Appearance::System,
    }
}

fn acquire_single_instance(wait_for_restart: bool) -> Result<Option<SingleInstance>, ()> {
    let attempts = if wait_for_restart { 30 } else { 1 };
    for i in 0..attempts {
        match SingleInstance::acquire("io.rtools.launcher") {
            Ok(Acquired::Held(inst)) => return Ok(Some(inst)),
            Ok(Acquired::Forwarded) => {
                if wait_for_restart && i + 1 < attempts {
                    std::thread::sleep(std::time::Duration::from_millis(120));
                    continue;
                }
                return Err(());
            }
            Err(_) => return Ok(None),
        }
    }
    Err(())
}

fn main() -> Result<(), cpui::Error> {
    launcher_core::store::cleanup_stale_update_artifacts();

    let wait_restart = std::env::args().any(|a| a == "--restart-wait");
    if wait_restart {
        std::thread::sleep(std::time::Duration::from_millis(220));
    }

    let instance = match acquire_single_instance(wait_restart) {
        Ok(inst) => inst,
        Err(()) => return Ok(()),
    };

    let start_silent = std::env::args().any(|a| a == "--silent");
    let settings = AppSettings::load();
    let app_icon = icon_util::generate_rtools_bitmap(64);
    let options = Options::new("RTools")
        .size(860, 460)
        .min_size(640, 220)
        .centered()
        .visible(!start_silent)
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

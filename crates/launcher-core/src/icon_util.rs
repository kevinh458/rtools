use cpui::{Bitmap, Waker};
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::mpsc::{self, Sender};
use std::sync::{Mutex, OnceLock};

use crate::app_scanner::LaunchTarget;

use windows_sys::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GetDIBits, GetObjectW, HBITMAP, SelectObject,
};
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree};
use windows_sys::Win32::UI::Shell::{
    SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGFI_PIDL, SHGFI_SMALLICON,
    SHGFI_USEFILEATTRIBUTES, SHGetFileInfoW, SHParseDisplayName,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};

/// Global thread-safe cache of extracted Windows icons & bespoke plugin icons.
static ICON_CACHE: OnceLock<Mutex<HashMap<String, Option<Bitmap>>>> = OnceLock::new();
static ICON_IN_FLIGHT: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
static ICON_WORKER_TX: OnceLock<Sender<(String, LaunchTarget, Option<Waker>)>> = OnceLock::new();

const PULSE_LOGO_PNG: &[u8] = include_bytes!("../assets/pulse-search.png");

fn cache() -> &'static Mutex<HashMap<String, Option<Bitmap>>> {
    ICON_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn in_flight() -> &'static Mutex<HashSet<String>> {
    ICON_IN_FLIGHT.get_or_init(|| Mutex::new(HashSet::new()))
}

fn worker_tx() -> &'static Sender<(String, LaunchTarget, Option<Waker>)> {
    ICON_WORKER_TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<(String, LaunchTarget, Option<Waker>)>();
        std::thread::spawn(move || {
            ensure_com_init();
            while let Ok((key, target, waker)) = rx.recv() {
                let bmp = resolve_target_sync(&target);
                if let Ok(mut g) = cache().lock() {
                    if g.len() > 1200 {
                        g.clear();
                    }
                    g.insert(key.clone(), bmp);
                }
                if let Ok(mut f) = in_flight().lock() {
                    f.remove(&key);
                }
                if let Some(w) = waker {
                    w.wake();
                }
            }
        });
        tx
    })
}

fn target_cache_key(target: &LaunchTarget) -> String {
    match target {
        LaunchTarget::ShellPath(p) => format!("path:{p}"),
        LaunchTarget::UwpAppId(id) => format!("uwp:{id}"),
        LaunchTarget::Command { exe, .. } => format!("sys:{exe}"),
        LaunchTarget::Uri(u) => format!("sys:{u}"),
    }
}

fn resolve_target_sync(target: &LaunchTarget) -> Option<Bitmap> {
    match target {
        LaunchTarget::ShellPath(p) => get_path_icon(p),
        LaunchTarget::UwpAppId(id) => get_uwp_app_icon(id),
        LaunchTarget::Command { exe, .. } => get_system_app_icon(exe),
        LaunchTarget::Uri(u) => get_system_app_icon(u),
    }
}

/// Non-blocking icon lookup for the UI thread (0 disk/COM stall!).
/// If not cached yet, queues background extraction and wakes UI via `waker` once ready.
pub fn get_app_icon_nonblocking(target: &LaunchTarget, waker: Option<Waker>) -> Option<Bitmap> {
    let key = target_cache_key(target);
    if let Ok(g) = cache().try_lock()
        && let Some(cached) = g.get(&key)
    {
        return cached.clone();
    }
    let should_queue = if let Ok(mut f) = in_flight().try_lock() {
        f.insert(key.clone())
    } else {
        false
    };
    if should_queue {
        let _ = worker_tx().send((key, target.clone(), waker));
    }
    None
}

/// Background-thread pre-warming for an app icon.
pub fn prefetch_app_icon(target: &LaunchTarget) {
    let key = target_cache_key(target);
    if let Ok(g) = cache().lock()
        && g.contains_key(&key)
    {
        return;
    }
    let bmp = resolve_target_sync(target);
    if let Ok(mut g) = cache().lock() {
        g.insert(key, bmp);
    }
}

fn ensure_com_init() {
    thread_local! {
        static COM_INIT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    COM_INIT.with(|init| {
        if !init.get() {
            unsafe {
                CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
            }
            init.set(true);
        }
    });
}

/// Extracts the real Windows shell icon for an existing `.lnk` / `.exe` / `.msc` / file / folder path.
pub fn get_path_icon(path: &str) -> Option<Bitmap> {
    if path.is_empty() {
        return None;
    }
    let key = format!("path:{path}");
    if let Ok(g) = cache().lock()
        && let Some(cached) = g.get(&key)
    {
        return cached.clone();
    }

    ensure_com_init();
    let bmp = extract_shell_icon(path, 0, SHGFI_ICON | SHGFI_LARGEICON);
    if let Ok(mut g) = cache().lock() {
        if g.len() > 1000 {
            g.clear();
        }
        g.insert(key, bmp.clone());
    }
    bmp
}

/// Extracts the real native Windows icon for ANY UWP / Microsoft Store / Windows Start App
/// via `SHParseDisplayName("shell:AppsFolder\\<AppID>")` + `SHGetFileInfoW(SHGFI_PIDL)`.
pub fn get_uwp_app_icon(app_id: &str) -> Option<Bitmap> {
    if app_id.is_empty() {
        return None;
    }
    let key = format!("uwp:{app_id}");
    if let Ok(g) = cache().lock()
        && let Some(cached) = g.get(&key)
    {
        return cached.clone();
    }

    ensure_com_init();
    let shell_uri = format!("shell:AppsFolder\\{app_id}");
    let wide: Vec<u16> = OsStr::new(&shell_uri)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let mut pidl = std::ptr::null_mut();
    let hr = unsafe {
        SHParseDisplayName(
            wide.as_ptr(),
            std::ptr::null_mut(),
            &mut pidl,
            0,
            std::ptr::null_mut(),
        )
    };
    let bmp = if hr == 0 && !pidl.is_null() {
        let mut info: SHFILEINFOW = unsafe { std::mem::zeroed() };
        let res = unsafe {
            SHGetFileInfoW(
                pidl as *const u16,
                0,
                &mut info,
                std::mem::size_of::<SHFILEINFOW>() as u32,
                SHGFI_PIDL | SHGFI_ICON | SHGFI_LARGEICON,
            )
        };
        unsafe {
            CoTaskMemFree(pidl as *const _);
        }
        if res != 0 && !info.hIcon.is_null() {
            let b = hicon_to_bitmap(info.hIcon);
            unsafe {
                DestroyIcon(info.hIcon);
            }
            b
        } else {
            None
        }
    } else {
        None
    };

    if let Ok(mut g) = cache().lock() {
        if g.len() > 1000 {
            g.clear();
        }
        g.insert(key, bmp.clone());
    }
    bmp
}

/// Extracts a real native icon for built-in Windows system commands/settings.
pub fn get_system_app_icon(exe_or_uri: &str) -> Option<Bitmap> {
    if exe_or_uri.starts_with("ms-settings:") {
        return get_uwp_app_icon(
            "windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel",
        );
    }
    if exe_or_uri.starts_with("ms-screenclip:") {
        return get_uwp_app_icon("Microsoft.ScreenSketch_8wekyb3d8bbwe!App");
    }
    if exe_or_uri.eq_ignore_ascii_case("wt.exe") {
        if let Some(b) = get_uwp_app_icon("Microsoft.WindowsTerminal_8wekyb3d8bbwe!App") {
            return Some(b);
        }
    }
    if exe_or_uri.eq_ignore_ascii_case("calc.exe") {
        if let Some(b) = get_uwp_app_icon("Microsoft.WindowsCalculator_8wekyb3d8bbwe!App") {
            return Some(b);
        }
    }
    if exe_or_uri.eq_ignore_ascii_case("mspaint.exe") {
        if let Some(b) = get_uwp_app_icon("Microsoft.Paint_8wekyb3d8bbwe!App") {
            return Some(b);
        }
    }
    if exe_or_uri.eq_ignore_ascii_case("notepad.exe") {
        if let Some(b) = get_uwp_app_icon("Microsoft.WindowsNotepad_8wekyb3d8bbwe!App") {
            return Some(b);
        }
    }

    let candidates = [
        format!(r"C:\Windows\System32\{exe_or_uri}"),
        format!(r"C:\Windows\{exe_or_uri}"),
        format!(r"C:\Windows\System32\WindowsPowerShell\v1.0\{exe_or_uri}"),
    ];
    for c in candidates {
        if Path::new(&c).exists()
            && let Some(bmp) = get_path_icon(&c)
        {
            return Some(bmp);
        }
    }
    None
}

/// Fast icon extraction for file search results (real icons for `.exe`/`.lnk`, extension-cached for others).
pub fn get_file_icon_fast(path: &str, is_dir: bool) -> Option<Bitmap> {
    if is_dir {
        let key = "ext:__dir__".to_string();
        if let Ok(g) = cache().lock()
            && let Some(cached) = g.get(&key)
        {
            return cached.clone();
        }
        ensure_com_init();
        let bmp = extract_shell_icon(
            "folder",
            FILE_ATTRIBUTE_DIRECTORY,
            SHGFI_ICON | SHGFI_SMALLICON | SHGFI_USEFILEATTRIBUTES,
        );
        if let Ok(mut g) = cache().lock() {
            g.insert(key, bmp.clone());
        }
        return bmp;
    }

    let ext = Path::new(path)
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if matches!(ext.as_str(), "exe" | "lnk" | "ico" | "msc" | "cpl") {
        return get_path_icon(path);
    }

    let key = format!("ext:.{ext}");
    if let Ok(g) = cache().lock()
        && let Some(cached) = g.get(&key)
    {
        return cached.clone();
    }
    ensure_com_init();
    let dummy = if ext.is_empty() {
        "file".to_string()
    } else {
        format!("file.{ext}")
    };
    let bmp = extract_shell_icon(
        &dummy,
        FILE_ATTRIBUTE_NORMAL,
        SHGFI_ICON | SHGFI_SMALLICON | SHGFI_USEFILEATTRIBUTES,
    );
    if let Ok(mut g) = cache().lock() {
        if g.len() > 1000 {
            g.clear();
        }
        g.insert(key, bmp.clone());
    }
    bmp
}

/// Returns a bespoke, high-DPI, transparent-background icon `Bitmap` for each plugin or action.
/// Supports loading custom `logo.png` / `icon.png` from an installed plugin's directory when present,
/// otherwise renders a distinct high-craft icon per plugin ID (with deterministic unique fallback for
/// any third-party plugin so every plugin always has its own recognizable icon).
pub fn get_plugin_bitmap(plugin_id: &str) -> Bitmap {
    get_plugin_bitmap_for(plugin_id, None, None)
}

pub fn get_plugin_bitmap_for(
    plugin_id: &str,
    plugin_dir: Option<&Path>,
    icon_hint: Option<&str>,
) -> Bitmap {
    let cache_key = if let Some(dir) = plugin_dir {
        format!("plugin:{plugin_id}@{}", dir.to_string_lossy())
    } else {
        format!("plugin:{plugin_id}")
    };
    if let Ok(g) = cache().lock()
        && let Some(Some(bmp)) = g.get(&cache_key)
    {
        return bmp.clone();
    }

    // 1. Try custom PNG icon inside the installed plugin directory (`logo.png`)
    let mut loaded_custom: Option<Bitmap> = None;
    if let Some(dir) = plugin_dir {
        let mut candidates: Vec<std::path::PathBuf> = Vec::new();
        if let Some(hint) = icon_hint {
            let h = hint.trim();
            if !h.is_empty() && !h.starts_with("http://") && !h.starts_with("https://") {
                candidates.push(dir.join(h));
            }
        }
        candidates.push(dir.join("logo.png"));
        candidates.push(dir.join("icon.png"));
        for p in candidates {
            if p.is_file()
                && let Ok(bytes) = std::fs::read(&p)
                && let Ok(bmp) = Bitmap::from_png(&bytes)
            {
                loaded_custom = Some(bmp);
                break;
            }
        }
    }

    let bmp = loaded_custom.unwrap_or_else(|| match plugin_id {
        "rtools-core" | "main" | "rtools" => generate_rtools_bitmap(64),
        "pulse-search" => Bitmap::from_png(PULSE_LOGO_PNG)
            .unwrap_or_else(|_| Bitmap::from_rgba(64, 64, render_magnifier_icon(64)).unwrap()),
        "remote-desktop" => Bitmap::from_rgba(64, 64, render_remote_monitor_icon(64)).unwrap(),
        "json-editor" => Bitmap::from_rgba(64, 64, render_json_braces_icon(64)).unwrap(),
        "screen-recorder" => Bitmap::from_rgba(64, 64, render_camera_rec_icon(64)).unwrap(),
        "hosts-switcher" => Bitmap::from_rgba(64, 64, render_hosts_globe_icon(64)).unwrap(),
        "kill-process" => Bitmap::from_rgba(64, 64, render_kill_process_icon(64)).unwrap(),
        "demo-uuid-gen" => Bitmap::from_rgba(64, 64, render_uuid_gen_icon(64)).unwrap(),
        "secret-reader" => Bitmap::from_rgba(64, 64, render_secret_reader_icon(64)).unwrap(),
        "store" => Bitmap::from_rgba(64, 64, render_store_cube_icon(64)).unwrap(),
        "rescan" => Bitmap::from_rgba(64, 64, render_refresh_icon(64)).unwrap(),
        "settings" => Bitmap::from_rgba(64, 64, render_settings_gear_icon(64)).unwrap(),
        "local-launch" => Bitmap::from_rgba(64, 64, render_rocket_icon(64)).unwrap(),
        // Super Panel built-in action icons
        "sp:show_desktop" => Bitmap::from_rgba(64, 64, render_sp_desktop_icon(64)).unwrap(),
        "sp:lock_screen" => Bitmap::from_rgba(64, 64, render_sp_lock_icon(64)).unwrap(),
        "sp:calculator" => Bitmap::from_rgba(64, 64, render_sp_calc_icon(64)).unwrap(),
        "sp:notepad" => Bitmap::from_rgba(64, 64, render_sp_notepad_icon(64)).unwrap(),
        "sp:screenshot" => Bitmap::from_rgba(64, 64, render_sp_crop_icon(64, false)).unwrap(),
        "sp:screenshot_pin" => Bitmap::from_rgba(64, 64, render_sp_crop_icon(64, true)).unwrap(),
        "sp:color_picker" => Bitmap::from_rgba(64, 64, render_sp_pipette_icon(64)).unwrap(),
        other => Bitmap::from_rgba(64, 64, render_procedural_plugin_icon(other, 64)).unwrap(),
    });

    if let Ok(mut g) = cache().lock() {
        g.insert(cache_key, Some(bmp.clone()));
    }
    bmp
}

/// Generates the bold transparent-background **RTools** brand icon (`>=90%` subject scale, no outer plate!).
pub fn generate_rtools_bitmap(size: u32) -> Bitmap {
    let rgba = render_rtools_rgba(size);
    Bitmap::from_rgba(size, size, rgba).expect("valid RTools bitmap")
}

// ---------------------------------------------------------------------------
// Bespoke Transparent-Background High-Craft Vector-Rasterized Icons
// (Following app-icon-design: transparent canvas, >=88% subject scale, bold silhouettes)
// ---------------------------------------------------------------------------

fn sample_icon<F>(size: u32, shader: F) -> Vec<u8>
where
    F: Fn(f32, f32) -> Option<(f32, f32, f32, f32)>,
{
    let s = size as f32;
    let mut out = vec![0u8; (size * size * 4) as usize];
    for y in 0..size {
        for x in 0..size {
            let mut r = 0.0f32;
            let mut g = 0.0f32;
            let mut b = 0.0f32;
            let mut a = 0.0f32;
            for sy in 0..2 {
                for sx in 0..2 {
                    let nx = (x as f32 + (sx as f32 + 0.5) * 0.5) / s;
                    let ny = (y as f32 + (sy as f32 + 0.5) * 0.5) / s;
                    if let Some((cr, cg, cb, ca)) = shader(nx, ny) {
                        r += cr * ca;
                        g += cg * ca;
                        b += cb * ca;
                        a += ca;
                    }
                }
            }
            let idx = ((y * size + x) * 4) as usize;
            if a > 0.001 {
                out[idx] = (r / a).round().clamp(0.0, 255.0) as u8;
                out[idx + 1] = (g / a).round().clamp(0.0, 255.0) as u8;
                out[idx + 2] = (b / a).round().clamp(0.0, 255.0) as u8;
                out[idx + 3] = ((a / 4.0) * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

/// Sculptural multi-ribbon geometric **R** brand mark on a transparent canvas (`>=88%` fill, 4x4 SSAA).
/// Designed with folded indigo-cobalt-cyan ribbon depth and optical curve weighting for crisp legibility from 16px to 256px.
pub fn render_rtools_rgba(size: u32) -> Vec<u8> {
    let s = size as f32;
    let mut out = vec![0u8; (size * size * 4) as usize];
    let aa_eps = 0.75 / s.max(16.0);

    for y in 0..size {
        for x in 0..size {
            let mut r_acc = 0.0f32;
            let mut g_acc = 0.0f32;
            let mut b_acc = 0.0f32;
            let mut a_acc = 0.0f32;

            for sy in 0..4 {
                for sx in 0..4 {
                    let nx = (x as f32 + (sx as f32 + 0.5) * 0.25) / s;
                    let ny = (y as f32 + (sy as f32 + 0.5) * 0.25) / s;
                    let (cr, cg, cb, ca) = shade_rtools_mark(nx, ny, aa_eps);
                    if ca > 0.0 {
                        r_acc += cr * ca;
                        g_acc += cg * ca;
                        b_acc += cb * ca;
                        a_acc += ca;
                    }
                }
            }

            let idx = ((y * size + x) * 4) as usize;
            if a_acc > 0.001 {
                out[idx] = (r_acc / a_acc).round().clamp(0.0, 255.0) as u8;
                out[idx + 1] = (g_acc / a_acc).round().clamp(0.0, 255.0) as u8;
                out[idx + 2] = (b_acc / a_acc).round().clamp(0.0, 255.0) as u8;
                out[idx + 3] = ((a_acc / 16.0) * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    out
}

#[inline]
fn sd_rbox_asym(px: f32, py: f32, cx: f32, cy: f32, hx: f32, hy: f32, r_left: f32, r_right: f32) -> f32 {
    let r = if px >= cx { r_right } else { r_left };
    let qx = (px - cx).abs() - hx + r;
    let qy = (py - cy).abs() - hy + r;
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

#[inline]
fn sd_kick_leg(px: f32, py: f32) -> f32 {
    // Crisp beveled parallelogram ribbon launching from waist (0.45, 0.50) to foot (0.81, 0.935)
    let slope = 0.78;
    let cx = 0.455 + (py - 0.50) * slope;
    let norm = (1.0 + slope * slope).sqrt();
    let d_side = ((px - cx).abs() / norm) - 0.102;
    let d_top = 0.495 - py;
    let d_bot = py - 0.935;
    let d_vert = d_top.max(d_bot);
    // Smooth corner rounding (radius 0.038)
    let r = 0.038;
    let ox = d_side + r;
    let oy = d_vert + r;
    ox.max(0.0).hypot(oy.max(0.0)) + ox.max(oy).min(0.0) - r
}

#[inline]
fn smoothstep_edge(dist: f32, eps: f32) -> f32 {
    let t = ((eps - dist) / (2.0 * eps)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn alpha_over(dst: (f32, f32, f32, f32), src: (f32, f32, f32, f32)) -> (f32, f32, f32, f32) {
    let sa = src.3;
    if sa <= 0.0001 {
        return dst;
    }
    let out_a = sa + dst.3 * (1.0 - sa);
    if out_a <= 0.0001 {
        return (0.0, 0.0, 0.0, 0.0);
    }
    let out_r = (src.0 * sa + dst.0 * dst.3 * (1.0 - sa)) / out_a;
    let out_g = (src.1 * sa + dst.1 * dst.3 * (1.0 - sa)) / out_a;
    let out_b = (src.2 * sa + dst.2 * dst.3 * (1.0 - sa)) / out_a;
    (out_r, out_g, out_b, out_a)
}

fn shade_rtools_mark(nx: f32, ny: f32, aa_eps: f32) -> (f32, f32, f32, f32) {
    let mut col = (0.0f32, 0.0f32, 0.0f32, 0.0f32);

    // 1. Back layer: Kinetic cyan-emerald speed leg emerging from under the waist
    let d_leg = sd_kick_leg(nx, ny);
    let a_leg = smoothstep_edge(d_leg, aa_eps);
    if a_leg > 0.001 {
        let t = ((ny - 0.50) / 0.44).clamp(0.0, 1.0);
        // Luminous sky-cyan -> vibrant teal-emerald gradient
        let mut r = 14.0 + 38.0 * t;
        let mut g = 165.0 + 58.0 * t;
        let mut b = 233.0 - 28.0 * t;
        // Soft ambient occlusion shadow cast under the upper ribbon waist
        let shadow = (1.0 - ((ny - 0.54) / 0.13).clamp(0.0, 1.0)) * 0.34;
        r *= 1.0 - shadow;
        g *= 1.0 - shadow;
        b *= 1.0 - shadow;
        // Subtle crisp bevel highlight near right leading edge
        let edge_glow = ((-d_leg) / 0.035).clamp(0.0, 1.0);
        let rim = (1.0 - edge_glow) * 0.18 * (1.0 - shadow);
        r += (255.0 - r) * rim;
        g += (255.0 - g) * rim;
        b += (255.0 - b) * rim;
        col = alpha_over(col, (r, g, b, a_leg));
    }

    // 2. Middle layer: Sculpted deep indigo-cobalt left vertical pillar
    let d_spine = sd_rbox_asym(nx, ny, 0.225, 0.50, 0.115, 0.435, 0.068, 0.048);
    let a_spine = smoothstep_edge(d_spine, aa_eps);
    if a_spine > 0.001 {
        let t = ((ny - 0.065) / 0.87).clamp(0.0, 1.0);
        // Deep indigo (#4338CA) -> cobalt blue (#1D4ED8)
        let mut r = 79.0 - 46.0 * t;
        let mut g = 70.0 + 22.0 * t;
        let mut b = 229.0 - 10.0 * t;
        // Subtle cool specular strip along left ridge for 3D depth
        let ridge = (1.0 - ((nx - 0.145).abs() / 0.065).clamp(0.0, 1.0)).powi(2) * 0.22;
        r += (180.0 - r) * ridge;
        g += (210.0 - g) * ridge;
        b += (255.0 - b) * ridge;
        col = alpha_over(col, (r, g, b, a_spine));
    }

    // 3. Top layer: Sweeping upper D-ribbon arch with optical curve weight & crease shadow
    let d_outer = sd_rbox_asym(nx, ny, 0.535, 0.325, 0.345, 0.260, 0.068, 0.260);
    let d_inner = sd_rbox_asym(nx, ny, 0.515, 0.325, 0.175, 0.090, 0.032, 0.090);
    // Clip cleanly against left pillar edge so top-left corner aligns seamlessly
    let d_loop = d_outer.max(-d_inner).max(0.11 - nx);
    let a_loop = smoothstep_edge(d_loop, aa_eps);
    if a_loop > 0.001 {
        let tx = ((nx - 0.11) / 0.77).clamp(0.0, 1.0);
        let ty = ((ny - 0.065) / 0.52).clamp(0.0, 1.0);
        // Vivid electric sapphire (#3B82F6) sweeping to luminous sky (#38BDF8) on outer arch
        let mut r = 59.0 - 10.0 * tx + 18.0 * (1.0 - ty);
        let mut g = 115.0 + 78.0 * tx - 18.0 * ty;
        let mut b = 246.0 + 6.0 * tx;
        // Subtle fold shadow where ribbon wraps into the spine on the bottom-left waist
        if ny > 0.40 && nx < 0.38 {
            let fold = ((0.38 - nx) / 0.22).clamp(0.0, 1.0) * ((ny - 0.40) / 0.18).clamp(0.0, 1.0);
            let dim = fold * 0.24;
            r *= 1.0 - dim;
            g *= 1.0 - dim;
            b *= 1.0 - dim;
        }
        // Soft top-arch sheen
        let top_sheen = (1.0 - (ty / 0.28).clamp(0.0, 1.0)) * (0.20 + 0.16 * tx);
        r += (235.0 - r) * top_sheen;
        g += (248.0 - g) * top_sheen;
        b += (255.0 - b) * top_sheen;
        col = alpha_over(col, (r, g, b, a_loop));
    }

    col
}

/// Remote Desktop (RemoteLI) — crisp desktop monitor with metallic stand & green RDP badge.
fn render_remote_monitor_icon(size: u32) -> Vec<u8> {
    sample_icon(size, |nx, ny| {
        // Green connection orb at bottom-right (echoing RemoteLI screenshot!)
        let gdx = nx - 0.78;
        let gdy = ny - 0.78;
        let gdist = (gdx * gdx + gdy * gdy).sqrt();
        if gdist <= 0.18 {
            // White arrows inside green orb
            let in_arr = ((ny - 0.74).abs() <= 0.025 && (0.68..=0.86).contains(&nx))
                || ((ny - 0.82).abs() <= 0.025 && (0.70..=0.88).contains(&nx));
            return Some(if in_arr {
                (255.0, 255.0, 255.0, 1.0)
            } else {
                (34.0, 197.0, 94.0, 1.0)
            });
        }

        // Monitor outer frame
        let in_bezel = in_rrect(nx, ny, 0.06, 0.10, 0.84, 0.58, 0.08);
        let in_screen = in_rrect(nx, ny, 0.12, 0.16, 0.72, 0.45, 0.04);
        // Stand neck & base
        let in_neck = (0.41..=0.55).contains(&nx) && (0.68..=0.81).contains(&ny);
        let in_base = in_rrect(nx, ny, 0.26, 0.79, 0.44, 0.09, 0.04);

        if in_screen {
            // Vivid sky-to-royal blue screen with subtle diagonal highlight
            let t = ((nx + ny) * 0.55).clamp(0.0, 1.0);
            let sheen = if (nx - ny * 0.9 - 0.25).abs() < 0.07 {
                26.0
            } else {
                0.0
            };
            Some((
                (24.0 + 36.0 * t + sheen).min(255.0),
                (144.0 - 20.0 * t + sheen).min(255.0),
                (255.0 - 15.0 * t).min(255.0),
                1.0,
            ))
        } else if in_bezel {
            Some((203.0, 213.0, 225.0, 1.0)) // sleek silver-slate bezel
        } else if in_neck || in_base {
            Some((148.0, 163.0, 184.0, 1.0))
        } else {
            None
        }
    })
}

/// JSON Editor — bold sculpted amber-gold curly braces `{ }` on transparent canvas.
fn render_json_braces_icon(size: u32) -> Vec<u8> {
    sample_icon(size, |nx, ny| {
        // Mirror around x = 0.5 so left & right braces are perfectly symmetric
        let mx = if nx <= 0.5 { nx } else { 1.0 - nx };
        // Center dots inside `{ . . }`
        let d1 = ((nx - 0.42).powi(2) + (ny - 0.50).powi(2)).sqrt();
        let d2 = ((nx - 0.58).powi(2) + (ny - 0.50).powi(2)).sqrt();
        if d1 <= 0.065 || d2 <= 0.065 {
            return Some((253.0, 224.0, 71.0, 1.0));
        }

        // Left brace geometry in mx in [0..0.5]
        let upper_stem = in_rrect(mx, ny, 0.21, 0.14, 0.13, 0.30, 0.05);
        let lower_stem = in_rrect(mx, ny, 0.21, 0.56, 0.13, 0.30, 0.05);
        let top_hook = in_rrect(mx, ny, 0.23, 0.10, 0.21, 0.12, 0.05);
        let bot_hook = in_rrect(mx, ny, 0.23, 0.78, 0.21, 0.12, 0.05);
        // Middle outward point of `{`
        let mid_dx = (mx - 0.14).abs();
        let mid_dy = (ny - 0.50).abs();
        let in_notch = mx >= 0.07 && mx <= 0.31 && mid_dy <= 0.14 && (mid_dx + mid_dy * 1.1) <= 0.18;

        if upper_stem || lower_stem || top_hook || bot_hook || in_notch {
            let t = ny.clamp(0.0, 1.0);
            Some((245.0 - 20.0 * t, 158.0 - 45.0 * t, 11.0 + 6.0 * t, 1.0))
        } else {
            None
        }
    })
}

/// Screen Recorder — bold coral-red cinema camera body + lens + glowing white REC dot.
fn render_camera_rec_icon(size: u32) -> Vec<u8> {
    sample_icon(size, |nx, ny| {
        // Camera body on left
        let in_body = in_rrect(nx, ny, 0.07, 0.22, 0.58, 0.56, 0.12);
        // Angled lens cone on right
        let lens_half_h = 0.11 + ((nx - 0.64).max(0.0) / 0.28) * 0.17;
        let in_lens = (0.64..=0.92).contains(&nx) && (ny - 0.50).abs() <= lens_half_h;

        if in_body {
            // Crisp white REC dot + ring inside camera body
            let rd = ((nx - 0.36).powi(2) + (ny - 0.50).powi(2)).sqrt();
            if rd <= 0.11 {
                return Some((255.0, 255.0, 255.0, 1.0));
            }
            let t = ny.clamp(0.0, 1.0);
            Some((244.0 - 30.0 * t, 63.0 - 22.0 * t, 94.0 - 20.0 * t, 1.0))
        } else if in_lens {
            Some((225.0, 29.0, 72.0, 1.0))
        } else {
            None
        }
    })
}

/// Hosts Switcher — vibrant emerald globe with bold white horizontal swap arrows.
fn render_hosts_globe_icon(size: u32) -> Vec<u8> {
    sample_icon(size, |nx, ny| {
        let dx = nx - 0.50;
        let dy = ny - 0.50;
        let dist = (dx * dx + dy * dy).sqrt();
        if dist > 0.43 {
            return None;
        }
        // Meridian & equator white cutouts for instant globe recognition
        let ring_outer = dist >= 0.365;
        let eq = (ny - 0.50).abs() <= 0.032;
        let meridian = ((dx / 0.22).powi(2) + (dy / 0.40).powi(2) - 1.0).abs() <= 0.22;
        let lat_top = (ny - 0.30).abs() <= 0.026 && dx.abs() <= 0.34;
        let lat_bot = (ny - 0.70).abs() <= 0.026 && dx.abs() <= 0.34;

        if ring_outer || eq || meridian || lat_top || lat_bot {
            Some((236.0, 253.0, 245.0, 1.0))
        } else {
            let t = ny.clamp(0.0, 1.0);
            Some((16.0 - 6.0 * t, 185.0 - 35.0 * t, 129.0 - 25.0 * t, 1.0))
        }
    })
}

/// Kill Process — bold crimson shield/octagon with crisp white power/X cut.
fn render_kill_process_icon(size: u32) -> Vec<u8> {
    sample_icon(size, |nx, ny| {
        let dx = (nx - 0.50).abs();
        let dy = (ny - 0.50).abs();
        let in_oct = dx <= 0.43 && dy <= 0.43 && (dx + dy) <= 0.66;
        if !in_oct {
            return None;
        }
        // Bold white X inside
        let d1 = ((nx - 0.50) - (ny - 0.50)).abs();
        let d2 = ((nx - 0.50) + (ny - 0.50)).abs();
        let in_x = dx <= 0.22 && dy <= 0.22 && (d1 <= 0.075 || d2 <= 0.075);
        if in_x {
            Some((255.0, 255.0, 255.0, 1.0))
        } else {
            let t = ny.clamp(0.0, 1.0);
            Some((239.0 - 25.0 * t, 68.0 - 24.0 * t, 68.0 - 18.0 * t, 1.0))
        }
    })
}

/// Plugin Market — crisp 3-facet 3D isometric purple-indigo cube (transparent background).
fn render_store_cube_icon(size: u32) -> Vec<u8> {
    sample_icon(size, |nx, ny| {
        let cx = nx - 0.50;
        let cy = ny - 0.50;
        // Hexagon bounds for isometric cube
        let half_w = 0.40;
        let top_y = -0.43;
        let bot_y = 0.43;
        if cx.abs() > half_w || cy < top_y || cy > bot_y {
            return None;
        }
        // Upper slanted roof edges
        let roof_limit = top_y + cx.abs() * 0.52;
        let floor_limit = bot_y - cx.abs() * 0.52;
        if cy < roof_limit || cy > floor_limit {
            return None;
        }
        // Divider between top facet and left/right facets
        let mid_y = -0.02 + cx.abs() * 0.52;
        if cy < mid_y {
            // Bright lavender-violet top facet
            Some((167.0, 139.0, 250.0, 1.0))
        } else if cx < 0.0 {
            // Medium purple left facet
            Some((124.0, 58.0, 237.0, 1.0))
        } else {
            // Deep indigo right facet
            Some((79.0, 70.0, 229.0, 1.0))
        }
    })
}

fn render_magnifier_icon(size: u32) -> Vec<u8> {
    sample_icon(size, |nx, ny| {
        let d = ((nx - 0.42).powi(2) + (ny - 0.42).powi(2)).sqrt();
        if (0.18..=0.31).contains(&d) {
            return Some((59.0, 130.0, 246.0, 1.0));
        }
        if d < 0.18 {
            return Some((147.0, 197.0, 253.0, 0.35));
        }
        let handle = nx >= 0.58 && ny >= 0.58 && nx <= 0.90 && ny <= 0.90 && (nx - ny).abs() <= 0.085;
        if handle {
            Some((37.0, 99.0, 235.0, 1.0))
        } else {
            None
        }
    })
}

fn render_refresh_icon(size: u32) -> Vec<u8> {
    sample_icon(size, |nx, ny| {
        let dx = nx - 0.50;
        let dy = ny - 0.50;
        let d = (dx * dx + dy * dy).sqrt();
        if (0.24..=0.39).contains(&d) && !(dx > 0.10 && dy < 0.0 && dy > -0.22) {
            Some((148.0, 163.0, 184.0, 1.0))
        } else {
            None
        }
    })
}

fn render_settings_gear_icon(size: u32) -> Vec<u8> {
    sample_icon(size, |nx, ny| {
        let dx = nx - 0.50;
        let dy = ny - 0.50;
        let d = (dx * dx + dy * dy).sqrt();
        let angle = dy.atan2(dx);
        let teeth = (angle * 8.0).cos() * 0.055;
        let outer = 0.37 + teeth;
        if d <= outer && d >= 0.15 {
            let t = ny.clamp(0.0, 1.0);
            Some((99.0 - 20.0 * t, 102.0 + 25.0 * t, 241.0 - 15.0 * t, 1.0))
        } else {
            None
        }
    })
}

/// UUID Generator — vivid teal-indigo squircle with crisp white `#` hash / key bars.
fn render_uuid_gen_icon(size: u32) -> Vec<u8> {
    sample_icon(size, |nx, ny| {
        if !in_rrect(nx, ny, 0.08, 0.08, 0.84, 0.84, 0.22) {
            return None;
        }
        // Stylized `#` / key-ID glyph inside
        let v1 = in_rrect(nx, ny, 0.32, 0.22, 0.09, 0.56, 0.03);
        let v2 = in_rrect(nx, ny, 0.59, 0.22, 0.09, 0.56, 0.03);
        let h1 = in_rrect(nx, ny, 0.22, 0.34, 0.56, 0.09, 0.03);
        let h2 = in_rrect(nx, ny, 0.22, 0.57, 0.56, 0.09, 0.03);
        if v1 || v2 || h1 || h2 {
            Some((255.0, 255.0, 255.0, 1.0))
        } else {
            let t = ((nx + ny) * 0.5).clamp(0.0, 1.0);
            Some((20.0 + 42.0 * t, 184.0 - 52.0 * t, 166.0 + 78.0 * t, 1.0))
        }
    })
}

/// Secret Reader (摸鱼阅读) — sleek open book with deep teal cover, crisp pages & amber bookmark.
fn render_secret_reader_icon(size: u32) -> Vec<u8> {
    sample_icon(size, |nx, ny| {
        // Amber stealth bookmark ribbon sticking out at top-right page
        let in_ribbon = (0.64..=0.77).contains(&nx)
            && ny >= 0.08
            && ny <= 0.44
            && !(ny > 0.35 && ((nx - 0.705).abs() < (ny - 0.35) * 0.75));
        if in_ribbon {
            let t = ny.clamp(0.0, 1.0);
            return Some((251.0 - 16.0 * t, 191.0 - 46.0 * t, 36.0 - 14.0 * t, 1.0));
        }

        // Open book outer cover (left & right wings)
        let left_cover = in_rrect(nx, ny, 0.06, 0.17, 0.43, 0.69, 0.08);
        let right_cover = in_rrect(nx, ny, 0.51, 0.17, 0.43, 0.69, 0.08);
        let spine = in_rrect(nx, ny, 0.45, 0.21, 0.10, 0.65, 0.04);

        // Crisp inner pages
        let left_page = in_rrect(nx, ny, 0.11, 0.22, 0.36, 0.57, 0.04);
        let right_page = in_rrect(nx, ny, 0.53, 0.22, 0.36, 0.57, 0.04);

        if left_page || right_page {
            // Subtle text lines on pages
            let in_left_lines = left_page
                && (0.16..=0.41).contains(&nx)
                && ((0.33..=0.37).contains(&ny)
                    || (0.45..=0.49).contains(&ny)
                    || (0.57..=0.61).contains(&ny)
                    || ((0.16..=0.33).contains(&nx) && (0.68..=0.72).contains(&ny)));
            let in_right_lines = right_page
                && (0.59..=0.84).contains(&nx)
                && ((0.48..=0.52).contains(&ny)
                    || (0.59..=0.63).contains(&ny)
                    || ((0.59..=0.77).contains(&nx) && (0.69..=0.73).contains(&ny)));
            if in_left_lines || in_right_lines {
                return Some((100.0, 116.0, 139.0, 1.0));
            }
            let shade = if left_page { 248.0 } else { 241.0 };
            return Some((shade, shade + 2.0, 252.0, 1.0));
        }

        if left_cover || right_cover || spine {
            let t = ((nx * 0.4 + ny * 0.6)).clamp(0.0, 1.0);
            if spine && !left_cover && !right_cover {
                return Some((15.0, 118.0, 110.0, 1.0));
            }
            return Some((13.0 + 18.0 * t, 148.0 - 26.0 * t, 136.0 + 30.0 * t, 1.0));
        }
        None
    })
}

/// Local Launch — dynamic upward rocket icon.
fn render_rocket_icon(size: u32) -> Vec<u8> {
    sample_icon(size, |nx, ny| {
        // Rotate coordinates by 45 deg around (0.5, 0.5) so rocket points top-right
        let dx = nx - 0.5;
        let dy = ny - 0.5;
        let rx = dx * 0.707 - dy * 0.707 + 0.5;
        let ry = dx * 0.707 + dy * 0.707 + 0.5;
        let body_half_w = if ry < 0.28 {
            ((ry - 0.08).max(0.0) / 0.20) * 0.16
        } else if ry <= 0.70 {
            0.16
        } else {
            0.0
        };
        let in_body = (0.08..=0.70).contains(&ry) && (rx - 0.5).abs() <= body_half_w;
        let in_window = ((rx - 0.5).powi(2) + (ry - 0.36).powi(2)).sqrt() <= 0.075;
        let in_fins = (0.52..=0.76).contains(&ry) && (0.15..=0.28).contains(&(rx - 0.5).abs());
        let in_flame = ry > 0.71 && ry <= 0.90 && (rx - 0.5).abs() <= (0.90 - ry) * 0.65;
        if in_window {
            Some((56.0, 189.0, 248.0, 1.0))
        } else if in_body {
            Some((241.0, 245.0, 249.0, 1.0))
        } else if in_fins {
            Some((99.0, 102.0, 241.0, 1.0))
        } else if in_flame {
            Some((249.0, 115.0, 22.0, 1.0))
        } else {
            None
        }
    })
}

/// Super Panel: Show Desktop (vibrant periwinkle monitor).
fn render_sp_desktop_icon(size: u32) -> Vec<u8> {
    sample_icon(size, |nx, ny| {
        let screen = in_rrect(nx, ny, 0.10, 0.16, 0.80, 0.54, 0.10);
        let stand = in_rrect(nx, ny, 0.33, 0.77, 0.34, 0.08, 0.04);
        if screen || stand {
            let t = ny.clamp(0.0, 1.0);
            Some((96.0 - 10.0 * t, 125.0 - 15.0 * t, 248.0 - 12.0 * t, 1.0))
        } else {
            None
        }
    })
}

/// Super Panel: Lock Screen (periwinkle circle + white padlock).
fn render_sp_lock_icon(size: u32) -> Vec<u8> {
    sample_icon(size, |nx, ny| {
        let d = ((nx - 0.5).powi(2) + (ny - 0.5).powi(2)).sqrt();
        if d > 0.44 {
            return None;
        }
        // Padlock shackle arc
        let sd = ((nx - 0.5).powi(2) + (ny - 0.40).powi(2)).sqrt();
        let shackle = ny <= 0.44 && (0.11..=0.17).contains(&sd);
        // Padlock body outline + keyhole
        let outer_body = in_rrect(nx, ny, 0.28, 0.44, 0.44, 0.29, 0.06);
        let inner_body = in_rrect(nx, ny, 0.34, 0.50, 0.32, 0.17, 0.03);
        let keyhole = ((nx - 0.5).powi(2) + (ny - 0.58).powi(2)).sqrt() <= 0.045;
        if shackle || (outer_body && !inner_body) || keyhole {
            Some((255.0, 255.0, 255.0, 1.0))
        } else {
            let t = ny.clamp(0.0, 1.0);
            Some((92.0 - 12.0 * t, 114.0 - 12.0 * t, 244.0 - 10.0 * t, 1.0))
        }
    })
}

/// Super Panel: Calculator (crisp slate body + light screen + blue equals key).
fn render_sp_calc_icon(size: u32) -> Vec<u8> {
    sample_icon(size, |nx, ny| {
        if !in_rrect(nx, ny, 0.19, 0.08, 0.62, 0.84, 0.09) {
            return None;
        }
        if in_rrect(nx, ny, 0.27, 0.16, 0.46, 0.18, 0.03) {
            return Some((191.0, 219.0, 254.0, 1.0));
        }
        // Right tall blue equals button
        if in_rrect(nx, ny, 0.61, 0.58, 0.12, 0.26, 0.025) {
            return Some((37.0, 99.0, 235.0, 1.0));
        }
        // Small light keys grid
        let cols = [0.27, 0.44, 0.61];
        let rows = [0.42, 0.58, 0.74];
        for &cx in &cols {
            for &cy in &rows {
                if !(cx > 0.55 && cy > 0.50) && in_rrect(nx, ny, cx, cy, 0.12, 0.10, 0.02) {
                    return Some((241.0, 245.0, 249.0, 1.0));
                }
            }
        }
        Some((100.0, 116.0, 139.0, 1.0))
    })
}

/// Super Panel: Notepad (cyan cover with spiral rings and amber bottom trim).
fn render_sp_notepad_icon(size: u32) -> Vec<u8> {
    sample_icon(size, |nx, ny| {
        // Spiral rings on top
        let rings = [0.30, 0.43, 0.57, 0.70];
        for &rx in &rings {
            if in_rrect(nx, ny, rx - 0.03, 0.08, 0.06, 0.13, 0.03) {
                return Some((226.0, 232.0, 240.0, 1.0));
            }
        }
        if !in_rrect(nx, ny, 0.18, 0.15, 0.64, 0.77, 0.09) {
            return None;
        }
        if ny >= 0.80 {
            return Some((245.0, 158.0, 11.0, 1.0));
        }
        // Ruled text lines
        if in_rrect(nx, ny, 0.29, 0.34, 0.42, 0.06, 0.03)
            || in_rrect(nx, ny, 0.29, 0.48, 0.42, 0.06, 0.03)
            || in_rrect(nx, ny, 0.29, 0.62, 0.28, 0.06, 0.03)
        {
            return Some((30.0, 58.0, 95.0, 1.0));
        }
        Some((56.0, 189.0, 248.0, 1.0))
    })
}

/// Super Panel: Screenshot / Screenshot Pin (sky blue or coral red crop frame).
fn render_sp_crop_icon(size: u32, pinned: bool) -> Vec<u8> {
    let col = if pinned {
        (244.0, 63.0, 94.0, 1.0)
    } else {
        (56.0, 189.0, 248.0, 1.0)
    };
    sample_icon(size, |nx, ny| {
        let v_left = in_rrect(nx, ny, 0.22, 0.10, 0.09, 0.66, 0.03);
        let h_top = in_rrect(nx, ny, 0.10, 0.22, 0.66, 0.09, 0.03);
        let v_right = in_rrect(nx, ny, 0.69, 0.22, 0.09, 0.68, 0.03);
        let h_bot = in_rrect(nx, ny, 0.22, 0.69, 0.68, 0.09, 0.03);
        let pin_block = pinned && in_rrect(nx, ny, 0.56, 0.56, 0.34, 0.34, 0.07);
        if pin_block || v_left || h_top || v_right || h_bot {
            Some(col)
        } else {
            None
        }
    })
}

/// Super Panel: Color Picker (angled eyedropper with slate grip and coral gradient tube).
fn render_sp_pipette_icon(size: u32) -> Vec<u8> {
    sample_icon(size, |nx, ny| {
        // Rotate by 45 deg so dropper aligns vertically in local space
        let dx = nx - 0.5;
        let dy = ny - 0.5;
        let rx = dx * 0.707 + dy * 0.707 + 0.5;
        let ry = -dx * 0.707 + dy * 0.707 + 0.5;
        let bulb = in_rrect(rx, ry, 0.40, 0.10, 0.20, 0.22, 0.09);
        let collar = in_rrect(rx, ry, 0.32, 0.29, 0.36, 0.08, 0.04);
        let tube = in_rrect(rx, ry, 0.42, 0.36, 0.16, 0.46, 0.07);
        if bulb || collar {
            Some((120.0, 128.0, 142.0, 1.0))
        } else if tube {
            let t = ((ry - 0.36) / 0.46).clamp(0.0, 1.0);
            Some((248.0 - 20.0 * t, 113.0 - 30.0 * t, 113.0 - 25.0 * t, 1.0))
        } else {
            None
        }
    })
}

/// Deterministic high-craft gradient badge for any third-party plugin without a custom `logo.png`.
fn render_procedural_plugin_icon(seed: &str, size: u32) -> Vec<u8> {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in seed.bytes() {
        hash ^= b as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    const PALETTES: &[((f32, f32, f32), (f32, f32, f32))] = &[
        ((59.0, 130.0, 246.0), (37.0, 99.0, 235.0)),   // Electric Blue
        ((16.0, 185.0, 129.0), (5.0, 150.0, 105.0)),   // Emerald
        ((139.0, 92.0, 246.0), (109.0, 40.0, 217.0)),  // Violet
        ((245.0, 158.0, 11.0), (217.0, 119.0, 6.0)),   // Amber
        ((244.0, 63.0, 94.0), (225.0, 29.0, 72.0)),    // Rose
        ((6.0, 182.0, 212.0), (8.0, 145.0, 178.0)),    // Cyan
        ((236.0, 72.0, 153.0), (190.0, 24.0, 93.0)),   // Pink
        ((99.0, 102.0, 241.0), (67.0, 56.0, 202.0)),   // Indigo
        ((249.0, 115.0, 22.0), (234.0, 88.0, 12.0)),   // Orange
        ((20.0, 184.0, 166.0), (13.0, 148.0, 136.0)),  // Teal
        ((168.0, 85.0, 247.0), (126.0, 34.0, 206.0)),  // Purple
        ((14.0, 165.0, 233.0), (2.0, 132.0, 199.0)),   // Sky
    ];
    let (c1, c2) = PALETTES[(hash as usize) % PALETTES.len()];
    let glyph = ((hash >> 8) as usize) % 6;

    sample_icon(size, |nx, ny| {
        if !in_rrect(nx, ny, 0.08, 0.08, 0.84, 0.84, 0.22) {
            return None;
        }
        let dx = nx - 0.5;
        let dy = ny - 0.5;
        let in_mark = match glyph {
            // 0: Four-point sparkle star
            0 => (dx.abs().powf(0.6) + dy.abs().powf(0.6)) <= 0.44,
            // 1: Diamond prism with inner ring
            1 => {
                let md = dx.abs() + dy.abs();
                (0.14..=0.30).contains(&md)
            }
            // 2: Stacked layers
            2 => {
                in_rrect(nx, ny, 0.26, 0.28, 0.48, 0.11, 0.05)
                    || in_rrect(nx, ny, 0.26, 0.45, 0.48, 0.11, 0.05)
                    || in_rrect(nx, ny, 0.26, 0.62, 0.34, 0.11, 0.05)
            }
            // 3: 2x2 Bento grid tiles
            3 => {
                in_rrect(nx, ny, 0.26, 0.26, 0.20, 0.20, 0.05)
                    || in_rrect(nx, ny, 0.54, 0.26, 0.20, 0.20, 0.05)
                    || in_rrect(nx, ny, 0.26, 0.54, 0.20, 0.20, 0.05)
                    || in_rrect(nx, ny, 0.54, 0.54, 0.20, 0.20, 0.05)
            }
            // 4: Concentric target ring
            4 => {
                let d = (dx * dx + dy * dy).sqrt();
                (0.18..=0.28).contains(&d) || d <= 0.09
            }
            // 5: Bold diagonal bolt / chevron
            _ => {
                let d1 = (dx + dy * 0.65).abs();
                (0.24..=0.76).contains(&ny) && d1 <= 0.095
            }
        };
        if in_mark {
            Some((255.0, 255.0, 255.0, 0.96))
        } else {
            let t = (nx * 0.4 + ny * 0.6).clamp(0.0, 1.0);
            Some((
                c1.0 + (c2.0 - c1.0) * t,
                c1.1 + (c2.1 - c1.1) * t,
                c1.2 + (c2.2 - c1.2) * t,
                1.0,
            ))
        }
    })
}

fn in_rrect(px: f32, py: f32, x: f32, y: f32, w: f32, h: f32, r: f32) -> bool {
    if px < x || px > x + w || py < y || py > y + h {
        return false;
    }
    let rx = if px < x + r {
        (x + r) - px
    } else if px > x + w - r {
        px - (x + w - r)
    } else {
        0.0
    };
    let ry = if py < y + r {
        (y + r) - py
    } else if py > y + h - r {
        py - (y + h - r)
    } else {
        0.0
    };
    rx * rx + ry * ry <= r * r
}

fn extract_shell_icon(target: &str, file_attrs: u32, flags: u32) -> Option<Bitmap> {
    let wide: Vec<u16> = OsStr::new(target)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let mut info: SHFILEINFOW = unsafe { std::mem::zeroed() };
    let res = unsafe {
        SHGetFileInfoW(
            wide.as_ptr(),
            file_attrs,
            &mut info,
            std::mem::size_of::<SHFILEINFOW>() as u32,
            flags,
        )
    };
    if res == 0 || info.hIcon.is_null() {
        return None;
    }
    let bmp = hicon_to_bitmap(info.hIcon);
    unsafe {
        DestroyIcon(info.hIcon);
    }
    bmp
}

fn hicon_to_bitmap(hicon: HICON) -> Option<Bitmap> {
    let mut icon_info: ICONINFO = unsafe { std::mem::zeroed() };
    if unsafe { GetIconInfo(hicon, &mut icon_info) } == 0 {
        return None;
    }

    let color_bmp = icon_info.hbmColor;
    let mask_bmp = icon_info.hbmMask;
    let result = if !color_bmp.is_null() {
        read_hbitmap_rgba(color_bmp, mask_bmp)
    } else {
        None
    };

    unsafe {
        if !color_bmp.is_null() {
            DeleteObject(color_bmp as _);
        }
        if !mask_bmp.is_null() {
            DeleteObject(mask_bmp as _);
        }
    }
    result
}

fn read_hbitmap_rgba(color_bmp: HBITMAP, mask_bmp: HBITMAP) -> Option<Bitmap> {
    let mut bm: BITMAP = unsafe { std::mem::zeroed() };
    let got = unsafe {
        GetObjectW(
            color_bmp as _,
            std::mem::size_of::<BITMAP>() as i32,
            &mut bm as *mut _ as *mut _,
        )
    };
    if got == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
        return None;
    }

    let w = bm.bmWidth as u32;
    let h = bm.bmHeight as u32;
    let mut bi: BITMAPINFO = unsafe { std::mem::zeroed() };
    bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    bi.bmiHeader.biWidth = bm.bmWidth;
    bi.bmiHeader.biHeight = -bm.bmHeight;
    bi.bmiHeader.biPlanes = 1;
    bi.bmiHeader.biBitCount = 32;
    bi.bmiHeader.biCompression = BI_RGB;

    let mut bgra = vec![0u8; (w * h * 4) as usize];
    let hdc = unsafe { CreateCompatibleDC(std::ptr::null_mut()) };
    if hdc.is_null() {
        return None;
    }
    let old = unsafe { SelectObject(hdc, color_bmp as _) };
    let lines = unsafe {
        GetDIBits(
            hdc,
            color_bmp,
            0,
            h,
            bgra.as_mut_ptr() as *mut _,
            &mut bi,
            DIB_RGB_COLORS,
        )
    };
    unsafe {
        SelectObject(hdc, old);
    }

    if lines == 0 {
        unsafe {
            DeleteDC(hdc);
        }
        return None;
    }

    let has_alpha = bgra.chunks_exact(4).any(|px| px[3] != 0);
    if !has_alpha && !mask_bmp.is_null() {
        let mut mask_bgra = vec![0u8; (w * h * 4) as usize];
        let old_m = unsafe { SelectObject(hdc, mask_bmp as _) };
        let ml = unsafe {
            GetDIBits(
                hdc,
                mask_bmp,
                0,
                h,
                mask_bgra.as_mut_ptr() as *mut _,
                &mut bi,
                DIB_RGB_COLORS,
            )
        };
        unsafe {
            SelectObject(hdc, old_m);
        }
        if ml > 0 {
            for (px, mpx) in bgra.chunks_exact_mut(4).zip(mask_bgra.chunks_exact(4)) {
                px[3] = if mpx[0] == 0 { 255 } else { 0 };
            }
        }
    }

    unsafe {
        DeleteDC(hdc);
    }

    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2);
    }

    Bitmap::from_rgba(w, h, bgra)
}

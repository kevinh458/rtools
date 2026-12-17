use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Mutex;
use std::thread::{self, JoinHandle};

use windows_sys::Win32::Foundation::{BOOL, CloseHandle, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{
    DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmSetWindowAttribute,
};
use windows_sys::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetDC, GetDeviceCaps, GetMonitorInfoW, GetPixel, HDC, HMONITOR,
    LOGPIXELSX, MONITOR_DEFAULTTONEAREST, MONITORINFOEXW, MonitorFromPoint, ReleaseDC,
};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, GetClipboardData, GetClipboardSequenceNumber, OpenClipboard,
};
use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_SZ, RegCloseKey, RegDeleteValueW,
    RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
};
use windows_sys::Win32::System::Threading::{
    AttachThreadInput, GetCurrentThreadId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows_sys::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetFocus, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYEVENTF_KEYUP, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEINPUT, SendInput,
    SetActiveWindow, SetFocus, VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU,
    VK_RCONTROL, VK_RMENU, VK_RSHIFT, VK_RWIN, VK_SHIFT,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, BringWindowToTop, CallNextHookEx, DispatchMessageW,
    EVENT_SYSTEM_FOREGROUND, EnumWindows, GA_ROOTOWNER, GW_OWNER, GWL_EXSTYLE, GetAncestor,
    GetCursorPos, GetForegroundWindow, GetMessageW, GetWindow, GetWindowLongPtrW, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, HHOOK, HWND_NOTOPMOST,
    HWND_TOPMOST, IsIconic, IsWindowVisible, KBDLLHOOKSTRUCT, LWA_ALPHA, MSG, MSLLHOOKSTRUCT,
    PM_NOREMOVE, PeekMessageW, PostThreadMessageW, SW_RESTORE, SWP_FRAMECHANGED, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetCursorPos, SetForegroundWindow,
    SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos, SetWindowsHookExW, ShowWindow,
    TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WINEVENT_OUTOFCONTEXT,
    WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_MOUSEMOVE, WM_QUIT, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_USER, WM_XBUTTONDOWN, WS_EX_APPWINDOW,
    WS_EX_LAYERED, WS_EX_TOOLWINDOW, WindowFromPoint,
};

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

const CF_UNICODETEXT: u32 = 13;
const MAX_CLIPBOARD_CHARS: usize = 2 * 1024 * 1024;

/// Returns the Windows system-wide clipboard sequence number.
/// Increments every time any application updates the clipboard.
pub fn clipboard_sequence_number() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

/// Reads plain Unicode text directly from the Windows clipboard without spawning any process.
/// Returns `None` if the clipboard is busy, does not contain text, is empty, or exceeds 2M chars.
pub fn read_clipboard_text() -> Option<String> {
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return None;
        }
        let result = (|| {
            let handle = GetClipboardData(CF_UNICODETEXT);
            if handle.is_null() {
                return None;
            }
            let ptr = GlobalLock(handle as _) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let mut len = 0usize;
            while len < MAX_CLIPBOARD_CHARS && *ptr.add(len) != 0 {
                len += 1;
            }
            let slice = std::slice::from_raw_parts(ptr, len);
            let text = String::from_utf16_lossy(slice);
            GlobalUnlock(handle as _);
            if text.trim().is_empty() {
                None
            } else {
                Some(text)
            }
        })();
        CloseClipboard();
        result
    }
}

/// Opens a file, folder, URL, or executable via Windows ShellExecute (`cmd /C start`).
pub fn shell_open(target: &str) -> Result<(), String> {
    let mut cmd = Command::new("cmd");
    cmd.args(["/C", "start", "", target])
        .creation_flags(CREATE_NO_WINDOW);
    cmd.spawn().map_err(|e| format!("打开失败: {e}"))?;
    Ok(())
}

/// Launches an executable or shortcut with UAC administrator elevation (`RunAs`).
pub fn shell_open_as_admin(target: &str, args: &[&str]) -> Result<(), String> {
    let target_esc = target.replace('\'', "''");
    let ps_cmd = if args.is_empty() {
        format!("Start-Process -FilePath '{target_esc}' -Verb RunAs")
    } else {
        let arg_list = args
            .iter()
            .map(|a| format!("'{}'", a.replace('\'', "''")))
            .collect::<Vec<_>>()
            .join(",");
        format!("Start-Process -FilePath '{target_esc}' -ArgumentList @({arg_list}) -Verb RunAs")
    };
    Command::new("powershell.exe")
        .args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps_cmd])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .map_err(|e| format!("以管理员身份启动失败: {e}"))?;
    Ok(())
}

/// Resolves a `.lnk` shortcut's real target path if available, otherwise returns the original path.
pub fn resolve_shortcut_target(path: &str) -> String {
    if !path.to_ascii_lowercase().ends_with(".lnk") {
        return path.to_string();
    }
    let escaped = path.replace('\'', "''");
    let script = format!(
        "[Console]::OutputEncoding=[System.Text.Encoding]::UTF8; $s=(New-Object -ComObject WScript.Shell).CreateShortcut('{escaped}'); if($s.TargetPath){{Write-Output $s.TargetPath}}"
    );
    if let Ok(out) = Command::new("powershell.exe")
        .args(["-NoProfile", "-Command", &script])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        && out.status.success()
    {
        let resolved = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !resolved.is_empty() && Path::new(&resolved).exists() {
            return resolved;
        }
    }
    path.to_string()
}

/// Launches an executable directly with optional arguments.
pub fn spawn_detached(exe: &str, args: &[&str]) -> Result<(), String> {
    let mut cmd = Command::new(exe);
    cmd.args(args).creation_flags(CREATE_NO_WINDOW);
    cmd.spawn().map_err(|e| format!("启动 {exe} 失败: {e}"))?;
    Ok(())
}

/// Launches a UWP / Windows Start App by its `AppUserModelID`.
pub fn open_uwp_app(app_id: &str) -> Result<(), String> {
    let arg = format!("shell:AppsFolder\\{app_id}");
    spawn_detached("explorer.exe", &[&arg])
}

/// Reveals a file or folder in Windows Explorer (`explorer /select,<path>`).
pub fn reveal_in_explorer(path: &str) -> Result<(), String> {
    let arg = format!("/select,{path}");
    spawn_detached("explorer.exe", &[&arg])
}

/// Opens Windows Terminal (or PowerShell fallback) at the given directory or parent directory.
pub fn open_terminal_at(path: &str, is_dir: bool) -> Result<(), String> {
    let dir = if is_dir {
        path.to_string()
    } else {
        Path::new(path)
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string())
    };
    if Command::new("wt.exe")
        .args(["-d", &dir])
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
        .is_ok()
    {
        return Ok(());
    }
    let escaped = dir.replace('\'', "''");
    Command::new("powershell.exe")
        .args([
            "-NoExit",
            "-Command",
            &format!("Set-Location -LiteralPath '{escaped}'"),
        ])
        .spawn()
        .map_err(|e| format!("无法打开终端: {e}"))?;
    Ok(())
}

/// Copies a file object to the Windows clipboard (can be pasted directly into Explorer/WeChat).
pub fn copy_file_to_clipboard(path: &str) -> Result<(), String> {
    let escaped = path.replace('\'', "''");
    let out = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-STA",
            "-Command",
            &format!("Set-Clipboard -Path '{escaped}'"),
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("复制文件失败: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Flushes Windows DNS resolver cache (`ipconfig /flushdns`).
pub fn flush_dns() -> Result<String, String> {
    let out = Command::new("ipconfig.exe")
        .arg("/flushdns")
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("执行 ipconfig 失败: {e}"))?;
    if out.status.success() {
        Ok("DNS 缓存已刷新".to_string())
    } else {
        Err("刷新 DNS 缓存失败".to_string())
    }
}

/// Writes `content` to `dest_path`, automatically elevating with UAC if direct write fails with permission denied.
pub fn write_file_elevated(dest_path: &str, content: &str) -> Result<(), String> {
    if std::fs::write(dest_path, content).is_ok() {
        return Ok(());
    }

    let tmp = std::env::temp_dir().join(format!(
        "rtools_elevated_{}.tmp",
        std::process::id()
    ));
    std::fs::write(&tmp, content).map_err(|e| format!("写入临时文件失败: {e}"))?;

    let src_esc = tmp.to_string_lossy().replace('\'', "''");
    let dst_esc = dest_path.replace('\'', "''");
    let ps_cmd = format!(
        "$p = Start-Process -FilePath 'powershell.exe' -Verb RunAs -WindowStyle Hidden -Wait -PassThru -ArgumentList @('-NoProfile','-Command','Copy-Item -LiteralPath ''{src_esc}'' -Destination ''{dst_esc}'' -Force; ipconfig /flushdns | Out-Null'); exit $p.ExitCode"
    );

    let out = Command::new("powershell.exe")
        .args(["-NoProfile", "-Command", &ps_cmd])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("提权写入失败: {e}"))?;

    let _ = std::fs::remove_file(&tmp);

    if out.status.success() {
        Ok(())
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if err.is_empty() {
            Err("用户取消了管理员授权或写入失败".to_string())
        } else {
            Err(format!("提权写入失败: {err}"))
        }
    }
}

// ---------------------------------------------------------------------------
// Native Win32 Window Polish (Instant Show, Rounded Corners, No Taskbar Icon)
// ---------------------------------------------------------------------------

/// Configures a launcher window with:
/// - Native Windows 11 rounded corners (`DWMWCP_ROUND`)
/// - Disabled sluggish DWM show/hide transition animation (`DWMWA_TRANSITIONS_FORCEDISABLED`)
/// - Optional `WS_EX_TOOLWINDOW` (and removing `WS_EX_APPWINDOW`) so no taskbar button appears
pub fn configure_launcher_window(hwnd_raw: isize, skip_taskbar: bool) {
    if hwnd_raw == 0 {
        return;
    }
    let hwnd = hwnd_raw as HWND;
    unsafe {
        // 1. Native Windows 11 hardware rounded corners + drop shadow
        let corner_pref: u32 = DWMWCP_ROUND as u32;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE as u32,
            &corner_pref as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );

        // 2. Disable Windows' sluggish built-in DWM fade/zoom animation on ShowWindow/Hide
        let disable_transitions: BOOL = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED as u32,
            &disable_transitions as *const BOOL as *const _,
            std::mem::size_of::<BOOL>() as u32,
        );

        // 3. Enforce taskbar exclusion for the main launcher window (tray-only mode)
        if skip_taskbar {
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let desired = (ex | (WS_EX_TOOLWINDOW as isize)) & !(WS_EX_APPWINDOW as isize);
            if desired != ex {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, desired);
                SetWindowPos(
                    hwnd,
                    std::ptr::null_mut(),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );
            }
        }
    }
}

/// Applies smooth window alpha (`0..=255`) using `WS_EX_LAYERED` for silky fade-in animation.
/// Restores non-layered mode when `alpha == 255` and `release_layered == true` to avoid extra DWM cost.
pub fn set_window_alpha(hwnd_raw: isize, alpha: u8, release_layered: bool) {
    if hwnd_raw == 0 {
        return;
    }
    let hwnd = hwnd_raw as HWND;
    unsafe {
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let has_layered = (ex & (WS_EX_LAYERED as isize)) != 0;
        if alpha == 255 && release_layered {
            if has_layered {
                SetLayeredWindowAttributes(hwnd, 0, 255, LWA_ALPHA);
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex & !(WS_EX_LAYERED as isize));
            }
            return;
        }
        if !has_layered {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | (WS_EX_LAYERED as isize));
        }
        SetLayeredWindowAttributes(hwnd, 0, alpha, LWA_ALPHA);
    }
}

/// Returns whether `hwnd_raw` is currently visible at the Win32 level (`WS_VISIBLE`).
pub fn is_hwnd_visible(hwnd_raw: isize) -> bool {
    if hwnd_raw == 0 {
        return false;
    }
    unsafe { IsWindowVisible(hwnd_raw as HWND) != 0 }
}

/// Returns whether `hwnd_raw` is currently the active Windows foreground window.
pub fn is_hwnd_foreground(hwnd_raw: isize) -> bool {
    if hwnd_raw == 0 {
        return false;
    }
    unsafe { GetForegroundWindow() == hwnd_raw as HWND }
}

/// Returns whether `hwnd_raw` itself OR a native Win32 dialog/popup owned by `hwnd_raw`
/// (such as a file/folder picker dialog) is currently the active Windows foreground window.
pub fn is_hwnd_or_owned_foreground(hwnd_raw: isize) -> bool {
    if hwnd_raw == 0 {
        return false;
    }
    let target = hwnd_raw as HWND;
    unsafe {
        let fg = GetForegroundWindow();
        if fg.is_null() {
            return false;
        }
        if fg == target {
            return true;
        }
        if GetWindow(fg, GW_OWNER) == target {
            return true;
        }
        GetAncestor(fg, GA_ROOTOWNER) == target
    }
}

/// Reliably brings an already-visible `hwnd_raw` to foreground and grabs keyboard focus
/// even when invoked from a global hotkey while another app (including UWP/elevated) is active.
/// Returns `true` if `hwnd_raw` is now the Windows foreground window.
pub fn force_focus_hwnd(hwnd_raw: isize, keep_topmost: bool) -> bool {
    if hwnd_raw == 0 {
        return false;
    }
    let hwnd = hwnd_raw as HWND;
    unsafe {
        if IsIconic(hwnd) != 0 {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let fg = GetForegroundWindow();
        let fg_tid = if !fg.is_null() {
            GetWindowThreadProcessId(fg, std::ptr::null_mut())
        } else {
            0
        };
        let cur_tid = GetCurrentThreadId();
        let attached =
            fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, 1) != 0;

        // Briefly lift Z-order so the launcher cleanly rises above normal windows before activation
        let _ = SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        if !keep_topmost {
            let _ = SetWindowPos(hwnd, HWND_NOTOPMOST, 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
        }

        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetActiveWindow(hwnd);
        let _ = SetFocus(hwnd);
        if attached {
            let _ = AttachThreadInput(cur_tid, fg_tid, 0);
        }

        // Fallback when Windows Foreground Lock or UIPI rejected SetForegroundWindow:
        // inject a harmless unassigned key-up (0xFF, NEVER Alt/Ctrl/Shift/Win so physically held
        // hotkey modifiers stay intact in GetAsyncKeyState / LLKHF_ALTDOWN) to satisfy
        // Windows' foreground activation check, then activate & focus again.
        if GetForegroundWindow() != hwnd {
            let dummy = INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: 0xFF,
                        wScan: 0,
                        dwFlags: KEYEVENTF_KEYUP,
                        time: 0,
                        dwExtraInfo: 0,
                    },
                },
            };
            let _ = SendInput(1, &dummy, std::mem::size_of::<INPUT>() as i32);
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
            let _ = SetActiveWindow(hwnd);
            let _ = SetFocus(hwnd);
        }

        GetForegroundWindow() == hwnd
    }
}

/// Ensures Win32 keyboard focus is attached to `hwnd_raw` whenever it is already the foreground
/// window (e.g. after modal OS window dragging or non-client transitions).
pub fn ensure_hwnd_keyboard_focus(hwnd_raw: isize) {
    if hwnd_raw == 0 {
        return;
    }
    let hwnd = hwnd_raw as HWND;
    unsafe {
        if GetForegroundWindow() == hwnd && GetFocus() != hwnd {
            let _ = SetFocus(hwnd);
        }
    }
}

/// Returns the work area `(x, y, width, height)` in physical pixels of the monitor
/// currently containing the mouse cursor.
pub fn cursor_monitor_work_area() -> Option<(i32, i32, i32, i32)> {
    unsafe {
        let mut pt: POINT = std::mem::zeroed();
        if GetCursorPos(&mut pt) == 0 {
            return None;
        }
        let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        if hmon.is_null() {
            return None;
        }
        let mut info: MONITORINFOEXW = std::mem::zeroed();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(hmon, &mut info.monitorInfo as *mut _) == 0 {
            return None;
        }
        let r = info.monitorInfo.rcWork;
        Some((r.left, r.top, r.right - r.left, r.bottom - r.top))
    }
}

/// Returns the current Windows desktop DPI scale factor (e.g. `1.0`, `1.25`, `1.5`, `2.0`).
pub fn system_dpi_scale() -> f32 {
    unsafe {
        let hdc = GetDC(std::ptr::null_mut());
        if hdc.is_null() {
            return 1.0;
        }
        let dpi = GetDeviceCaps(hdc, LOGPIXELSX as i32);
        ReleaseDC(std::ptr::null_mut(), hdc);
        if dpi > 0 {
            (dpi as f32 / 96.0).clamp(1.0, 4.0)
        } else {
            1.0
        }
    }
}

/// Returns the cursor monitor's work area `(x, y, width, height)` in approximate logical pixels
/// (suitable as a cold-start fallback before `cpui::Ui::monitors()` is available).
pub fn cursor_monitor_work_area_logical() -> Option<(f32, f32, f32, f32)> {
    let (mx, my, mw, mh) = cursor_monitor_work_area()?;
    let scale = system_dpi_scale();
    Some((
        mx as f32 / scale,
        my as f32 / scale,
        mw as f32 / scale,
        mh as f32 / scale,
    ))
}

// ---------------------------------------------------------------------------
// Startup Registry Management (HKCU\Software\Microsoft\Windows\CurrentVersion\Run)
// ---------------------------------------------------------------------------

const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE_NAME: &str = "RTools";

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

pub fn is_auto_start_enabled() -> bool {
    let subkey = to_wide(RUN_SUBKEY);
    let val_name = to_wide(RUN_VALUE_NAME);
    unsafe {
        let mut hkey: HKEY = std::ptr::null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return false;
        }
        let exists = RegQueryValueExW(
            hkey,
            val_name.as_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        ) == 0;
        RegCloseKey(hkey);
        exists
    }
}

pub fn set_auto_start(enabled: bool) -> Result<(), String> {
    let subkey = to_wide(RUN_SUBKEY);
    let val_name = to_wide(RUN_VALUE_NAME);
    unsafe {
        let mut hkey: HKEY = std::ptr::null_mut();
        let rc = RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_WRITE, &mut hkey);
        if rc != 0 {
            return Err(format!("无法打开开机自启注册表项 (错误码 {rc})"));
        }
        let res = if enabled {
            let exe = std::env::current_exe()
                .map_err(|e| format!("获取程序路径失败: {e}"))?
                .to_string_lossy()
                .into_owned();
            let quoted = format!("\"{exe}\"");
            let data = to_wide(&quoted);
            let bytes = std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * 2);
            let st = RegSetValueExW(
                hkey,
                val_name.as_ptr(),
                0,
                REG_SZ,
                bytes.as_ptr(),
                bytes.len() as u32,
            );
            if st == 0 {
                Ok(())
            } else {
                Err(format!("写入开机自启失败 (错误码 {st})"))
            }
        } else {
            let _ = RegDeleteValueW(hkey, val_name.as_ptr());
            Ok(())
        };
        RegCloseKey(hkey);
        res
    }
}

// ---------------------------------------------------------------------------
// Desktop Monitors & Visible Windows Enumeration (for Screen Recorder)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct DisplayMonitorInfo {
    pub index: usize,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub is_primary: bool,
}

#[derive(Debug, Clone)]
pub struct DesktopWindowInfo {
    pub hwnd: isize,
    pub title: String,
    pub process_name: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Enumerates all active desktop monitors with their virtual desktop coordinates.
pub fn list_display_monitors() -> Vec<DisplayMonitorInfo> {
    unsafe extern "system" fn enum_cb(
        hmon: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        lparam: LPARAM,
    ) -> BOOL {
        unsafe {
            let list = &mut *(lparam as *mut Vec<DisplayMonitorInfo>);
            let mut info: MONITORINFOEXW = std::mem::zeroed();
            info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
            if GetMonitorInfoW(hmon, &mut info.monitorInfo as *mut _) != 0 {
                let r = info.monitorInfo.rcMonitor;
                let primary = (info.monitorInfo.dwFlags & 1) != 0;
                let idx = list.len();
                let w = r.right - r.left;
                let h = r.bottom - r.top;
                let name = if primary {
                    format!("主显示器 ({w}×{h})")
                } else {
                    format!("显示器 {} ({w}×{h})", idx + 1)
                };
                list.push(DisplayMonitorInfo {
                    index: idx,
                    name,
                    x: r.left,
                    y: r.top,
                    width: w,
                    height: h,
                    is_primary: primary,
                });
            }
            1
        }
    }

    let mut list: Vec<DisplayMonitorInfo> = Vec::new();
    unsafe {
        EnumDisplayMonitors(
            std::ptr::null_mut(),
            std::ptr::null(),
            Some(enum_cb),
            (&mut list as *mut Vec<DisplayMonitorInfo>) as LPARAM,
        );
    }
    list
}

/// Enumerates all visible top-level application windows on the desktop for Window Recording.
pub fn list_visible_windows() -> Vec<DesktopWindowInfo> {
    unsafe extern "system" fn enum_win_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        unsafe {
            if IsWindowVisible(hwnd) == 0 || IsIconic(hwnd) != 0 {
                return 1;
            }
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            if (ex & (WS_EX_TOOLWINDOW as isize)) != 0 {
                return 1;
            }
            let len = GetWindowTextLengthW(hwnd);
            if len <= 0 {
                return 1;
            }
            let mut buf = vec![0u16; (len + 1) as usize];
            let got = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
            if got <= 0 {
                return 1;
            }
            let title = String::from_utf16_lossy(&buf[..got as usize])
                .trim()
                .to_string();
            if title.is_empty()
                || title == "Program Manager"
                || title == "Windows Input Experience"
                || title == "RTools"
            {
                return 1;
            }
            let mut rect: RECT = std::mem::zeroed();
            if GetWindowRect(hwnd, &mut rect) == 0 {
                return 1;
            }
            let w = rect.right - rect.left;
            let h = rect.bottom - rect.top;
            if w < 120 || h < 80 {
                return 1;
            }

            let mut pid: u32 = 0;
            GetWindowThreadProcessId(hwnd, &mut pid);
            let process_name = query_process_name(pid).unwrap_or_default();

            let list = &mut *(lparam as *mut Vec<DesktopWindowInfo>);
            list.push(DesktopWindowInfo {
                hwnd: hwnd as isize,
                title,
                process_name,
                x: rect.left,
                y: rect.top,
                width: w,
                height: h,
            });
            1
        }
    }

    let mut list: Vec<DesktopWindowInfo> = Vec::new();
    unsafe {
        EnumWindows(
            Some(enum_win_cb),
            (&mut list as *mut Vec<DesktopWindowInfo>) as LPARAM,
        );
    }
    list
}

/// Refreshes a window's current bounding box `(x, y, width, height)`.
pub fn get_window_rect(hwnd_raw: isize) -> Option<(i32, i32, i32, i32)> {
    if hwnd_raw == 0 {
        return None;
    }
    unsafe {
        let mut rect: RECT = std::mem::zeroed();
        if GetWindowRect(hwnd_raw as HWND, &mut rect) == 0 {
            return None;
        }
        let w = rect.right - rect.left;
        let h = rect.bottom - rect.top;
        if w > 0 && h > 0 {
            Some((rect.left, rect.top, w, h))
        } else {
            None
        }
    }
}

fn query_process_name(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut buf = vec![0u16; 512];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut size);
        CloseHandle(h);
        if ok == 0 || size == 0 {
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..size as usize]);
        Path::new(&full)
            .file_name()
            .and_then(|s| s.to_str())
            .map(|s| s.to_string())
    }
}

// ---------------------------------------------------------------------------
// Low-Level Global Hotkey Hook (WH_KEYBOARD_LL)
// ---------------------------------------------------------------------------
// Queries live OS modifier state (`LLKHF_ALTDOWN` + `GetAsyncKeyState`) instead of caching
// local modifier booleans, so:
// 1. Holding `Alt` across focus transitions and tapping `Space` repeatedly ALWAYS toggles cleanly
//    without ever leaking spaces into the search box (since RTools never
//    injects synthetic Alt key-ups when focusing).
// 2. Lost key-up events (e.g. UIPI when Alt+Tab moves into an elevated/UAC window, lock screen,
//    Alt+Shift IME switching, or third-party hooks swallowing Alt-up) can NEVER leave a stale
//    `HOOK_ALT_DOWN = true` that would later hijack plain `Space` while typing in Microsoft IME.

const LLKHF_ALTDOWN: u32 = 0x20;
const MOD_MASK_ALT: u32 = 1 << 0;
const MOD_MASK_CTRL: u32 = 1 << 1;
const MOD_MASK_SHIFT: u32 = 1 << 2;

static HOOK_TARGET_VK: AtomicU32 = AtomicU32::new(0);
static HOOK_TARGET_MODS: AtomicU32 = AtomicU32::new(0);
static HOOK_TRIGGER_DOWN: AtomicBool = AtomicBool::new(false);
static HOOK_SWALLOWED_DOWN: AtomicBool = AtomicBool::new(false);
static HOOK_SINK: Mutex<Option<(Sender<()>, cpui::Waker)>> = Mutex::new(None);

fn encode_mods(alt: bool, ctrl: bool, shift: bool) -> u32 {
    let mut m = 0;
    if alt {
        m |= MOD_MASK_ALT;
    }
    if ctrl {
        m |= MOD_MASK_CTRL;
    }
    if shift {
        m |= MOD_MASK_SHIFT;
    }
    m
}

unsafe fn async_down(vk: u16) -> bool {
    (unsafe { GetAsyncKeyState(vk as i32) } as u16 & 0x8000) != 0
}

unsafe extern "system" fn ll_keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && lparam != 0 {
        let kb = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
        let target_vk = HOOK_TARGET_VK.load(Ordering::Relaxed);
        if target_vk != 0 && kb.vkCode == target_vk {
            let msg = wparam as u32;
            let is_down = msg == WM_KEYDOWN || msg == WM_SYSKEYDOWN;
            let is_up = msg == WM_KEYUP || msg == WM_SYSKEYUP;

            if is_down {
                let alt_flag = (kb.flags & LLKHF_ALTDOWN) != 0;
                let alt_async = unsafe {
                    async_down(VK_MENU) || async_down(VK_LMENU) || async_down(VK_RMENU)
                };
                let alt = alt_flag || alt_async;

                let ctrl = unsafe {
                    async_down(VK_CONTROL) || async_down(VK_LCONTROL) || async_down(VK_RCONTROL)
                };
                let shift = unsafe {
                    async_down(VK_SHIFT) || async_down(VK_LSHIFT) || async_down(VK_RSHIFT)
                };
                let win = unsafe { async_down(VK_LWIN) || async_down(VK_RWIN) };

                let cur_mods = encode_mods(alt, ctrl, shift);
                let need_mods = HOOK_TARGET_MODS.load(Ordering::Relaxed);

                if need_mods != 0 && !win && cur_mods == need_mods {
                    let already_down = HOOK_TRIGGER_DOWN.swap(true, Ordering::SeqCst);
                    HOOK_SWALLOWED_DOWN.store(true, Ordering::SeqCst);
                    if !already_down
                        && let Ok(guard) = HOOK_SINK.try_lock()
                        && let Some((ref tx, ref waker)) = *guard
                    {
                        let _ = tx.send(());
                        waker.wake();
                    }
                    // Swallow BOTH initial press and auto-repeat so no stray keystroke
                    // (e.g. space) ever leaks into the search box or triggers system menu.
                    return 1;
                } else {
                    // Non-hotkey press of target key (e.g. normal Space while typing in IME):
                    // clear any stale flags if a prior hotkey key-up was lost to UIPI/lock screen.
                    if HOOK_TRIGGER_DOWN.load(Ordering::Relaxed) {
                        HOOK_TRIGGER_DOWN.store(false, Ordering::SeqCst);
                    }
                    if HOOK_SWALLOWED_DOWN.load(Ordering::Relaxed) {
                        HOOK_SWALLOWED_DOWN.store(false, Ordering::SeqCst);
                    }
                }
            } else if is_up {
                HOOK_TRIGGER_DOWN.store(false, Ordering::SeqCst);
                if HOOK_SWALLOWED_DOWN.swap(false, Ordering::SeqCst) {
                    return 1;
                }
            }
        }
    }
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

/// Dedicated Win32 low-level keyboard hook thread for reliable global hotkey interception.
pub struct GlobalHotkeyHook {
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
    rx: Receiver<()>,
}

impl GlobalHotkeyHook {
    pub fn start(
        vk: u32,
        alt: bool,
        ctrl: bool,
        shift: bool,
        waker: cpui::Waker,
    ) -> Option<Self> {
        let (tx, rx) = mpsc::channel();
        HOOK_TARGET_VK.store(vk, Ordering::SeqCst);
        HOOK_TARGET_MODS.store(encode_mods(alt, ctrl, shift), Ordering::SeqCst);
        HOOK_TRIGGER_DOWN.store(false, Ordering::SeqCst);
        HOOK_SWALLOWED_DOWN.store(false, Ordering::SeqCst);
        if let Ok(mut guard) = HOOK_SINK.lock() {
            *guard = Some((tx, waker));
        }

        let (ready_tx, ready_rx) = mpsc::channel::<Option<u32>>();
        let thread = thread::Builder::new()
            .name("rtools-ll-hotkey".into())
            .spawn(move || unsafe {
                let mut msg: MSG = std::mem::zeroed();
                let _ = PeekMessageW(&mut msg, std::ptr::null_mut(), WM_USER, WM_USER, PM_NOREMOVE);
                let tid = GetCurrentThreadId();
                let hmod = GetModuleHandleW(std::ptr::null());
                let hook: HHOOK = SetWindowsHookExW(
                    WH_KEYBOARD_LL,
                    Some(ll_keyboard_proc),
                    hmod,
                    0,
                );
                if hook.is_null() {
                    let _ = ready_tx.send(None);
                    return;
                }
                let _ = ready_tx.send(Some(tid));
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                let _ = UnhookWindowsHookEx(hook);
            })
            .ok()?;

        let tid = ready_rx
            .recv_timeout(std::time::Duration::from_secs(3))
            .ok()
            .flatten()?;

        Some(Self {
            thread_id: tid,
            thread: Some(thread),
            rx,
        })
    }

    pub fn update_hotkey(&self, vk: u32, alt: bool, ctrl: bool, shift: bool) {
        HOOK_TARGET_VK.store(vk, Ordering::SeqCst);
        HOOK_TARGET_MODS.store(encode_mods(alt, ctrl, shift), Ordering::SeqCst);
        HOOK_TRIGGER_DOWN.store(false, Ordering::SeqCst);
        HOOK_SWALLOWED_DOWN.store(false, Ordering::SeqCst);
    }

    /// Returns `true` if at least one hotkey press occurred since the last poll.
    pub fn poll_triggered(&self) -> bool {
        let mut fired = false;
        while self.rx.try_recv().is_ok() {
            fired = true;
        }
        fired
    }
}

impl Drop for GlobalHotkeyHook {
    fn drop(&mut self) {
        HOOK_TARGET_VK.store(0, Ordering::SeqCst);
        HOOK_TRIGGER_DOWN.store(false, Ordering::SeqCst);
        HOOK_SWALLOWED_DOWN.store(false, Ordering::SeqCst);
        if let Ok(mut guard) = HOOK_SINK.lock() {
            *guard = None;
        }
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0);
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

// ---------------------------------------------------------------------------
// Super Panel System Utilities (Cursor, Foreground Process, Show Desktop, Lock, Color Picker)
// ---------------------------------------------------------------------------

/// Returns the current mouse cursor position `(x, y)` in physical screen pixels.
pub fn cursor_pos() -> Option<(i32, i32)> {
    unsafe {
        let mut pt: POINT = std::mem::zeroed();
        if GetCursorPos(&mut pt) != 0 {
            Some((pt.x, pt.y))
        } else {
            None
        }
    }
}

/// Returns the process executable filename (e.g. `"chrome.exe"`) of the current foreground window.
pub fn foreground_process_name() -> Option<String> {
    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return None;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, &mut pid);
        query_process_name(pid)
    }
}

/// Returns the process executable filename of the window under screen coordinate `(x, y)`.
fn process_at_point(x: i32, y: i32) -> (u32, Option<String>) {
    unsafe {
        let hwnd = WindowFromPoint(POINT { x, y });
        let target = if hwnd.is_null() {
            GetForegroundWindow()
        } else {
            hwnd
        };
        if target.is_null() {
            return (0, None);
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(target, &mut pid);
        (pid, query_process_name(pid))
    }
}

/// Toggles showing the Windows desktop (`Win + D`).
pub fn show_desktop() {
    let inputs = [
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_LWIN,
                    wScan: 0,
                    dwFlags: 0,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: b'D' as u16,
                    wScan: 0,
                    dwFlags: 0,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: b'D' as u16,
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
        INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_LWIN,
                    wScan: 0,
                    dwFlags: KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        },
    ];
    unsafe {
        let _ = SendInput(
            inputs.len() as u32,
            inputs.as_ptr(),
            std::mem::size_of::<INPUT>() as i32,
        );
    }
}

/// Locks the Windows workstation immediately.
pub fn lock_workstation() {
    unsafe extern "system" {
        fn LockWorkStation() -> i32;
    }
    unsafe {
        let _ = LockWorkStation();
    }
}

/// Reads the RGB pixel color at physical screen coordinates `(x, y)`.
pub fn sample_screen_pixel(x: i32, y: i32) -> Option<(u8, u8, u8)> {
    unsafe {
        let hdc = GetDC(std::ptr::null_mut());
        if hdc.is_null() {
            return None;
        }
        let color = GetPixel(hdc, x, y);
        ReleaseDC(std::ptr::null_mut(), hdc);
        if color == u32::MAX {
            return None;
        }
        let r = (color & 0xFF) as u8;
        let g = ((color >> 8) & 0xFF) as u8;
        let b = ((color >> 16) & 0xFF) as u8;
        Some((r, g, b))
    }
}

// ---------------------------------------------------------------------------
// Low-Level Global Mouse Hook (WH_MOUSE_LL) for Super Panel
// ---------------------------------------------------------------------------
// For LongRightClick mode, we DEFER the initial `WM_RBUTTONDOWN` by swallowing it
// immediately so the underlying desktop/window NEVER sees a right-button press (preventing
// desktop icon selection, rubber-band drag capture, or instant right-down actions):
//   - Released before `long_press_ms`: replay synthetic `[RIGHTDOWN, RIGHTUP]` (normal context menu).
//   - Moved past drag threshold before `long_press_ms`: replay synthetic `RIGHTDOWN` at origin
//     and forward `RIGHTUP` on release via the same FIFO replay worker (normal right-drag).
//   - Held still for `long_press_ms`: emit Super Panel trigger and swallow the matching `RIGHTUP`.

#[derive(Debug, Clone)]
pub struct MouseTriggerEvent {
    pub screen_x: i32,
    pub screen_y: i32,
    pub fg_process: Option<String>,
}

const LLMHF_INJECTED: u32 = 0x0000_0001;
const RTOOLS_INJECTED_MOUSE_EXTRA: usize = 0x5254_4F4F; // "RTOO"
const RBTN_DRAG_THRESHOLD_PX: i32 = 8;

/// Right-button defer/replay state machine.
const RBTN_IDLE: u32 = 0;
/// Swallowed initial `WM_RBUTTONDOWN`; waiting for timer, drag move, or early release.
const RBTN_HOLDING: u32 = 1;
/// Replayed synthetic `RIGHTDOWN` (user dragged or chorded); matching `WM_RBUTTONUP` will be
/// queued to the same FIFO worker so DOWN always precedes UP.
const RBTN_PASSTHROUGH: u32 = 2;
/// Super Panel has already triggered; swallow the matching `WM_RBUTTONUP`.
const RBTN_TRIGGERED: u32 = 3;

#[derive(Debug, Clone, Copy)]
enum MouseReplayCmd {
    /// Normal short right-click: synthetic right-down + right-up.
    RightClick,
    /// Transition from deferred hold into real right-drag starting at `(ox, oy)` and returning to `(cx, cy)`.
    RightDownAt { ox: i32, oy: i32, cx: i32, cy: i32 },
    /// Matching right-up queued strictly after `RightDownAt` on the same FIFO worker.
    RightUp,
    /// Clean shutdown of the replay worker.
    Quit,
}

/// `0 = Disabled`, `1 = MiddleClick`, `2 = LongRightClick`, `3 = XButton1`, `4 = XButton2`
static MOUSE_HOOK_MODE: AtomicU32 = AtomicU32::new(0);
static MOUSE_LONG_PRESS_MS: AtomicU32 = AtomicU32::new(300);
static MOUSE_RBTN_STATE: AtomicU32 = AtomicU32::new(RBTN_IDLE);
static MOUSE_RBUTTON_GEN: AtomicU32 = AtomicU32::new(0);
static MOUSE_RDOWN_X: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
static MOUSE_RDOWN_Y: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
static MOUSE_HOOK_SINK: Mutex<Option<(Sender<MouseTriggerEvent>, cpui::Waker)>> = Mutex::new(None);
static MOUSE_REPLAY_TX: Mutex<Option<Sender<MouseReplayCmd>>> = Mutex::new(None);
static MOUSE_BLOCKED_APPS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn make_mouse_input(flags: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: RTOOLS_INJECTED_MOUSE_EXTRA,
            },
        },
    }
}

fn send_replay_cmd(cmd: MouseReplayCmd) {
    if let Ok(guard) = MOUSE_REPLAY_TX.try_lock()
        && let Some(ref tx) = *guard
    {
        let _ = tx.send(cmd);
    }
}

fn run_replay_cmd(cmd: MouseReplayCmd) {
    unsafe {
        match cmd {
            MouseReplayCmd::RightClick => {
                let inputs = [
                    make_mouse_input(MOUSEEVENTF_RIGHTDOWN),
                    make_mouse_input(MOUSEEVENTF_RIGHTUP),
                ];
                let _ = SendInput(
                    inputs.len() as u32,
                    inputs.as_ptr(),
                    std::mem::size_of::<INPUT>() as i32,
                );
            }
            MouseReplayCmd::RightDownAt { ox, oy, cx, cy } => {
                let _ = SetCursorPos(ox, oy);
                let input = make_mouse_input(MOUSEEVENTF_RIGHTDOWN);
                let _ = SendInput(1, &input, std::mem::size_of::<INPUT>() as i32);
                if cx != ox || cy != oy {
                    let _ = SetCursorPos(cx, cy);
                }
            }
            MouseReplayCmd::RightUp => {
                let input = make_mouse_input(MOUSEEVENTF_RIGHTUP);
                let _ = SendInput(1, &input, std::mem::size_of::<INPUT>() as i32);
            }
            MouseReplayCmd::Quit => {}
        }
    }
}

fn is_blocked_or_self(x: i32, y: i32) -> (bool, Option<String>) {
    let self_pid = std::process::id();
    let (pid, proc_name) = process_at_point(x, y);
    if pid == self_pid {
        return (true, proc_name);
    }
    if let Some(ref name) = proc_name
        && let Ok(blocked) = MOUSE_BLOCKED_APPS.try_lock()
    {
        let lower = name.to_ascii_lowercase();
        if blocked.iter().any(|b| {
            let b = b.trim().to_ascii_lowercase();
            !b.is_empty() && (lower == b || lower == format!("{b}.exe"))
        }) {
            return (true, proc_name);
        }
    }
    (false, proc_name)
}

fn emit_mouse_trigger(x: i32, y: i32, fg_process: Option<String>) {
    if let Ok(guard) = MOUSE_HOOK_SINK.try_lock()
        && let Some((ref tx, ref waker)) = *guard
    {
        let _ = tx.send(MouseTriggerEvent {
            screen_x: x,
            screen_y: y,
            fg_process,
        });
        waker.wake();
    }
}

/// Pure helper for drag distance check (also unit-tested).
fn exceeded_drag_threshold(ox: i32, oy: i32, x: i32, y: i32) -> bool {
    let dx = (x - ox) as i64;
    let dy = (y - oy) as i64;
    let limit = RBTN_DRAG_THRESHOLD_PX as i64;
    dx * dx + dy * dy > limit * limit
}

unsafe extern "system" fn ll_mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && lparam != 0 {
        let ms = unsafe { &*(lparam as *const MSLLHOOKSTRUCT) };
        // Always pass through our own replayed synthetic events so we never recurse.
        if (ms.flags & LLMHF_INJECTED) != 0 && ms.dwExtraInfo == RTOOLS_INJECTED_MOUSE_EXTRA {
            return unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) };
        }

        let msg = wparam as u32;
        let x = ms.pt.x;
        let y = ms.pt.y;
        let mode = MOUSE_HOOK_MODE.load(Ordering::Relaxed);

        // Always settle any in-flight deferred right-button state on WM_RBUTTONUP, even if
        // the user disabled or changed trigger mode mid-press.
        if msg == WM_RBUTTONUP {
            let prev = MOUSE_RBTN_STATE.swap(RBTN_IDLE, Ordering::SeqCst);
            match prev {
                RBTN_HOLDING => {
                    // Released before long-press threshold -> replay normal right-click!
                    send_replay_cmd(MouseReplayCmd::RightClick);
                    return 1;
                }
                RBTN_PASSTHROUGH => {
                    // Drag/chord in progress -> queue RightUp after RightDown on the same FIFO worker.
                    send_replay_cmd(MouseReplayCmd::RightUp);
                    return 1;
                }
                RBTN_TRIGGERED => {
                    // Super Panel already opened -> swallow release completely.
                    return 1;
                }
                _ => {}
            }
        }

        if mode != 0 {
            match mode {
                // Mode 1: Middle Click
                1 if msg == WM_MBUTTONDOWN => {
                    let (blocked, fg) = is_blocked_or_self(x, y);
                    if !blocked {
                        emit_mouse_trigger(x, y, fg);
                    }
                }
                // Mode 2: Long Press Right Mouse Button (defer & replay, zero bleed-through)
                2 => match msg {
                    WM_RBUTTONDOWN => {
                        let (blocked, _) = is_blocked_or_self(x, y);
                        if !blocked {
                            let gen_id = MOUSE_RBUTTON_GEN.fetch_add(1, Ordering::SeqCst) + 1;
                            MOUSE_RDOWN_X.store(x, Ordering::SeqCst);
                            MOUSE_RDOWN_Y.store(y, Ordering::SeqCst);
                            MOUSE_RBTN_STATE.store(RBTN_HOLDING, Ordering::SeqCst);
                            let delay_ms =
                                MOUSE_LONG_PRESS_MS.load(Ordering::Relaxed).clamp(150, 1200);
                            std::thread::spawn(move || {
                                std::thread::sleep(std::time::Duration::from_millis(
                                    delay_ms as u64,
                                ));
                                if MOUSE_RBUTTON_GEN.load(Ordering::SeqCst) != gen_id {
                                    return;
                                }
                                let ox = MOUSE_RDOWN_X.load(Ordering::Relaxed);
                                let oy = MOUSE_RDOWN_Y.load(Ordering::Relaxed);
                                let (cx, cy) = cursor_pos().unwrap_or((ox, oy));
                                if exceeded_drag_threshold(ox, oy, cx, cy) {
                                    return;
                                }
                                if MOUSE_RBTN_STATE
                                    .compare_exchange(
                                        RBTN_HOLDING,
                                        RBTN_TRIGGERED,
                                        Ordering::SeqCst,
                                        Ordering::SeqCst,
                                    )
                                    .is_ok()
                                {
                                    let (still_blocked, fg) = is_blocked_or_self(cx, cy);
                                    if !still_blocked {
                                        emit_mouse_trigger(cx, cy, fg);
                                    } else {
                                        // Unexpectedly over self/blocked window -> fall back cleanly
                                        MOUSE_RBTN_STATE.store(RBTN_IDLE, Ordering::SeqCst);
                                    }
                                }
                            });
                            // Swallow WM_RBUTTONDOWN immediately so desktop/apps don't select or capture!
                            return 1;
                        }
                    }
                    WM_MOUSEMOVE => {
                        if MOUSE_RBTN_STATE.load(Ordering::Relaxed) == RBTN_HOLDING {
                            let ox = MOUSE_RDOWN_X.load(Ordering::Relaxed);
                            let oy = MOUSE_RDOWN_Y.load(Ordering::Relaxed);
                            if exceeded_drag_threshold(ox, oy, x, y)
                                && MOUSE_RBTN_STATE
                                    .compare_exchange(
                                        RBTN_HOLDING,
                                        RBTN_PASSTHROUGH,
                                        Ordering::SeqCst,
                                        Ordering::SeqCst,
                                    )
                                    .is_ok()
                            {
                                // User is right-dragging: replay the deferred right-down at the origin.
                                send_replay_cmd(MouseReplayCmd::RightDownAt {
                                    ox,
                                    oy,
                                    cx: x,
                                    cy: y,
                                });
                            }
                        }
                    }
                    WM_LBUTTONDOWN => {
                        // Left+Right chord while holding -> hand right-down back to the OS immediately.
                        if MOUSE_RBTN_STATE
                            .compare_exchange(
                                RBTN_HOLDING,
                                RBTN_PASSTHROUGH,
                                Ordering::SeqCst,
                                Ordering::SeqCst,
                            )
                            .is_ok()
                        {
                            let ox = MOUSE_RDOWN_X.load(Ordering::Relaxed);
                            let oy = MOUSE_RDOWN_Y.load(Ordering::Relaxed);
                            send_replay_cmd(MouseReplayCmd::RightDownAt {
                                ox,
                                oy,
                                cx: x,
                                cy: y,
                            });
                        }
                    }
                    _ => {}
                },
                // Mode 3/4: XButton1 / XButton2
                3 | 4 if msg == WM_XBUTTONDOWN => {
                    let xbtn = (ms.mouseData >> 16) & 0xFFFF;
                    let want = if mode == 3 { 1 } else { 2 };
                    if xbtn == want {
                        let (blocked, fg) = is_blocked_or_self(x, y);
                        if !blocked {
                            emit_mouse_trigger(x, y, fg);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, wparam, lparam) }
}

/// Dedicated Win32 low-level mouse hook thread for Super Panel triggering.
pub struct GlobalMouseHook {
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
    replay_thread: Option<JoinHandle<()>>,
    rx: Receiver<MouseTriggerEvent>,
}

impl GlobalMouseHook {
    pub fn start(
        mode: u32,
        long_press_ms: u32,
        blocked_apps: Vec<String>,
        waker: cpui::Waker,
    ) -> Option<Self> {
        let (tx, rx) = mpsc::channel();
        let (replay_tx, replay_rx) = mpsc::channel::<MouseReplayCmd>();
        MOUSE_HOOK_MODE.store(mode, Ordering::SeqCst);
        MOUSE_LONG_PRESS_MS.store(long_press_ms.clamp(150, 1200), Ordering::SeqCst);
        MOUSE_RBTN_STATE.store(RBTN_IDLE, Ordering::SeqCst);
        if let Ok(mut b) = MOUSE_BLOCKED_APPS.lock() {
            *b = blocked_apps;
        }
        if let Ok(mut guard) = MOUSE_HOOK_SINK.lock() {
            *guard = Some((tx, waker));
        }
        if let Ok(mut guard) = MOUSE_REPLAY_TX.lock() {
            *guard = Some(replay_tx);
        }

        let replay_thread = thread::Builder::new()
            .name("rtools-mouse-replay".into())
            .spawn(move || {
                while let Ok(cmd) = replay_rx.recv() {
                    if matches!(cmd, MouseReplayCmd::Quit) {
                        break;
                    }
                    run_replay_cmd(cmd);
                }
            })
            .ok()?;

        let (ready_tx, ready_rx) = mpsc::channel::<Option<u32>>();
        let thread = thread::Builder::new()
            .name("rtools-ll-mouse".into())
            .spawn(move || unsafe {
                let mut msg: MSG = std::mem::zeroed();
                let _ = PeekMessageW(&mut msg, std::ptr::null_mut(), WM_USER, WM_USER, PM_NOREMOVE);
                let tid = GetCurrentThreadId();
                let hmod = GetModuleHandleW(std::ptr::null());
                let hook: HHOOK = SetWindowsHookExW(WH_MOUSE_LL, Some(ll_mouse_proc), hmod, 0);
                if hook.is_null() {
                    let _ = ready_tx.send(None);
                    return;
                }
                let _ = ready_tx.send(Some(tid));
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                let _ = UnhookWindowsHookEx(hook);
            })
            .ok()?;

        let tid = ready_rx
            .recv_timeout(std::time::Duration::from_secs(3))
            .ok()
            .flatten()?;

        Some(Self {
            thread_id: tid,
            thread: Some(thread),
            replay_thread: Some(replay_thread),
            rx,
        })
    }

    pub fn update_config(&self, mode: u32, long_press_ms: u32, blocked_apps: Vec<String>) {
        MOUSE_HOOK_MODE.store(mode, Ordering::SeqCst);
        MOUSE_LONG_PRESS_MS.store(long_press_ms.clamp(150, 1200), Ordering::SeqCst);
        if mode != 2 {
            // Reset any pending holding state if switching away from LongRightClick
            let _ = MOUSE_RBTN_STATE.compare_exchange(
                RBTN_HOLDING,
                RBTN_IDLE,
                Ordering::SeqCst,
                Ordering::SeqCst,
            );
        }
        if let Ok(mut b) = MOUSE_BLOCKED_APPS.lock() {
            *b = blocked_apps;
        }
    }

    pub fn poll_triggered(&self) -> Option<MouseTriggerEvent> {
        let mut latest = None;
        while let Ok(evt) = self.rx.try_recv() {
            latest = Some(evt);
        }
        latest
    }
}

impl Drop for GlobalMouseHook {
    fn drop(&mut self) {
        MOUSE_HOOK_MODE.store(0, Ordering::SeqCst);
        MOUSE_RBTN_STATE.store(RBTN_IDLE, Ordering::SeqCst);
        if let Ok(mut guard) = MOUSE_HOOK_SINK.lock() {
            *guard = None;
        }
        if let Ok(mut guard) = MOUSE_REPLAY_TX.lock() {
            if let Some(tx) = guard.take() {
                let _ = tx.send(MouseReplayCmd::Quit);
            }
        }
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0);
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        if let Some(t) = self.replay_thread.take() {
            let _ = t.join();
        }
    }
}

// ---------------------------------------------------------------------------
// Global Foreground Window Watcher (SetWinEventHook: EVENT_SYSTEM_FOREGROUND)
// ---------------------------------------------------------------------------
// Wakes the host immediately whenever Windows switches foreground focus to ANY
// window (including the desktop background, taskbar, another app, or a detached
// RTools window), so auto-hide on blur never relies solely on winit delivering
// `WindowEvent::Focused(false)`.

static FG_HOOK_CHANGED: AtomicBool = AtomicBool::new(false);
static FG_HOOK_LAST_HWND: AtomicIsize = AtomicIsize::new(0);
static FG_HOOK_WAKER: Mutex<Option<cpui::Waker>> = Mutex::new(None);

unsafe extern "system" fn win_event_foreground_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    _id_object: i32,
    _id_child: i32,
    _id_event_thread: u32,
    _dwms_event_time: u32,
) {
    let raw = hwnd as isize;
    let prev = FG_HOOK_LAST_HWND.swap(raw, Ordering::SeqCst);
    if raw != prev {
        FG_HOOK_CHANGED.store(true, Ordering::Release);
        if let Ok(guard) = FG_HOOK_WAKER.lock()
            && let Some(ref w) = *guard
        {
            w.wake();
        }
    }
}

/// Out-of-context Win32 `EVENT_SYSTEM_FOREGROUND` hook that wakes `cpui::Waker`
/// whenever the active desktop foreground window changes (zero CPU overhead while idle).
pub struct GlobalForegroundHook {
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
}

impl GlobalForegroundHook {
    pub fn start(waker: cpui::Waker) -> Option<Self> {
        FG_HOOK_CHANGED.store(false, Ordering::SeqCst);
        let initial_fg = unsafe { GetForegroundWindow() as isize };
        FG_HOOK_LAST_HWND.store(initial_fg, Ordering::SeqCst);
        if let Ok(mut guard) = FG_HOOK_WAKER.lock() {
            *guard = Some(waker);
        }

        let (ready_tx, ready_rx) = mpsc::channel::<Option<u32>>();
        let thread = thread::Builder::new()
            .name("rtools-fg-hook".into())
            .spawn(move || unsafe {
                let tid = GetCurrentThreadId();
                let mut msg: MSG = std::mem::zeroed();
                let _ = PeekMessageW(&mut msg, std::ptr::null_mut(), WM_USER, WM_USER, PM_NOREMOVE);

                let hook: HWINEVENTHOOK = SetWinEventHook(
                    EVENT_SYSTEM_FOREGROUND,
                    EVENT_SYSTEM_FOREGROUND,
                    std::ptr::null_mut(),
                    Some(win_event_foreground_proc),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT,
                );
                if hook.is_null() {
                    let _ = ready_tx.send(None);
                    return;
                }
                let _ = ready_tx.send(Some(tid));
                while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                let _ = UnhookWinEvent(hook);
            })
            .ok()?;

        let tid = ready_rx
            .recv_timeout(std::time::Duration::from_secs(3))
            .ok()
            .flatten()?;

        Some(Self {
            thread_id: tid,
            thread: Some(thread),
        })
    }

    /// Returns `true` if Windows reported a foreground window transition since the last poll.
    pub fn poll_changed(&self) -> bool {
        FG_HOOK_CHANGED.swap(false, Ordering::AcqRel)
    }
}

impl Drop for GlobalForegroundHook {
    fn drop(&mut self) {
        if let Ok(mut guard) = FG_HOOK_WAKER.lock() {
            *guard = None;
        }
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0);
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drag_threshold_uses_euclidean_distance() {
        assert!(!exceeded_drag_threshold(100, 100, 100, 100));
        assert!(!exceeded_drag_threshold(100, 100, 108, 100));
        assert!(!exceeded_drag_threshold(100, 100, 105, 105)); // 25 + 25 = 50 <= 64
        assert!(exceeded_drag_threshold(100, 100, 109, 100)); // 81 > 64
        assert!(exceeded_drag_threshold(100, 100, 106, 106)); // 72 > 64
    }

    #[test]
    fn system_dpi_scale_is_sane() {
        let s = system_dpi_scale();
        assert!((1.0..=4.0).contains(&s));
    }
}

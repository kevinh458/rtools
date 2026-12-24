use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Mutex;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use windows_sys::Win32::Foundation::{
    BOOL, CloseHandle, HWND, LPARAM, LRESULT, POINT, RECT, S_FALSE, S_OK, WPARAM,
};
use windows_sys::Win32::Graphics::Dwm::{
    DWMWA_TRANSITIONS_FORCEDISABLED, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmSetWindowAttribute,
};
use windows_sys::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetDC, GetDeviceCaps, GetMonitorInfoW, GetPixel, HDC, HMONITOR,
    LOGPIXELSX, MONITOR_DEFAULTTONEAREST, MONITORINFOEXW, MonitorFromPoint, ReleaseDC,
};
use windows_sys::Win32::System::Com::{
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, GetClipboardData, GetClipboardSequenceNumber, OpenClipboard,
};
use windows_sys::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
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
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, BringWindowToTop, CallNextHookEx, DispatchMessageW,
    EVENT_SYSTEM_FOREGROUND, EnumWindows, GA_ROOT, GA_ROOTOWNER, GW_OWNER, GWL_EXSTYLE,
    GetAncestor, GetCursorPos, GetForegroundWindow, GetMessageW, GetWindow, GetWindowLongPtrW,
    GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, HHOOK,
    HWND_NOTOPMOST, HWND_TOPMOST, IsIconic, IsWindowVisible, KBDLLHOOKSTRUCT, LWA_ALPHA, MSG,
    MSLLHOOKSTRUCT, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, SW_HIDE, SW_RESTORE,
    SW_SHOWNORMAL,
    SWP_FRAMECHANGED, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetCursorPos,
    SetForegroundWindow, SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos,
    SetWindowsHookExW, ShowWindow, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL,
    WH_MOUSE_LL, WINEVENT_OUTOFCONTEXT, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_MBUTTONDOWN,
    WM_MOUSEMOVE, WM_QUIT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_USER,
    WM_XBUTTONDOWN, WS_EX_APPWINDOW, WS_EX_LAYERED, WS_EX_TOOLWINDOW, WindowFromPoint,
};

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
pub const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;

const CF_UNICODETEXT: u32 = 13;
const MAX_CLIPBOARD_CHARS: usize = 2 * 1024 * 1024;

/// Returns the Windows system-wide clipboard sequence number.
/// Increments every time any application updates the clipboard.
pub fn clipboard_sequence_number() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

/// Reads plain Unicode text directly from the Windows clipboard without spawning any process.
///
/// - `Err(())`: clipboard could not be opened (transiently locked by another process).
/// - `Ok(None)`: clipboard opened successfully, but does not contain non-empty Unicode text.
/// - `Ok(Some(text))`: clipboard contains non-empty Unicode text.
pub fn read_clipboard_text_checked() -> Result<Option<String>, ()> {
    unsafe {
        if OpenClipboard(std::ptr::null_mut()) == 0 {
            return Err(());
        }
        let result = (|| {
            let handle = GetClipboardData(CF_UNICODETEXT);
            if handle.is_null() {
                return None;
            }
            let byte_size = GlobalSize(handle as _);
            if byte_size < 2 {
                return None;
            }
            let max_units = (byte_size / 2).min(MAX_CLIPBOARD_CHARS);
            let ptr = GlobalLock(handle as _) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let mut len = 0usize;
            while len < max_units && *ptr.add(len) != 0 {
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
        Ok(result)
    }
}

/// Reads plain Unicode text directly from the Windows clipboard without spawning any process.
/// Returns `None` if the clipboard is busy, does not contain text, is empty, or exceeds 2M chars.
pub fn read_clipboard_text() -> Option<String> {
    read_clipboard_text_checked().ok().flatten()
}

struct ComStaGuard(bool);

impl ComStaGuard {
    fn init() -> Self {
        let hr = unsafe {
            CoInitializeEx(
                std::ptr::null(),
                (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
            )
        };
        Self(hr == S_OK || hr == S_FALSE)
    }
}

impl Drop for ComStaGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// Grants foreground activation rights to any process (such as a newly launched app)
/// while the launcher still holds foreground status.
pub fn allow_set_foreground_any() {
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
}

/// Immediately hides a Win32 window via `ShowWindow(SW_HIDE)` without waiting for the
/// current UI render frame to finish presenting. Always pair with framework `hide_window()`
/// so winit's internal visibility state stays synchronized.
pub fn hide_hwnd_now(hwnd_raw: isize) {
    if hwnd_raw == 0 {
        return;
    }
    unsafe {
        let _ = ShowWindow(hwnd_raw as HWND, SW_HIDE);
    }
}

/// Opens a file, folder, URL, or executable directly via Win32 `ShellExecuteW`
/// (bypassing `cmd.exe` to prevent `&`/`|`/`^`/`%` URL truncation and command injection).
/// Initializes STA COM on demand so it is safe to call from background worker threads.
pub fn shell_open(target: &str) -> Result<(), String> {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return Err("打开失败: 目标路径或链接不能为空".to_string());
    }
    if trimmed.contains('\0') {
        return Err("打开失败: 目标包含非法空字符".to_string());
    }
    let _com = ComStaGuard::init();
    let target_w = to_wide(trimmed);
    let ret = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            std::ptr::null(),
            target_w.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    let code = ret as isize;
    if code <= 32 {
        let reason = match code {
            0 => "操作系统内存或资源不足",
            2 => "找不到指定的文件",
            3 => "找不到指定的路径",
            5 => "拒绝访问",
            8 => "内存不足",
            26 => "共享冲突",
            27 => "文件名关联不完整或无效",
            31 => "没有与此类型关联的应用程序",
            32 => "找不到所需的动态链接库",
            _ => "ShellExecuteW 调用失败",
        };
        return Err(format!("打开失败: {reason} (错误码 {code})"));
    }
    Ok(())
}

/// Validates that `url` uses an allowed web/mail scheme (`http://`, `https://`, `mailto:`)
/// and contains no control characters or line breaks.
fn validate_safe_url(url: &str) -> Result<&str, String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err("无效的 URL: 链接不能为空".to_string());
    }
    if trimmed.chars().any(|c| c.is_control()) {
        return Err("无效的 URL: 包含非法控制字符或换行符".to_string());
    }
    let rest = if let Some(prefix) = trimmed.get(..7)
        && prefix.eq_ignore_ascii_case("http://")
    {
        &trimmed[7..]
    } else if let Some(prefix) = trimmed.get(..8)
        && prefix.eq_ignore_ascii_case("https://")
    {
        &trimmed[8..]
    } else if let Some(prefix) = trimmed.get(..7)
        && prefix.eq_ignore_ascii_case("mailto:")
    {
        &trimmed[7..]
    } else {
        return Err("拒绝打开不受支持的协议，仅允许 http://、https:// 和 mailto:".to_string());
    };
    if rest.trim().is_empty() {
        return Err("无效的 URL: 协议后缺少目标地址".to_string());
    }
    Ok(trimmed)
}

/// Opens an external URL after enforcing an explicit scheme whitelist (`http://`, `https://`, `mailto:`)
/// and rejecting control characters / newlines (safe for untrusted plugin `open_url` calls).
pub fn shell_open_url_safe(url: &str) -> Result<(), String> {
    let safe_url = validate_safe_url(url)?;
    shell_open(safe_url)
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

/// Launches an executable directly with optional arguments without creating a console window.
pub fn spawn_detached(exe: &str, args: &[&str]) -> Result<(), String> {
    let mut cmd = Command::new(exe);
    cmd.args(args).creation_flags(CREATE_NO_WINDOW);
    cmd.spawn().map_err(|e| format!("启动 {exe} 失败: {e}"))?;
    Ok(())
}

/// Launches an executable with a visible console/window (`CREATE_NEW_CONSOLE`), so interactive
/// console tools like `cmd.exe` and `powershell.exe` always open a visible console window even
/// when spawned from a Windows GUI subsystem host.
pub fn spawn_visible(program: &str, args: &[&str]) -> Result<(), String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .creation_flags(CREATE_NEW_CONSOLE);
    cmd.spawn().map_err(|e| format!("启动 {program} 失败: {e}"))?;
    Ok(())
}

/// Launches a UWP / Windows Start App by its `AppUserModelID`.
pub fn open_uwp_app(app_id: &str) -> Result<(), String> {
    let arg = format!("shell:AppsFolder\\{app_id}");
    spawn_detached("explorer.exe", &[&arg])
}

fn format_explorer_select_arg(path: &str) -> String {
    let cleaned = path.trim().trim_matches('"');
    format!("/select,\"{cleaned}\"")
}

/// Reveals a file or folder in Windows Explorer (`explorer /select,"<path>"`).
pub fn reveal_in_explorer(path: &str) -> Result<(), String> {
    let cleaned = path.trim().trim_matches('"');
    if cleaned.is_empty() {
        return Err("定位路径不能为空".to_string());
    }
    let raw = format_explorer_select_arg(cleaned);
    Command::new("explorer.exe")
        .raw_arg(&raw)
        .spawn()
        .map_err(|e| format!("打开资源管理器失败: {e}"))?;
    Ok(())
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
    let set_loc = format!("Set-Location -LiteralPath '{escaped}'");
    if Command::new("pwsh.exe")
        .args(["-NoExit", "-Command", &set_loc])
        .spawn()
        .is_ok()
    {
        return Ok(());
    }
    Command::new("powershell.exe")
        .args(["-NoExit", "-Command", &set_loc])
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

static ELEVATED_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn validate_elevated_dest_path(dest_path: &str) -> Result<PathBuf, String> {
    if dest_path.trim().is_empty() {
        return Err("目标路径不能为空".to_string());
    }
    if dest_path.contains('\0') || dest_path.chars().any(|c| c.is_control()) {
        return Err("目标路径包含非法控制字符".to_string());
    }
    let raw = Path::new(dest_path);
    let abs = if raw.is_absolute() {
        raw.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("无法解析目标绝对路径: {e}"))?
            .join(raw)
    };
    if abs.is_dir() {
        return Err("目标路径是目录，无法直接写入文件".to_string());
    }
    Ok(abs)
}

fn encode_powershell_command(script: &str) -> String {
    let mut utf16_bytes = Vec::with_capacity(script.len() * 2);
    for u in script.encode_utf16() {
        utf16_bytes.extend_from_slice(&u.to_le_bytes());
    }
    base64::engine::general_purpose::STANDARD.encode(utf16_bytes)
}

fn build_elevated_copy_inner_script(src_path: &str, dst_path: &str, flush_dns: bool) -> String {
    let src_b64 = base64::engine::general_purpose::STANDARD.encode(src_path.as_bytes());
    let dst_b64 = base64::engine::general_purpose::STANDARD.encode(dst_path.as_bytes());
    let mut script = format!(
        "$ErrorActionPreference = 'Stop'; \
         $src = [System.Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{src_b64}')); \
         $dst = [System.Text.Encoding]::UTF8.GetString([Convert]::FromBase64String('{dst_b64}')); \
         Copy-Item -LiteralPath $src -Destination $dst -Force"
    );
    if flush_dns {
        script.push_str("; ipconfig /flushdns | Out-Null");
    }
    script
}

/// Writes `content` to `dest_path`, automatically elevating with UAC if direct write fails.
/// Does NOT flush DNS unless explicitly requested via [`write_file_elevated_with_options`].
pub fn write_file_elevated(dest_path: &str, content: impl AsRef<[u8]>) -> Result<(), String> {
    write_file_elevated_with_options(dest_path, content, false)
}

/// Writes `content` to `dest_path`, automatically elevating with UAC if direct write fails,
/// with optional DNS cache flush (`flush_dns`).
///
/// Uses Base64-encoded paths inside UTF-16LE `-EncodedCommand` scripts so arbitrary characters
/// in paths can never cause PowerShell command injection.
pub fn write_file_elevated_with_options(
    dest_path: &str,
    content: impl AsRef<[u8]>,
    flush_dns: bool,
) -> Result<(), String> {
    let abs_dest = validate_elevated_dest_path(dest_path)?;
    let bytes = content.as_ref();

    if std::fs::write(&abs_dest, bytes).is_ok() {
        if flush_dns {
            let _ = self::flush_dns();
        }
        return Ok(());
    }

    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = ELEVATED_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp = std::env::temp_dir().join(format!(
        "rtools_elevated_{}_{}_{}.tmp",
        std::process::id(),
        ts,
        seq
    ));
    let _tmp_guard = TempFileGuard(tmp.clone());
    std::fs::write(&tmp, bytes).map_err(|e| format!("写入临时文件失败: {e}"))?;

    let src_str = tmp.to_string_lossy();
    let dst_str = abs_dest.to_string_lossy();
    let inner_script = build_elevated_copy_inner_script(&src_str, &dst_str, flush_dns);
    let inner_encoded = encode_powershell_command(&inner_script);

    let outer_script = format!(
        "$p = Start-Process -FilePath 'powershell.exe' -Verb RunAs -WindowStyle Hidden -Wait -PassThru \
         -ArgumentList @('-NoProfile','-NonInteractive','-EncodedCommand','{inner_encoded}'); \
         if ($null -eq $p) {{ exit 1 }}; exit $p.ExitCode"
    );
    let outer_encoded = encode_powershell_command(&outer_script);

    let out = Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-EncodedCommand",
            &outer_encoded,
        ])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("提权写入失败: {e}"))?;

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

struct HKeyGuard(HKEY);

impl Drop for HKeyGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                RegCloseKey(self.0);
            }
        }
    }
}

fn format_auto_start_command(exe_path: &str) -> String {
    format!("\"{exe_path}\" --silent")
}

pub fn is_auto_start_enabled() -> bool {
    let subkey = to_wide(RUN_SUBKEY);
    let val_name = to_wide(RUN_VALUE_NAME);
    unsafe {
        let mut hkey: HKEY = std::ptr::null_mut();
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) != 0 {
            return false;
        }
        let _guard = HKeyGuard(hkey);
        RegQueryValueExW(
            hkey,
            val_name.as_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        ) == 0
    }
}

pub fn set_auto_start(enabled: bool) -> Result<(), String> {
    let command_wide = if enabled {
        let exe = std::env::current_exe()
            .map_err(|e| format!("获取程序路径失败: {e}"))?
            .to_string_lossy()
            .into_owned();
        Some(to_wide(&format_auto_start_command(&exe)))
    } else {
        None
    };

    let subkey = to_wide(RUN_SUBKEY);
    let val_name = to_wide(RUN_VALUE_NAME);
    unsafe {
        let mut hkey: HKEY = std::ptr::null_mut();
        let rc = RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_WRITE, &mut hkey);
        if rc != 0 {
            return Err(format!("无法打开开机自启注册表项 (错误码 {rc})"));
        }
        let _guard = HKeyGuard(hkey);
        if let Some(data) = command_wide {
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
        }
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

static HOTKEY_HOOK_GEN: AtomicU64 = AtomicU64::new(0);
static HOOK_TARGET_VK: AtomicU32 = AtomicU32::new(0);
static HOOK_TARGET_MODS: AtomicU32 = AtomicU32::new(0);
static HOOK_TRIGGER_DOWN: AtomicBool = AtomicBool::new(false);
static HOOK_SWALLOWED_DOWN: AtomicBool = AtomicBool::new(false);
static HOOK_SINK: Mutex<Option<(Sender<()>, cpui::Waker)>> = Mutex::new(None);

fn clear_hotkey_globals_if_current(hook_gen: u64) {
    let mut guard = HOOK_SINK.lock().unwrap_or_else(|e| e.into_inner());
    if HOTKEY_HOOK_GEN.load(Ordering::SeqCst) == hook_gen {
        HOOK_TARGET_VK.store(0, Ordering::SeqCst);
        HOOK_TARGET_MODS.store(0, Ordering::SeqCst);
        HOOK_TRIGGER_DOWN.store(false, Ordering::SeqCst);
        HOOK_SWALLOWED_DOWN.store(false, Ordering::SeqCst);
        *guard = None;
    }
}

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
    hook_gen: u64,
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
        let hook_gen = {
            let mut guard = HOOK_SINK.lock().unwrap_or_else(|e| e.into_inner());
            let hook_gen = HOTKEY_HOOK_GEN.fetch_add(1, Ordering::SeqCst) + 1;
            HOOK_TARGET_VK.store(vk, Ordering::SeqCst);
            HOOK_TARGET_MODS.store(encode_mods(alt, ctrl, shift), Ordering::SeqCst);
            HOOK_TRIGGER_DOWN.store(false, Ordering::SeqCst);
            HOOK_SWALLOWED_DOWN.store(false, Ordering::SeqCst);
            *guard = Some((tx, waker));
            hook_gen
        };

        let (ready_tx, ready_rx) = mpsc::channel::<Option<u32>>();
        let thread = match thread::Builder::new()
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
            }) {
            Ok(t) => t,
            Err(_) => {
                clear_hotkey_globals_if_current(hook_gen);
                return None;
            }
        };

        let tid = match ready_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Some(tid)) => tid,
            Ok(None) => {
                clear_hotkey_globals_if_current(hook_gen);
                let _ = thread.join();
                return None;
            }
            Err(_) => {
                clear_hotkey_globals_if_current(hook_gen);
                return None;
            }
        };

        Some(Self {
            hook_gen,
            thread_id: tid,
            thread: Some(thread),
            rx,
        })
    }

    pub fn update_hotkey(&self, vk: u32, alt: bool, ctrl: bool, shift: bool) {
        if HOTKEY_HOOK_GEN.load(Ordering::SeqCst) != self.hook_gen {
            return;
        }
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
        clear_hotkey_globals_if_current(self.hook_gen);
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

struct HwndProcessCacheEntry {
    hwnd: isize,
    pid: u32,
    proc_name: Option<String>,
    cached_at: Instant,
}

static HWND_PROCESS_CACHE: Mutex<Option<HwndProcessCacheEntry>> = Mutex::new(None);
const HWND_PROCESS_CACHE_TTL: Duration = Duration::from_millis(500);

/// Returns the process executable filename of the window under screen coordinate `(x, y)`,
/// backed by a short-TTL per-root-HWND cache to keep low-level mouse hooks fast.
fn process_at_point(x: i32, y: i32) -> (u32, Option<String>) {
    unsafe {
        let hwnd = WindowFromPoint(POINT { x, y });
        let target = if hwnd.is_null() {
            GetForegroundWindow()
        } else {
            let root = GetAncestor(hwnd, GA_ROOT);
            if root.is_null() { hwnd } else { root }
        };
        if target.is_null() {
            return (0, None);
        }
        let target_raw = target as isize;
        if let Ok(guard) = HWND_PROCESS_CACHE.try_lock()
            && let Some(ref entry) = *guard
            && entry.hwnd == target_raw
            && entry.cached_at.elapsed() <= HWND_PROCESS_CACHE_TTL
        {
            return (entry.pid, entry.proc_name.clone());
        }

        let mut pid: u32 = 0;
        GetWindowThreadProcessId(target, &mut pid);
        let proc_name = query_process_name(pid);
        if let Ok(mut guard) = HWND_PROCESS_CACHE.try_lock() {
            *guard = Some(HwndProcessCacheEntry {
                hwnd: target_raw,
                pid,
                proc_name: proc_name.clone(),
                cached_at: Instant::now(),
            });
        }
        (pid, proc_name)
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

#[derive(Debug, Clone, Copy)]
enum MouseTimerCmd {
    /// Arm (or re-arm) the long-press timer for `gen_id`.
    Arm { gen_id: u32, delay_ms: u32 },
    /// Cancel any pending long-press timer.
    Cancel,
    /// Clean shutdown of the persistent timer worker.
    Quit,
}

static MOUSE_HOOK_GEN: AtomicU64 = AtomicU64::new(0);
/// `0 = Disabled`, `1 = MiddleClick`, `2 = LongRightClick`, `3 = XButton1`, `4 = XButton2`
static MOUSE_HOOK_MODE: AtomicU32 = AtomicU32::new(0);
static MOUSE_LONG_PRESS_MS: AtomicU32 = AtomicU32::new(300);
static MOUSE_RBTN_STATE: AtomicU32 = AtomicU32::new(RBTN_IDLE);
static MOUSE_RBUTTON_GEN: AtomicU32 = AtomicU32::new(0);
static MOUSE_RDOWN_X: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
static MOUSE_RDOWN_Y: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
static MOUSE_HOOK_SINK: Mutex<Option<(Sender<MouseTriggerEvent>, cpui::Waker)>> = Mutex::new(None);
static MOUSE_REPLAY_TX: Mutex<Option<Sender<MouseReplayCmd>>> = Mutex::new(None);
static MOUSE_TIMER_TX: Mutex<Option<Sender<MouseTimerCmd>>> = Mutex::new(None);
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

fn send_timer_cmd(cmd: MouseTimerCmd) {
    if let Ok(guard) = MOUSE_TIMER_TX.try_lock()
        && let Some(ref tx) = *guard
    {
        let _ = tx.send(cmd);
    }
}

fn clear_mouse_globals_if_current(hook_gen: u64) {
    let mut sink_g = MOUSE_HOOK_SINK.lock().unwrap_or_else(|e| e.into_inner());
    let mut replay_g = MOUSE_REPLAY_TX.lock().unwrap_or_else(|e| e.into_inner());
    let mut timer_g = MOUSE_TIMER_TX.lock().unwrap_or_else(|e| e.into_inner());
    if MOUSE_HOOK_GEN.load(Ordering::SeqCst) == hook_gen {
        MOUSE_HOOK_MODE.store(0, Ordering::SeqCst);
        MOUSE_RBTN_STATE.store(RBTN_IDLE, Ordering::SeqCst);
        *sink_g = None;
        *replay_g = None;
        *timer_g = None;
    }
}

fn handle_long_press_timeout(gen_id: u32) {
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
}

fn run_mouse_timer_loop(rx: Receiver<MouseTimerCmd>) {
    let mut armed: Option<(u32, Instant)> = None;
    loop {
        let cmd = match armed {
            None => match rx.recv() {
                Ok(c) => c,
                Err(_) => break,
            },
            Some((gen_id, deadline)) => {
                let now = Instant::now();
                if now >= deadline {
                    armed = None;
                    handle_long_press_timeout(gen_id);
                    continue;
                }
                match rx.recv_timeout(deadline - now) {
                    Ok(c) => c,
                    Err(RecvTimeoutError::Timeout) => {
                        armed = None;
                        handle_long_press_timeout(gen_id);
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
        };

        match cmd {
            MouseTimerCmd::Arm { gen_id, delay_ms } => {
                armed = Some((gen_id, Instant::now() + Duration::from_millis(delay_ms as u64)));
            }
            MouseTimerCmd::Cancel => {
                armed = None;
            }
            MouseTimerCmd::Quit => break,
        }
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
                    // Released before long-press threshold -> cancel timer & replay normal right-click!
                    send_timer_cmd(MouseTimerCmd::Cancel);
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
                            send_timer_cmd(MouseTimerCmd::Arm { gen_id, delay_ms });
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
                                send_timer_cmd(MouseTimerCmd::Cancel);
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
                            send_timer_cmd(MouseTimerCmd::Cancel);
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
    hook_gen: u64,
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
    replay_tx: Option<Sender<MouseReplayCmd>>,
    replay_thread: Option<JoinHandle<()>>,
    timer_tx: Option<Sender<MouseTimerCmd>>,
    timer_thread: Option<JoinHandle<()>>,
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
        let (timer_tx, timer_rx) = mpsc::channel::<MouseTimerCmd>();

        let hook_gen = {
            let mut sink_g = MOUSE_HOOK_SINK.lock().unwrap_or_else(|e| e.into_inner());
            let mut replay_g = MOUSE_REPLAY_TX.lock().unwrap_or_else(|e| e.into_inner());
            let mut timer_g = MOUSE_TIMER_TX.lock().unwrap_or_else(|e| e.into_inner());
            let hook_gen = MOUSE_HOOK_GEN.fetch_add(1, Ordering::SeqCst) + 1;
            MOUSE_HOOK_MODE.store(mode, Ordering::SeqCst);
            MOUSE_LONG_PRESS_MS.store(long_press_ms.clamp(150, 1200), Ordering::SeqCst);
            MOUSE_RBTN_STATE.store(RBTN_IDLE, Ordering::SeqCst);
            if let Ok(mut b) = MOUSE_BLOCKED_APPS.lock() {
                *b = blocked_apps;
            }
            *sink_g = Some((tx, waker));
            *replay_g = Some(replay_tx.clone());
            *timer_g = Some(timer_tx.clone());
            hook_gen
        };

        let replay_thread = match thread::Builder::new()
            .name("rtools-mouse-replay".into())
            .spawn(move || {
                while let Ok(cmd) = replay_rx.recv() {
                    if matches!(cmd, MouseReplayCmd::Quit) {
                        break;
                    }
                    run_replay_cmd(cmd);
                }
            }) {
            Ok(t) => t,
            Err(_) => {
                clear_mouse_globals_if_current(hook_gen);
                return None;
            }
        };

        let timer_thread = match thread::Builder::new()
            .name("rtools-mouse-timer".into())
            .spawn(move || run_mouse_timer_loop(timer_rx))
        {
            Ok(t) => t,
            Err(_) => {
                clear_mouse_globals_if_current(hook_gen);
                let _ = replay_tx.send(MouseReplayCmd::Quit);
                let _ = replay_thread.join();
                return None;
            }
        };

        let (ready_tx, ready_rx) = mpsc::channel::<Option<u32>>();
        let thread = match thread::Builder::new()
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
            }) {
            Ok(t) => t,
            Err(_) => {
                clear_mouse_globals_if_current(hook_gen);
                let _ = timer_tx.send(MouseTimerCmd::Quit);
                let _ = replay_tx.send(MouseReplayCmd::Quit);
                let _ = timer_thread.join();
                let _ = replay_thread.join();
                return None;
            }
        };

        let tid = match ready_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Some(tid)) => tid,
            Ok(None) => {
                clear_mouse_globals_if_current(hook_gen);
                let _ = timer_tx.send(MouseTimerCmd::Quit);
                let _ = replay_tx.send(MouseReplayCmd::Quit);
                let _ = thread.join();
                let _ = timer_thread.join();
                let _ = replay_thread.join();
                return None;
            }
            Err(_) => {
                clear_mouse_globals_if_current(hook_gen);
                let _ = timer_tx.send(MouseTimerCmd::Quit);
                let _ = replay_tx.send(MouseReplayCmd::Quit);
                let _ = timer_thread.join();
                let _ = replay_thread.join();
                return None;
            }
        };

        Some(Self {
            hook_gen,
            thread_id: tid,
            thread: Some(thread),
            replay_tx: Some(replay_tx),
            replay_thread: Some(replay_thread),
            timer_tx: Some(timer_tx),
            timer_thread: Some(timer_thread),
            rx,
        })
    }

    pub fn update_config(&self, mode: u32, long_press_ms: u32, blocked_apps: Vec<String>) {
        if MOUSE_HOOK_GEN.load(Ordering::SeqCst) != self.hook_gen {
            return;
        }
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
            send_timer_cmd(MouseTimerCmd::Cancel);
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
        clear_mouse_globals_if_current(self.hook_gen);
        unsafe {
            let _ = PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0);
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        if let Some(tx) = self.timer_tx.take() {
            let _ = tx.send(MouseTimerCmd::Quit);
        }
        if let Some(tx) = self.replay_tx.take() {
            let _ = tx.send(MouseReplayCmd::Quit);
        }
        if let Some(t) = self.timer_thread.take() {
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

static FG_HOOK_GEN: AtomicU64 = AtomicU64::new(0);
static FG_HOOK_CHANGED: AtomicBool = AtomicBool::new(false);
static FG_HOOK_LAST_HWND: AtomicIsize = AtomicIsize::new(0);
static FG_HOOK_WAKER: Mutex<Option<cpui::Waker>> = Mutex::new(None);

fn clear_fg_globals_if_current(hook_gen: u64) {
    let mut guard = FG_HOOK_WAKER.lock().unwrap_or_else(|e| e.into_inner());
    if FG_HOOK_GEN.load(Ordering::SeqCst) == hook_gen {
        FG_HOOK_CHANGED.store(false, Ordering::SeqCst);
        *guard = None;
    }
}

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
        if let Ok(guard) = FG_HOOK_WAKER.try_lock()
            && let Some(ref w) = *guard
        {
            w.wake();
        }
    }
}

/// Out-of-context Win32 `EVENT_SYSTEM_FOREGROUND` hook that wakes `cpui::Waker`
/// whenever the active desktop foreground window changes (zero CPU overhead while idle).
pub struct GlobalForegroundHook {
    hook_gen: u64,
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
}

impl GlobalForegroundHook {
    pub fn start(waker: cpui::Waker) -> Option<Self> {
        let initial_fg = unsafe { GetForegroundWindow() as isize };
        let hook_gen = {
            let mut guard = FG_HOOK_WAKER.lock().unwrap_or_else(|e| e.into_inner());
            let hook_gen = FG_HOOK_GEN.fetch_add(1, Ordering::SeqCst) + 1;
            FG_HOOK_CHANGED.store(false, Ordering::SeqCst);
            FG_HOOK_LAST_HWND.store(initial_fg, Ordering::SeqCst);
            *guard = Some(waker);
            hook_gen
        };

        let (ready_tx, ready_rx) = mpsc::channel::<Option<u32>>();
        let thread = match thread::Builder::new()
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
            }) {
            Ok(t) => t,
            Err(_) => {
                clear_fg_globals_if_current(hook_gen);
                return None;
            }
        };

        let tid = match ready_rx.recv_timeout(Duration::from_secs(3)) {
            Ok(Some(tid)) => tid,
            Ok(None) => {
                clear_fg_globals_if_current(hook_gen);
                let _ = thread.join();
                return None;
            }
            Err(_) => {
                clear_fg_globals_if_current(hook_gen);
                return None;
            }
        };

        Some(Self {
            hook_gen,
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
        clear_fg_globals_if_current(self.hook_gen);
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

    #[test]
    fn shell_open_url_safe_whitelist_enforced() {
        assert!(validate_safe_url("https://example.com/a?x=1&y=2").is_ok());
        assert!(validate_safe_url("HTTP://localhost:8080/test").is_ok());
        assert!(validate_safe_url("  MailTo:user@example.com  ").is_ok());

        // Reject dangerous schemes, local executables, and control chars
        assert!(shell_open_url_safe("file:///C:/Windows/System32/calc.exe").is_err());
        assert!(shell_open_url_safe("cmd.exe").is_err());
        assert!(shell_open_url_safe("ms-msdt:/id").is_err());
        assert!(shell_open_url_safe("javascript:alert(1)").is_err());
        assert!(shell_open_url_safe("https://example.com\ncalc.exe").is_err());
        assert!(shell_open_url_safe("https://example.com\r\nfoo").is_err());
        assert!(shell_open_url_safe("https://example.com\0bar").is_err());
        assert!(shell_open_url_safe("https://").is_err());
        assert!(shell_open_url_safe("   ").is_err());
    }

    #[test]
    fn elevated_write_script_and_path_validation_resist_injection() {
        assert!(validate_elevated_dest_path("").is_err());
        assert!(validate_elevated_dest_path("   ").is_err());
        assert!(validate_elevated_dest_path("C:\\a\0b.txt").is_err());
        assert!(validate_elevated_dest_path("C:\\a\nb.txt").is_err());

        let hostile_dst = r"C:\Windows\Temp\evil' ; calc.exe ; $(whoami) `test`.txt";
        let script_no_dns = build_elevated_copy_inner_script(r"C:\tmp\src.tmp", hostile_dst, false);
        assert!(!script_no_dns.contains("calc.exe"));
        assert!(!script_no_dns.contains("whoami"));
        assert!(!script_no_dns.contains("flushdns"));

        let script_with_dns =
            build_elevated_copy_inner_script(r"C:\tmp\src.tmp", hostile_dst, true);
        assert!(script_with_dns.contains("ipconfig /flushdns"));

        let encoded = encode_powershell_command(&script_no_dns);
        assert!(
            encoded
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'=')),
            "EncodedCommand must only contain base64 chars"
        );
    }

    #[test]
    fn explorer_select_and_autostart_formatting() {
        assert_eq!(
            format_explorer_select_arg(r"C:\Program Files\My App\app,1.exe"),
            r#"/select,"C:\Program Files\My App\app,1.exe""#
        );
        assert_eq!(
            format_explorer_select_arg(r#""C:\Program Files\My App\app.exe""#),
            r#"/select,"C:\Program Files\My App\app.exe""#
        );
        assert_eq!(
            format_auto_start_command(r"C:\Program Files\RTools\rtools.exe"),
            r#""C:\Program Files\RTools\rtools.exe" --silent"#
        );
    }
}

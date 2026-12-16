use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::Command;

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Opens a file, folder, URL, or executable via Windows ShellExecute (`cmd /C start`).
pub fn shell_open(target: &str) -> Result<(), String> {
    let mut cmd = Command::new("cmd");
    cmd.args(["/C", "start", "", target])
        .creation_flags(CREATE_NO_WINDOW);
    cmd.spawn().map_err(|e| format!("打开失败: {e}"))?;
    Ok(())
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
    // Try direct write first (works if already running as Administrator).
    if std::fs::write(dest_path, content).is_ok() {
        return Ok(());
    }

    // Write to a temp file and copy with an elevated PowerShell UAC prompt.
    let tmp = std::env::temp_dir().join(format!(
        "cpui_tools_elevated_{}.tmp",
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

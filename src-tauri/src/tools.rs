//! One-click maintenance tools: system restore point, DNS flush,
//! Recycle Bin, Windows Storage settings, opening the download page,
//! and saving a diagnostics report the user can send for support.
//! Every tool does the real thing or returns an honest error — no
//! simulated success.

use std::process::Command;
use std::time::Duration;

/// CREATE_NO_WINDOW: a GUI app spawning a console program (curl,
/// ipconfig, powercfg, PowerShell) without this flag flashes a black
/// command window on screen — the "command glitch" when checking for
/// updates. EVERY subprocess in the app is built here (or re-flagged in
/// run_with_timeout) so no console can ever appear.
#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The only way app code may construct a subprocess.
pub fn hidden_command(program: &str) -> Command {
    let mut cmd = Command::new(program);
    hide_console(&mut cmd);
    cmd.stdin(std::process::Stdio::null());
    cmd
}

/// Apply CREATE_NO_WINDOW to an already-built command (defense in depth
/// inside run_with_timeout, so even a future direct Command::new that
/// reaches the runner cannot flash a window).
pub fn hide_console(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

/// Run a fixed program elevated through one UAC prompt, hidden, and
/// return its real exit code. UAC cancel/deny is an honest error.
/// Program/args are always app-fixed strings, never caller input.
#[cfg(windows)]
pub fn run_elevated(program: &str, args: &[&str], timeout: Duration) -> Result<i32, String> {
    fn ps_quote(v: &str) -> String {
        format!("'{}'", v.replace('\'', "''"))
    }
    let arg_list = args.iter().map(|a| ps_quote(a)).collect::<Vec<_>>().join(",");
    let script = if args.is_empty() {
        format!(
            "try {{ $p = Start-Process {} -Verb RunAs -WindowStyle Hidden -Wait -PassThru -ErrorAction Stop; exit $p.ExitCode }} catch {{ exit 1223 }}",
            ps_quote(program)
        )
    } else {
        format!(
            "try {{ $p = Start-Process {} -ArgumentList {} -Verb RunAs -WindowStyle Hidden -Wait -PassThru -ErrorAction Stop; exit $p.ExitCode }} catch {{ exit 1223 }}",
            ps_quote(program),
            arg_list
        )
    };
    let mut cmd = hidden_command("powershell");
    cmd.args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &script]);
    let (code, _out) = run_with_timeout_code(cmd, timeout)?;
    // 1223 = ERROR_CANCELLED (UAC declined) from the script above.
    Ok(code.unwrap_or(1))
}

/// Run a command to completion with a hard timeout so a hung helper can
/// never freeze a tool button forever. Returns combined output.
pub fn run_with_timeout(
    cmd: Command,
    timeout: Duration,
) -> Result<(bool, String), String> {
    let (code, text) = run_with_timeout_code(cmd, timeout)?;
    Ok((code == Some(0), text))
}

/// Same runner, but returns the real exit code.
pub fn run_with_timeout_code(
    mut cmd: Command,
    timeout: Duration,
) -> Result<(Option<i32>, String), String> {
    hide_console(&mut cmd);
    let mut child = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if std::time::Instant::now() > deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "Timed out after {}s — the system tool did not respond.",
                        timeout.as_secs()
                    ));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    let mut text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
    if !err.is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&err);
    }
    Ok((out.status.code(), text))
}

// ------------------------------------------------------------
// System restore point (Windows, admin)
// ------------------------------------------------------------

#[tauri::command]
pub async fn create_restore_point() -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(create_restore_point_impl)
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(windows)]
fn create_restore_point_impl() -> Result<String, String> {
    // Checkpoint-Computer needs admin and System Protection enabled on
    // the system drive. Run it elevated and check the real exit code;
    // PowerShell writes the reason to a temp file so failures are
    // explained instead of guessed.
    let nonce = crate::runtime::fnv1a(
        format!("{}-{:?}", std::process::id(), std::time::SystemTime::now()).as_bytes(),
    );
    let log = std::env::temp_dir().join(format!("optimakerpro-restore-{nonce:x}.log"));
    let script = format!(
        "try {{ Checkpoint-Computer -Description 'Optimakerpro' -RestorePointType 'MODIFY_SETTINGS' -ErrorAction Stop; 'ok' | Out-File -Encoding utf8 '{}' }} catch {{ $_.Exception.Message | Out-File -Encoding utf8 '{}'; exit 1 }}",
        log.display().to_string().replace('\'', "''"),
        log.display().to_string().replace('\'', "''"),
    );
    let ps = format!(
        "Start-Process powershell -ArgumentList '-NoProfile','-WindowStyle','Hidden','-Command',\"{}\" -Verb RunAs -Wait",
        script.replace('"', "\\\"")
    );
    let mut cmd = hidden_command("powershell");
    cmd.args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps]);
    let result = run_with_timeout(cmd, Duration::from_secs(180));
    let log_text = std::fs::read_to_string(&log).unwrap_or_default();
    let _ = std::fs::remove_file(&log);
    match result {
        Ok((true, _)) if log_text.trim() == "ok" => {
            Ok("System restore point created.".to_string())
        }
        Ok(_) => Err(if log_text.trim().is_empty() {
            "Windows did not create a restore point — the administrator (UAC) request may have been cancelled, System Protection may be turned off for your system drive (Settings → System → About → System protection), or a restore point was already created in the last 24 hours.".to_string()
        } else {
            format!("Windows did not create a restore point: {}", log_text.trim())
        }),
        Err(e) => Err(e),
    }
}

#[cfg(not(windows))]
fn create_restore_point_impl() -> Result<String, String> {
    Err("System restore points are a Windows feature.".to_string())
}

// ------------------------------------------------------------
// Flush DNS
// ------------------------------------------------------------

#[tauri::command]
pub async fn flush_dns() -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(flush_dns_impl)
        .await
        .map_err(|e| e.to_string())?
}

fn flush_dns_impl() -> Result<String, String> {
    #[cfg(windows)]
    {
        let mut cmd = hidden_command("ipconfig");
        cmd.arg("/flushdns");
        let (ok, out) = run_with_timeout(cmd, Duration::from_secs(30))?;
        if ok {
            return Ok("DNS cache flushed.".to_string());
        }
        // ipconfig /flushdns needs admin on many installs ("The requested
        // operation requires elevation"). Ask properly with one UAC
        // prompt instead of failing — hidden, no console window.
        match run_elevated("ipconfig", &["/flushdns"], Duration::from_secs(120)) {
            Ok(0) => Ok("DNS cache flushed (with administrator permission).".to_string()),
            Ok(_) => Err(format!(
                "Windows declined the administrator request, so the DNS cache was not flushed. ({out})"
            )),
            Err(e) => Err(format!("Could not flush the DNS cache: {e}")),
        }
    }
    #[cfg(target_os = "macos")]
    {
        let mut cmd = hidden_command("dscacheutil");
        cmd.arg("-flushcache");
        let (ok, out) = run_with_timeout(cmd, Duration::from_secs(30))?;
        if ok {
            Ok("DNS cache flushed.".to_string())
        } else {
            Err(format!("Could not flush the DNS cache: {out}"))
        }
    }
    #[cfg(target_os = "linux")]
    {
        for (prog, args) in [
            ("resolvectl", vec!["flush-caches"]),
            ("systemd-resolve", vec!["--flush-caches"]),
        ] {
            let mut cmd = hidden_command(prog);
            cmd.args(&args);
            match run_with_timeout(cmd, Duration::from_secs(30)) {
                Ok((true, _)) => return Ok("DNS cache flushed.".to_string()),
                Ok((false, out)) => {
                    return Err(format!("{prog} could not flush the DNS cache: {out}"))
                }
                Err(_) => continue, // not installed — try the next one
            }
        }
        Err("No DNS cache tool found (resolvectl/systemd-resolve). Your system may not cache DNS locally.".to_string())
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        Err("Flushing DNS is not supported on this platform.".to_string())
    }
}

// ------------------------------------------------------------
// Recycle Bin / Storage settings / download page
// ------------------------------------------------------------

#[tauri::command]
pub async fn empty_recycle_bin() -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let (freed, removed) = crate::cleaner::empty_recycle_bin()?;
        Ok(serde_json::json!({ "freedBytes": freed, "removedFiles": removed }))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn open_storage_settings() -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(open_storage_settings_impl)
        .await
        .map_err(|e| e.to_string())?
}

fn open_storage_settings_impl() -> Result<String, String> {
    #[cfg(windows)]
    {
        // ms-settings:storagesense is the Windows Storage page.
        let mut cmd = hidden_command("explorer.exe");
        cmd.arg("ms-settings:storagesense");
        // explorer.exe returns a nonzero code even on success.
        let _ = run_with_timeout(cmd, Duration::from_secs(15))?;
        Ok("Opened Windows Storage settings.".to_string())
    }
    #[cfg(target_os = "macos")]
    {
        let mut cmd = hidden_command("open");
        cmd.arg("x-apple.systempreferences:com.apple.settings.Storage");
        let (ok, out) = run_with_timeout(cmd, Duration::from_secs(15))?;
        if ok {
            Ok("Opened macOS Storage settings.".to_string())
        } else {
            Err(format!("Could not open Storage settings: {out}"))
        }
    }
    #[cfg(target_os = "linux")]
    {
        let mut cmd = hidden_command("xdg-open");
        cmd.arg("settings://");
        match run_with_timeout(cmd, Duration::from_secs(15)) {
            Ok((true, _)) => Ok("Opened system settings.".to_string()),
            _ => Err(
                "Could not open system settings automatically on this Linux desktop."
                    .to_string(),
            ),
        }
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        Err("Not supported on this platform.".to_string())
    }
}

/// Fixed destination — no caller-supplied URL ever reaches the shell.
pub const DOWNLOAD_PAGE: &str = "https://github.com/Makerxm800/Optimakerpro/releases/latest";

#[tauri::command]
pub async fn open_download_page() -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(|| open_url(DOWNLOAD_PAGE))
        .await
        .map_err(|e| e.to_string())?
}

fn open_url(url: &str) -> Result<String, String> {
    #[cfg(windows)]
    let (prog, args): (&str, Vec<&str>) = ("explorer.exe", vec![url]);
    #[cfg(target_os = "macos")]
    let (prog, args): (&str, Vec<&str>) = ("open", vec![url]);
    #[cfg(target_os = "linux")]
    let (prog, args): (&str, Vec<&str>) = ("xdg-open", vec![url]);
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    let (prog, args): (&str, Vec<&str>) = ("", vec![]);

    if prog.is_empty() {
        return Err("Opening a browser is not supported on this platform.".to_string());
    }
    let mut cmd = hidden_command(prog);
    cmd.args(&args);
    let _ = run_with_timeout(cmd, Duration::from_secs(15))?;
    Ok("Opened the download page in your browser.".to_string())
}

// ------------------------------------------------------------
// Diagnostics report
// ------------------------------------------------------------

/// Save a plain-text report (built by the UI from real scan/system data)
/// into the user's Documents folder and return the path. Size-bounded;
/// the filename is generated here, never caller-controlled.
#[tauri::command]
pub async fn save_report(text: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || save_report_impl(&text))
        .await
        .map_err(|e| e.to_string())?
}

pub fn report_filename(unix_secs: u64) -> String {
    format!("Optimakerpro-report-{unix_secs}.txt")
}

fn save_report_impl(text: &str) -> Result<String, String> {
    if text.len() > 512 * 1024 {
        return Err("Report is too large to save.".to_string());
    }
    if text.trim().is_empty() {
        return Err("Report is empty — run a scan first.".to_string());
    }
    let dir = dirs::document_dir()
        .or_else(dirs::home_dir)
        .ok_or("Could not find your Documents folder.")?;
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let path = dir.join(report_filename(secs));
    std::fs::write(&path, text).map_err(|e| e.to_string())?;
    Ok(path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_filename_is_safe_and_dated() {
        assert_eq!(report_filename(123), "Optimakerpro-report-123.txt");
        assert!(!report_filename(0).contains(['/', '\\']));
    }

    #[test]
    fn empty_report_is_rejected() {
        assert!(save_report_impl("   ").is_err());
        assert!(save_report_impl(&"x".repeat(600 * 1024)).is_err());
    }

    #[test]
    fn every_subprocess_spawn_goes_through_hidden_helper() {
        // Regression for the flashing command window on update check:
        // no module may construct a subprocess directly. The needle is
        // built dynamically so this test doesn't match itself.
        let needle = concat!("Command", "::new");
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut offenders = Vec::new();
        for entry in std::fs::read_dir(&src).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().map(|e| e != "rs").unwrap_or(true) {
                continue;
            }
            let text = std::fs::read_to_string(&path)
                .unwrap()
                .replace("\r\n", "\n");
            for (i, line) in text.lines().enumerate() {
                if line.contains(needle)
                    && !line.contains("hidden_command")
                    && !line.trim_start().starts_with("//")
                    && !line.contains("let needle")
                {
                    // The single allowed construction is inside
                    // hidden_command itself in this file.
                    if path.file_name().map(|n| n == "tools.rs").unwrap_or(false)
                        && line.contains("Command::new(program)")
                    {
                        continue;
                    }
                    offenders.push(format!("{}:{}", path.display(), i + 1));
                }
            }
        }
        assert!(offenders.is_empty(), "direct subprocess spawns: {offenders:?}");
    }

    #[test]
    fn download_page_is_the_fixed_releases_url() {
        assert_eq!(
            DOWNLOAD_PAGE,
            "https://github.com/Makerxm800/Optimakerpro/releases/latest"
        );
    }
}

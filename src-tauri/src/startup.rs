use serde::Serialize;

#[derive(Serialize, Clone)]
pub struct StartupItem {
    /// "HKCU" | "HKLM" | "Startup folder" | "Common startup folder"
    pub location: String,
    pub name: String,
    pub command: String,
    /// False when Windows' StartupApproved entry disables it. The entry
    /// itself stays in place, exactly like Task Manager's toggle.
    pub enabled: bool,
}

#[cfg(windows)]
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(windows)]
const APPROVED_RUN_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
#[cfg(windows)]
const APPROVED_FOLDER_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\StartupFolder";
#[cfg(windows)]
const APP_VALUE: &str = "Optimakerpro";

/// Parse a StartupApproved value. Windows writes a 12-byte blob whose
/// first byte is 0x02 when enabled and 0x03 when disabled (the rest is
/// a FILETIME of when it was disabled). No value at all means enabled —
/// that is how every entry starts life. Pure logic, unit-tested.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn startup_approved_enabled(value: Option<&[u8]>) -> bool {
    match value {
        None => true,
        Some(bytes) => bytes.first().map(|b| *b != 0x03).unwrap_or(true),
    }
}

/// The blob Windows expects when toggling: flag byte + padding + time.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn startup_approved_blob(enabled: bool, filetime: u64) -> Vec<u8> {
    let mut blob = vec![0u8; 12];
    blob[0] = if enabled { 0x02 } else { 0x03 };
    if !enabled {
        blob[4..12].copy_from_slice(&filetime.to_le_bytes());
    }
    blob
}

#[tauri::command]
pub async fn list_startup() -> Result<Vec<StartupItem>, String> {
    tauri::async_runtime::spawn_blocking(list_startup_impl)
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub fn set_launch_on_startup(enabled: bool) -> Result<(), String> {
    set_launch_on_startup_impl(enabled)
}

#[tauri::command]
pub async fn remove_startup_item(location: String, name: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || remove_startup_item_impl(location, name))
        .await
        .map_err(|e| e.to_string())?
}

/// Enable/disable without deleting — the Task Manager behavior.
#[tauri::command]
pub async fn set_startup_enabled(
    location: String,
    name: String,
    enabled: bool,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || set_startup_enabled_impl(location, name, enabled))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(windows)]
fn approved_state(hive: winreg::HKEY, key_path: &str, name: &str) -> bool {
    use winreg::enums::KEY_READ;
    use winreg::RegKey;
    let Ok(key) = RegKey::predef(hive).open_subkey_with_flags(key_path, KEY_READ) else {
        return true;
    };
    match key.get_raw_value(name) {
        Ok(v) => startup_approved_enabled(Some(&v.bytes)),
        Err(_) => true,
    }
}

#[cfg(windows)]
fn list_startup_impl() -> Result<Vec<StartupItem>, String> {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ};
    use winreg::RegKey;

    let mut items = Vec::new();
    for (label, hive) in [("HKCU", HKEY_CURRENT_USER), ("HKLM", HKEY_LOCAL_MACHINE)] {
        let key = match RegKey::predef(hive).open_subkey_with_flags(RUN_KEY, KEY_READ) {
            Ok(k) => k,
            Err(_) => continue,
        };
        for (name, data) in key.enum_values().flatten() {
            items.push(StartupItem {
                location: label.to_string(),
                enabled: approved_state(hive, APPROVED_RUN_KEY, &name),
                name,
                command: data.to_string(),
            });
        }
    }
    // Startup folders (per-user and machine-wide shortcuts).
    let folders: Vec<(&str, Option<std::path::PathBuf>, winreg::HKEY)> = vec![
        (
            "Startup folder",
            dirs::data_dir().map(|d| {
                d.join("Microsoft")
                    .join("Windows")
                    .join("Start Menu")
                    .join("Programs")
                    .join("Startup")
            }),
            HKEY_CURRENT_USER,
        ),
        (
            "Common startup folder",
            std::env::var_os("PROGRAMDATA").map(|p| {
                std::path::PathBuf::from(p)
                    .join("Microsoft")
                    .join("Windows")
                    .join("Start Menu")
                    .join("Programs")
                    .join("StartUp")
            }),
            HKEY_LOCAL_MACHINE,
        ),
    ];
    for (label, folder, hive) in folders {
        let Some(folder) = folder else { continue };
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().to_string();
            if name.eq_ignore_ascii_case("desktop.ini") {
                continue;
            }
            items.push(StartupItem {
                location: label.to_string(),
                enabled: approved_state(hive, APPROVED_FOLDER_KEY, &name),
                name,
                command: path.display().to_string(),
            });
        }
    }
    items.sort_by_key(|a| a.name.to_lowercase());
    Ok(items)
}

#[cfg(not(windows))]
fn list_startup_impl() -> Result<Vec<StartupItem>, String> {
    Err("Startup app management is a Windows feature.".to_string())
}

#[cfg(windows)]
fn set_launch_on_startup_impl(enabled: bool) -> Result<(), String> {
    use winreg::enums::{HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE};
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (key, _) = hkcu
        .create_subkey_with_flags(RUN_KEY, KEY_SET_VALUE | KEY_QUERY_VALUE)
        .map_err(|e| e.to_string())?;
    if enabled {
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        key.set_value(APP_VALUE, &format!("\"{}\"", exe.display()))
            .map_err(|e| e.to_string())?;
        // Re-enabling must also clear a previous Task Manager disable.
        let _ = set_startup_enabled_impl("HKCU".to_string(), APP_VALUE.to_string(), true);
    } else {
        let _ = key.delete_value(APP_VALUE);
    }
    Ok(())
}

#[cfg(not(windows))]
fn set_launch_on_startup_impl(_enabled: bool) -> Result<(), String> {
    Err("Launch on startup is a Windows feature in this build.".to_string())
}

#[cfg(windows)]
fn filetime_now() -> u64 {
    // 100ns ticks since 1601-01-01.
    let unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64 / 100)
        .unwrap_or(0);
    unix + 116_444_736_000_000_000
}

#[cfg(windows)]
fn set_startup_enabled_impl(location: String, name: String, enabled: bool) -> Result<(), String> {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_SET_VALUE};
    use winreg::RegKey;
    use winreg::RegValue;

    let (hive, key_path, admin_hint) = match location.as_str() {
        "HKCU" => (HKEY_CURRENT_USER, APPROVED_RUN_KEY, false),
        "HKLM" => (HKEY_LOCAL_MACHINE, APPROVED_RUN_KEY, true),
        "Startup folder" => (HKEY_CURRENT_USER, APPROVED_FOLDER_KEY, false),
        "Common startup folder" => (HKEY_LOCAL_MACHINE, APPROVED_FOLDER_KEY, true),
        other => return Err(format!("Unknown startup location: {other}")),
    };
    let (key, _) = RegKey::predef(hive)
        .create_subkey_with_flags(key_path, KEY_SET_VALUE)
        .map_err(|e| {
            if admin_hint {
                "This entry is machine-wide and needs administrator rights to change. Use Windows Settings → Apps → Startup, or run Optimakerpro as administrator.".to_string()
            } else {
                e.to_string()
            }
        })?;
    let blob = startup_approved_blob(enabled, filetime_now());
    key.set_raw_value(
        &name,
        &RegValue {
            bytes: blob,
            vtype: winreg::enums::RegType::REG_BINARY,
        },
    )
    .map_err(|e| {
        if admin_hint {
            "This entry is machine-wide and needs administrator rights to change.".to_string()
        } else {
            e.to_string()
        }
    })?;

    // Keep our own Settings toggle in sync when Optimakerpro itself is
    // toggled here.
    if name == APP_VALUE {
        let mut settings = crate::settings::load();
        if settings.launch_on_startup != enabled {
            settings.launch_on_startup = enabled;
            let _ = crate::settings::save(&settings);
            crate::runtime::apply(&settings);
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn set_startup_enabled_impl(_location: String, _name: String, _enabled: bool) -> Result<(), String> {
    Err("Startup app management is a Windows feature.".to_string())
}

#[cfg(windows)]
fn remove_startup_item_impl(location: String, name: String) -> Result<(), String> {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_SET_VALUE};
    use winreg::RegKey;

    if location == "Startup folder" || location == "Common startup folder" {
        let folder = if location == "Startup folder" {
            dirs::data_dir().map(|d| {
                d.join("Microsoft")
                    .join("Windows")
                    .join("Start Menu")
                    .join("Programs")
                    .join("Startup")
            })
        } else {
            std::env::var_os("PROGRAMDATA").map(|p| {
                std::path::PathBuf::from(p)
                    .join("Microsoft")
                    .join("Windows")
                    .join("Start Menu")
                    .join("Programs")
                    .join("StartUp")
            })
        };
        let folder = folder.ok_or("Could not find the Startup folder.")?;
        // The name must be a plain file name inside that folder.
        if name.contains(['\\', '/']) || name.contains("..") {
            return Err("Invalid startup item name.".to_string());
        }
        std::fs::remove_file(folder.join(&name)).map_err(|e| {
            if location == "Common startup folder" {
                "This shortcut is machine-wide and needs administrator rights to remove.".to_string()
            } else {
                e.to_string()
            }
        })?;
        return Ok(());
    }

    let is_hklm = location == "HKLM";
    let hive = if is_hklm {
        HKEY_LOCAL_MACHINE
    } else {
        HKEY_CURRENT_USER
    };
    let key = RegKey::predef(hive)
        .open_subkey_with_flags(RUN_KEY, KEY_SET_VALUE)
        .map_err(|e| {
            if is_hklm {
                "This entry is machine-wide (HKLM) and needs administrator rights to remove. Optimakerpro runs without admin — remove it in Windows Settings → Apps → Startup, or run Optimakerpro as administrator.".to_string()
            } else {
                e.to_string()
            }
        })?;
    key.delete_value(&name).map_err(|e| {
        if is_hklm {
            "This entry is machine-wide (HKLM) and needs administrator rights to remove.".to_string()
        } else {
            e.to_string()
        }
    })?;
    // Clean up the approval entry too so a re-added app starts enabled.
    if let Ok(approved) =
        RegKey::predef(hive).open_subkey_with_flags(APPROVED_RUN_KEY, KEY_SET_VALUE)
    {
        let _ = approved.delete_value(&name);
    }

    // Removing our own entry must not fight the Settings toggle: keep the
    // saved setting in sync so it doesn't silently re-add itself.
    if name == APP_VALUE {
        let mut settings = crate::settings::load();
        if settings.launch_on_startup {
            settings.launch_on_startup = false;
            let _ = crate::settings::save(&settings);
            crate::runtime::apply(&settings);
        }
    }
    Ok(())
}

#[cfg(not(windows))]
fn remove_startup_item_impl(_location: String, _name: String) -> Result<(), String> {
    Err("Startup app management is a Windows feature.".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_approved_parsing() {
        // No value = enabled (how every entry starts).
        assert!(startup_approved_enabled(None));
        assert!(startup_approved_enabled(Some(&[])));
        // 0x02 = enabled, 0x03 = disabled (Task Manager's writes).
        assert!(startup_approved_enabled(Some(&[0x02, 0, 0, 0])));
        assert!(!startup_approved_enabled(Some(&[0x03, 0, 0, 0])));
        let disabled = startup_approved_blob(false, 12345);
        assert_eq!(disabled.len(), 12);
        assert!(!startup_approved_enabled(Some(&disabled)));
        let enabled = startup_approved_blob(true, 12345);
        assert!(startup_approved_enabled(Some(&enabled)));
        assert!(enabled[4..].iter().all(|b| *b == 0));
    }
}

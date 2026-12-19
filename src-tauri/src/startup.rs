use serde::Serialize;

#[derive(Serialize, Clone)]
pub struct StartupItem {
    pub location: String,
    pub name: String,
    pub command: String,
}

#[cfg(windows)]
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(windows)]
const APP_VALUE: &str = "Optimakerpro";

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
                name,
                command: data.to_string(),
            });
        }
    }
    items.sort_by_key(|a| a.name.to_lowercase());
    Ok(items)
}

#[cfg(not(windows))]
fn list_startup_impl() -> Result<Vec<StartupItem>, String> {
    Ok(Vec::new())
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
    } else {
        let _ = key.delete_value(APP_VALUE);
    }
    Ok(())
}

#[cfg(not(windows))]
fn set_launch_on_startup_impl(_enabled: bool) -> Result<(), String> {
    Ok(())
}

#[cfg(windows)]
fn remove_startup_item_impl(location: String, name: String) -> Result<(), String> {
    use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_SET_VALUE};
    use winreg::RegKey;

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
    Ok(())
}

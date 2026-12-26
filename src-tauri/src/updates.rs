use serde::Serialize;
use tauri::{AppHandle, Emitter};
use tauri_plugin_updater::UpdaterExt;

#[derive(Serialize, Clone)]
pub struct UpdateInfo {
    pub current_version: String,
    pub available: bool,
    pub version: Option<String>,
    pub notes: Option<String>,
    pub download_size: u64,
    pub message: Option<String>,
    /// True only when the signed in-app updater can actually install.
    /// When the signing secret/feed is missing this is false and the UI
    /// offers the download page instead of a dead Install button.
    pub installable: bool,
    /// "signed" | "github" | "none"
    pub source: String,
    pub download_url: Option<String>,
}

fn base(app: &AppHandle) -> UpdateInfo {
    UpdateInfo {
        current_version: app.package_info().version.to_string(),
        available: false,
        version: None,
        notes: None,
        download_size: 0,
        message: None,
        installable: false,
        source: "none".to_string(),
        download_url: Some(crate::tools::DOWNLOAD_PAGE.to_string()),
    }
}

/// Compare dotted numeric versions ("1.2.0" vs "v1.10.0"). Pure logic.
pub fn version_is_newer(candidate: &str, current: &str) -> bool {
    fn parts(v: &str) -> Vec<u64> {
        v.trim()
            .trim_start_matches('v')
            .split(['.', '-'])
            .map(|p| p.parse::<u64>().unwrap_or(0))
            .collect()
    }
    let (a, b) = (parts(candidate), parts(current));
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (a.get(i).copied().unwrap_or(0), b.get(i).copied().unwrap_or(0));
        if x != y {
            return x > y;
        }
    }
    false
}

/// Extract the version from a release tag like "optimakerpro-v1.2.0".
pub fn version_from_tag(tag: &str) -> Option<String> {
    let v = tag.rsplit('v').next()?.trim();
    if v.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false)
        && v.chars().all(|c| c.is_ascii_digit() || c == '.')
    {
        Some(v.to_string())
    } else {
        None
    }
}

/// Fallback check against the public GitHub releases API using the
/// system curl, spawned hidden (CREATE_NO_WINDOW) so checking for
/// updates never flashes a command window — it only checks, and the
/// result is shown inside the app. (present on Windows 10+, macOS and most Linux). This is
/// what keeps "Check for updates" honest when no signed update feed
/// (latest.json) has been published: it reports the real latest
/// release and sends the user to the download page.
fn github_latest() -> Result<(String, String, Option<String>), String> {
    let mut cmd = crate::tools::hidden_command("curl");
    cmd.args([
        "-sL",
        "--max-time",
        "15",
        "-H",
        "Accept: application/vnd.github+json",
        "-H",
        "User-Agent: Optimakerpro",
        "https://api.github.com/repos/Makerxm800/Optimakerpro/releases/latest",
    ]);
    let (ok, out) = crate::tools::run_with_timeout(cmd, std::time::Duration::from_secs(20))?;
    if !ok || out.is_empty() {
        return Err("Could not reach GitHub to check for updates.".to_string());
    }
    let v: serde_json::Value =
        serde_json::from_str(&out).map_err(|_| "GitHub returned an unreadable response.".to_string())?;
    let tag = v
        .get("tag_name")
        .and_then(|t| t.as_str())
        .ok_or("No published release found on GitHub yet.")?;
    let version = version_from_tag(tag)
        .ok_or_else(|| format!("Could not read a version from release tag {tag}."))?;
    let url = v
        .get("html_url")
        .and_then(|u| u.as_str())
        .unwrap_or(crate::tools::DOWNLOAD_PAGE)
        .to_string();
    let notes = v
        .get("body")
        .and_then(|b| b.as_str())
        .map(|b| b.chars().take(2000).collect());
    Ok((version, url, notes))
}

#[tauri::command]
pub async fn check_for_updates(app: AppHandle) -> Result<UpdateInfo, String> {
    // 1) Signed in-app updater, when a feed actually exists.
    let signed_error: String;
    match app.updater() {
        Ok(updater) => match updater.check().await {
            Ok(Some(update)) => {
                let mut info = base(&app);
                info.available = true;
                info.version = Some(update.version.clone());
                info.notes = update.body.clone();
                info.installable = true;
                info.source = "signed".to_string();
                info.message = Some(
                    "Signed update ready — it downloads and installs in the app.".to_string(),
                );
                return Ok(info);
            }
            Ok(None) => {
                // The feed answered and says current: trust it.
                let mut info = base(&app);
                info.source = "signed".to_string();
                info.message = Some("You're on the latest version.".to_string());
                return Ok(info);
            }
            Err(e) => signed_error = e.to_string(),
        },
        Err(e) => signed_error = e.to_string(),
    }

    // 2) No signed feed (the known missing-secret gap) or it failed:
    //    check the real latest GitHub release instead of claiming
    //    "latest version" — that claim used to be made on a 404.
    let current = app.package_info().version.to_string();
    let fallback = tauri::async_runtime::spawn_blocking(github_latest)
        .await
        .map_err(|e| e.to_string())?;
    match fallback {
        Ok((version, url, notes)) => {
            let mut info = base(&app);
            info.source = "github".to_string();
            info.download_url = Some(url);
            info.notes = notes;
            if version_is_newer(&version, &current) {
                info.available = true;
                info.version = Some(version);
                info.installable = false;
                info.message = Some(
                    "A newer version is on GitHub. In-app install isn't available for it yet — download it from the releases page."
                        .to_string(),
                );
            } else {
                info.message = Some(format!(
                    "You're on the latest version (v{current}, checked against GitHub releases)."
                ));
            }
            Ok(info)
        }
        Err(github_error) => Err(format!(
            "Update check failed. Signed feed: {signed_error} GitHub check: {github_error}"
        )),
    }
}

/// Downloads, installs, then actually restarts the app. The command only
/// resolves after the install finished (on Windows the installer may close
/// the app itself first) — it never claims success early. When no signed
/// update exists it errors honestly so the UI can offer the download page.
#[tauri::command]
pub async fn install_update(app: AppHandle) -> Result<(), String> {
    let updater = app.updater().map_err(|e| e.to_string())?;
    let update = updater
        .check()
        .await
        .map_err(|e| {
            format!(
                "No signed in-app update is available ({e}). Use the download page instead."
            )
        })?
        .ok_or("No signed in-app update is available — use the download page instead.")?;

    let mut downloaded: u64 = 0;
    let progress_app = app.clone();
    update
        .download_and_install(
            |chunk, content_length| {
                downloaded += chunk as u64;
                let total = content_length.unwrap_or(0);
                let _ = progress_app.emit(
                    "update-progress",
                    serde_json::json!({ "downloaded": downloaded, "total": total }),
                );
            },
            || {
                let _ = progress_app.emit("update-installing", serde_json::json!({}));
            },
        )
        .await
        .map_err(|e| e.to_string())?;

    let _ = app.emit("update-installed", serde_json::json!({}));
    // Give the UI a beat to show "restarting", then really restart.
    let restart_app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio_sleep(std::time::Duration::from_millis(900)).await;
        restart_app.restart();
    });
    Ok(())
}

async fn tokio_sleep(d: std::time::Duration) {
    // Avoid a tokio dependency just for sleeping: park on a blocking thread.
    let _ = tauri::async_runtime::spawn_blocking(move || std::thread::sleep(d)).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_comparison() {
        assert!(version_is_newer("1.2.0", "1.1.0"));
        assert!(version_is_newer("v1.10.0", "1.9.9"));
        assert!(version_is_newer("2.0.0", "1.99.99"));
        assert!(!version_is_newer("1.1.0", "1.1.0"));
        assert!(!version_is_newer("1.0.9", "1.1.0"));
        assert!(!version_is_newer("1.2", "1.2.0"));
    }

    #[test]
    fn tag_version_extraction() {
        assert_eq!(
            version_from_tag("optimakerpro-v1.2.0").as_deref(),
            Some("1.2.0")
        );
        assert_eq!(version_from_tag("v0.9.1").as_deref(), Some("0.9.1"));
        assert_eq!(version_from_tag("nightly"), None);
    }
}

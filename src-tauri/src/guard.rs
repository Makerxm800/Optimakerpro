use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

use crate::runtime;

/// Background loop. Launch rule: this thread does NO scanning at startup.
/// - Auto cleanup / auto boost only run when the user turned them on
///   (both default OFF).
/// - Game watching only starts once the user has opened Game Mode or has
///   per-game affinity tweaks configured. Until then there are no process
///   refreshes and no game detection at all.
pub fn spawn(app: AppHandle) {
    runtime::apply(&crate::settings::load());
    std::thread::spawn(move || {
        let mut sys = sysinfo::System::new();
        let mut known_games: Vec<crate::game_mode::GameEntry> = Vec::new();
        let mut games_refreshed: Option<Instant> = None;
        let mut affinity_configured = false;
        let mut affinity_checked: Option<Instant> = None;
        let mut applied: HashMap<u32, String> = HashMap::new(); // pid -> game name
        let mut running: HashMap<String, u32> = HashMap::new(); // exe name -> pid
        let mut tick: u64 = 0;
        let started = Instant::now();

        loop {
            std::thread::sleep(Duration::from_secs(6));
            tick += 1;
            let rt = runtime::get();
            if rt.silent_mode.load(Ordering::Relaxed) {
                continue;
            }
            if rt.auto_cleanup.load(Ordering::Relaxed) {
                maybe_auto_clean(&app);
            }
            // Memory check once a minute, not every 6 seconds.
            if rt.auto_memory_boost.load(Ordering::Relaxed) && tick % 10 == 0 {
                maybe_auto_boost(&app);
            }

            // Cheap file read at most once a minute to learn whether any
            // per-game affinity tweaks exist.
            if affinity_checked
                .map(|t| t.elapsed() >= Duration::from_secs(60))
                .unwrap_or(true)
            {
                affinity_configured = crate::game_mode::has_affinity_tweaks();
                affinity_checked = Some(Instant::now());
            }
            let armed = rt.game_watch_armed.load(Ordering::Relaxed);
            if !should_watch(armed, affinity_configured) {
                continue;
            }
            // Even when armed, give launch a clean first 15 seconds.
            if started.elapsed() < Duration::from_secs(15) {
                continue;
            }
            watch_games(
                &app,
                &mut sys,
                &mut known_games,
                &mut games_refreshed,
                &mut applied,
                &mut running,
            );
        }
    });
}

pub fn should_watch(armed: bool, affinity_configured: bool) -> bool {
    armed || affinity_configured
}

fn watch_games(
    app: &AppHandle,
    sys: &mut sysinfo::System,
    known_games: &mut Vec<crate::game_mode::GameEntry>,
    games_refreshed: &mut Option<Instant>,
    applied: &mut HashMap<u32, String>,
    running: &mut HashMap<String, u32>,
) {
    // Installed-games detection (registry + manifests + folder walks) is
    // cached for 5 minutes; it is not a per-minute background job.
    let stale = games_refreshed
        .map(|t| t.elapsed() >= Duration::from_secs(300))
        .unwrap_or(true);
    if stale {
        *known_games = crate::game_mode::list_games_cached(false);
        *games_refreshed = Some(Instant::now());
    }
    if known_games.is_empty() {
        return;
    }

    sys.refresh_processes(sysinfo::ProcessesToUpdate::All);

    // One pass over processes: exe name -> pid.
    let mut by_name: HashMap<String, u32> = HashMap::new();
    let mut live_pids: HashSet<u32> = HashSet::new();
    for (pid, process) in sys.processes() {
        live_pids.insert(pid.as_u32());
        by_name
            .entry(process.name().to_string_lossy().to_lowercase())
            .or_insert(pid.as_u32());
        if let Some(file) = process.exe().and_then(|e| e.file_name()) {
            by_name
                .entry(file.to_string_lossy().to_lowercase())
                .or_insert(pid.as_u32());
        }
    }

    for game in known_games.iter() {
        let key = game.exe_name.to_lowercase();
        if key.is_empty() {
            continue;
        }
        let stripped = key.trim_end_matches(".exe");
        let pid = by_name.get(&key).or_else(|| by_name.get(stripped));
        let Some(pid) = pid else { continue };
        if running.get(&key) == Some(pid) {
            continue; // already announced
        }
        running.insert(key.clone(), *pid);
        let _ = app.emit(
            "game-detected",
            serde_json::json!({ "name": game.name, "pid": pid, "gameId": game.id }),
        );
        if game.tweaks.any_affinity()
            && crate::game_mode::apply_affinity_pid(*pid, &game.tweaks).is_ok()
        {
            applied.insert(*pid, game.name.clone());
        }
    }

    // Announce closed games.
    let closed: Vec<String> = running
        .iter()
        .filter(|(_, pid)| !live_pids.contains(pid))
        .map(|(name, _)| name.clone())
        .collect();
    for name in closed {
        if let Some(pid) = running.remove(&name) {
            applied.remove(&pid);
            if let Some(game) = known_games
                .iter()
                .find(|g| g.exe_name.to_lowercase() == name)
            {
                let _ = app.emit(
                    "game-closed",
                    serde_json::json!({ "name": game.name, "gameId": game.id }),
                );
            }
        }
    }
}

fn maybe_auto_clean(app: &AppHandle) {
    let rt = runtime::get();
    let interval_hours = {
        let hours = rt
            .cleanup_interval_hours
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *hours
    };
    let due = {
        let mut last = rt.last_clean.lock().unwrap_or_else(|e| e.into_inner());
        match *last {
            None => {
                *last = Some(Instant::now());
                false
            }
            Some(t) => t.elapsed() >= Duration::from_secs(interval_hours as u64 * 3600),
        }
    };
    if !due {
        return;
    }
    // User-level categories only — never system folders that need admin.
    let ids: Vec<String> = crate::cleaner::AUTO_CLEAN_IDS
        .iter()
        .map(|s| s.to_string())
        .collect();
    let result = crate::cleaner::clean_items(&ids);
    {
        let mut last = rt.last_clean.lock().unwrap_or_else(|e| e.into_inner());
        *last = Some(Instant::now());
    }
    if result.freed_bytes > 0 {
        let _ = app.emit(
            "auto-cleaned",
            serde_json::json!({ "freedBytes": result.freed_bytes, "removedFiles": result.removed_files }),
        );
    }
}

fn maybe_auto_boost(app: &AppHandle) {
    let rt = runtime::get();
    let due = {
        let mut last = rt.last_boost.lock().unwrap_or_else(|e| e.into_inner());
        match *last {
            None => {
                *last = Some(Instant::now());
                false
            }
            Some(t) => t.elapsed() >= Duration::from_secs(600),
        }
    };
    if !due {
        return;
    }
    let mut sys = sysinfo::System::new();
    sys.refresh_memory();
    let total = sys.total_memory();
    if total == 0 {
        return;
    }
    if (sys.used_memory() as f32 / total as f32) < 0.85 {
        return;
    }
    let result = crate::boost::boost_memory_now();
    {
        let mut last = rt.last_boost.lock().unwrap_or_else(|e| e.into_inner());
        *last = Some(Instant::now());
    }
    if result.freed_bytes > 0 {
        let _ = app.emit(
            "auto-boost",
            serde_json::json!({ "freedBytes": result.freed_bytes, "trimmedProcesses": result.trimmed_processes }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_watch_until_armed_or_configured() {
        assert!(!should_watch(false, false));
        assert!(should_watch(true, false));
        assert!(should_watch(false, true));
        assert!(should_watch(true, true));
    }
}

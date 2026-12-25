use serde::Serialize;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};
use sysinfo::{Disks, System};
use tauri::State;

use crate::SysState;

#[tauri::command]
pub fn get_app_info() -> serde_json::Value {
    serde_json::json!({
        "name": "Optimakerpro",
        "version": env!("CARGO_PKG_VERSION"),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
    })
}

#[derive(Serialize, Clone)]
pub struct DiskInfo {
    pub mount: String,
    pub total_bytes: u64,
    pub free_bytes: u64,
}

#[derive(Serialize, Clone)]
pub struct SystemSnapshot {
    pub os_name: String,
    pub os_version: String,
    pub arch: String,
    pub cpu_name: String,
    pub cpu_cores: usize,
    pub cpu_usage: f32,
    pub mem_total_bytes: u64,
    pub mem_used_bytes: u64,
    pub process_count: usize,
    pub uptime_secs: u64,
    pub disks: Vec<DiskInfo>,
}

const DISK_CACHE_TTL: Duration = Duration::from_secs(60);
const PROC_COUNT_TTL: Duration = Duration::from_secs(60);

fn cached_disks(state: &SysState) -> Vec<DiskInfo> {
    if let Ok(cache) = state.inner.disks.lock() {
        if let Some((at, disks)) = cache.as_ref() {
            if at.elapsed() < DISK_CACHE_TTL {
                return disks.clone();
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    let disks: Vec<DiskInfo> = Disks::new_with_refreshed_list()
        .list()
        .iter()
        .map(|d| DiskInfo {
            mount: d.mount_point().to_string_lossy().to_string(),
            total_bytes: d.total_space(),
            free_bytes: d.available_space(),
        })
        .filter(|d| d.total_bytes > 0)
        // The same volume can appear under several mounts; list it once.
        .filter(|d| seen.insert((d.mount.clone(), d.total_bytes)))
        .collect();
    if let Ok(mut cache) = state.inner.disks.lock() {
        *cache = Some((Instant::now(), disks.clone()));
    }
    disks
}

fn snapshot(state: &SysState) -> SystemSnapshot {
    let disks = cached_disks(state);
    let mut sys = state
        .inner
        .system
        .lock()
        .unwrap_or_else(|e| e.into_inner());

    // sysinfo's first CPU reading is meaningless (it needs two spaced
    // samples). Prime it once, on this background thread, so the first
    // dashboard number is real instead of 0% or a spike.
    if !state.inner.cpu_primed.swap(true, Ordering::Relaxed) {
        // refresh_cpu_all populates the CPU list (brand/cores) as well
        // as usage; usage-only refresh can leave cpu_cores at 0, which
        // the UI rightly rejected as incomplete data.
        sys.refresh_cpu_all();
        std::thread::sleep(Duration::from_millis(220));
    }
    sys.refresh_cpu_usage();
    if sys.cpus().is_empty() {
        sys.refresh_cpu_all();
    }
    sys.refresh_memory();

    // Process enumeration is the expensive part of a refresh, so the
    // dashboard reuses a count for up to a minute instead of rescanning
    // every process on every poll. The first snapshot always counts for
    // real, so the number is never stuck at 0.
    let process_count = {
        let cached = state
            .inner
            .proc_count
            .lock()
            .ok()
            .and_then(|c| *c)
            .filter(|(at, _)| at.elapsed() < PROC_COUNT_TTL)
            .map(|(_, n)| n);
        match cached {
            Some(n) => n,
            None => {
                sys.refresh_processes(sysinfo::ProcessesToUpdate::All);
                let n = sys.processes().len();
                if let Ok(mut cache) = state.inner.proc_count.lock() {
                    *cache = Some((Instant::now(), n));
                }
                n
            }
        }
    };

    SystemSnapshot {
        os_name: System::name().unwrap_or_else(|| "Unknown OS".to_string()),
        os_version: System::os_version().unwrap_or_default(),
        arch: std::env::consts::ARCH.to_string(),
        cpu_name: sys
            .cpus()
            .first()
            .map(|c| c.brand().trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("{} cores", sys.cpus().len())),
        cpu_cores: sys.cpus().len(),
        cpu_usage: sys.global_cpu_usage(),
        mem_total_bytes: sys.total_memory(),
        mem_used_bytes: sys.used_memory(),
        process_count,
        uptime_secs: System::uptime(),
        disks,
    }
}

/// Async + spawn_blocking: a stats refresh must never freeze the window.
#[tauri::command]
pub async fn get_system_info(state: State<'_, SysState>) -> Result<SystemSnapshot, String> {
    let state = SysState {
        inner: state.inner.clone(),
    };
    tauri::async_runtime::spawn_blocking(move || snapshot(&state))
        .await
        .map_err(|e| e.to_string())
}

#[derive(Serialize, Clone)]
pub struct ProcInfo {
    pub name: String,
    pub memory_bytes: u64,
}

#[tauri::command]
pub async fn top_processes(
    state: State<'_, SysState>,
    limit: Option<usize>,
) -> Result<Vec<ProcInfo>, String> {
    let inner = state.inner.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut sys = inner.system.lock().unwrap_or_else(|e| e.into_inner());
        sys.refresh_processes(sysinfo::ProcessesToUpdate::All);
        if let Ok(mut cache) = inner.proc_count.lock() {
            *cache = Some((Instant::now(), sys.processes().len()));
        }
        let limit = limit.unwrap_or(8).min(20);
        let mut list: Vec<ProcInfo> = sys
            .processes()
            .values()
            .map(|p| ProcInfo {
                name: p.name().to_string_lossy().to_string(),
                memory_bytes: p.memory(),
            })
            .collect();
        list.sort_by_key(|a| std::cmp::Reverse(a.memory_bytes));
        list.truncate(limit);
        list
    })
    .await
    .map_err(|e| e.to_string())
}

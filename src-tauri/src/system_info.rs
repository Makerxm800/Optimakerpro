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
// Hard bounds for the slow probes. A snapshot must never wait on disk
// enumeration or a full process scan: those run on side threads and
// the snapshot returns partial (empty disks / 0 processes, shown as —
// in the UI) instead of hanging the dashboard.
const DISK_PROBE_TIMEOUT: Duration = Duration::from_millis(1200);
const PROC_PROBE_TIMEOUT: Duration = Duration::from_millis(1500);
const LOCK_WAIT: Duration = Duration::from_millis(2000);

fn read_disks() -> Vec<DiskInfo> {
    let mut seen = std::collections::HashSet::new();
    Disks::new_with_refreshed_list()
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
        .collect()
}

fn cached_disks(state: &SysState) -> Option<Vec<DiskInfo>> {
    state
        .inner
        .disks
        .lock()
        .ok()
        .and_then(|c| c.clone())
        .filter(|(at, _)| at.elapsed() < DISK_CACHE_TTL)
        .map(|(_, d)| d)
}

/// Disks with a hard timeout: fresh cache, else a side-thread probe,
/// else whatever stale cache exists (or empty). Never blocks longer
/// than DISK_PROBE_TIMEOUT, and never spawns a second probe while one
/// is already stuck in flight.
fn disks_bounded(state: &SysState) -> Vec<DiskInfo> {
    if let Some(d) = cached_disks(state) {
        return d;
    }
    if state.inner.disks_refreshing.swap(true, Ordering::Relaxed) {
        // A probe is already running (or stuck); serve stale/empty.
        return state
            .inner
            .disks
            .lock()
            .ok()
            .and_then(|c| c.clone())
            .map(|(_, d)| d)
            .unwrap_or_default();
    }
    let inner = state.inner.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let disks = read_disks();
        if let Ok(mut cache) = inner.disks.lock() {
            *cache = Some((Instant::now(), disks.clone()));
        }
        inner.disks_refreshing.store(false, Ordering::Relaxed);
        let _ = tx.send(disks);
    });
    rx.recv_timeout(DISK_PROBE_TIMEOUT).unwrap_or_else(|_| {
        state
            .inner
            .disks
            .lock()
            .ok()
            .and_then(|c| c.clone())
            .map(|(_, d)| d)
            .unwrap_or_default()
    })
}

/// Process count with a hard timeout, on its own System instance so it
/// never holds the shared system mutex. 0 means "unknown right now".
fn process_count_bounded(state: &SysState) -> usize {
    let cached = state
        .inner
        .proc_count
        .lock()
        .ok()
        .and_then(|c| *c)
        .filter(|(at, _)| at.elapsed() < PROC_COUNT_TTL)
        .map(|(_, n)| n);
    if let Some(n) = cached {
        return n;
    }
    if state.inner.proc_refreshing.swap(true, Ordering::Relaxed) {
        return 0;
    }
    let inner = state.inner.clone();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut sys = System::new();
        sys.refresh_processes(sysinfo::ProcessesToUpdate::All);
        let n = sys.processes().len();
        if let Ok(mut cache) = inner.proc_count.lock() {
            *cache = Some((Instant::now(), n));
        }
        inner.proc_refreshing.store(false, Ordering::Relaxed);
        let _ = tx.send(n);
    });
    rx.recv_timeout(PROC_PROBE_TIMEOUT).unwrap_or(0)
}

/// OS name/version are static; read them once instead of hitting the
/// registry / OS APIs on every poll.
fn os_strings() -> &'static (String, String) {
    static OS: std::sync::OnceLock<(String, String)> = std::sync::OnceLock::new();
    OS.get_or_init(|| {
        (
            System::name().unwrap_or_else(|| "Unknown OS".to_string()),
            System::os_version().unwrap_or_default(),
        )
    })
}

fn snapshot(state: &SysState) -> SystemSnapshot {
    // Kick the slow probes first; they run on side threads with hard
    // timeouts while the core reading happens below.
    let disks_state = SysState { inner: state.inner.clone() };
    let (dtx, drx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = dtx.send(disks_bounded(&disks_state));
    });
    let proc_state = SysState { inner: state.inner.clone() };
    let (ptx, prx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = ptx.send(process_count_bounded(&proc_state));
    });

    // Core reading: memory + CPU. Wait only briefly for the shared
    // mutex (top_processes may hold it during a user-triggered scan);
    // if it stays locked, read from a fresh System instead of hanging.
    let deadline = Instant::now() + LOCK_WAIT;
    let mut guard = loop {
        match state.inner.system.try_lock() {
            Ok(g) => break Some(g),
            Err(std::sync::TryLockError::Poisoned(e)) => break Some(e.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => {
                if Instant::now() >= deadline {
                    break None;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
        }
    };
    let mut fresh;
    let sys: &mut System = match guard.as_deref_mut() {
        Some(s) => s,
        None => {
            fresh = System::new();
            &mut fresh
        }
    };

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

    let (os_name, os_version) = os_strings().clone();
    let cpu_name = sys
        .cpus()
        .first()
        .map(|c| c.brand().trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("{} cores", sys.cpus().len()));
    let snap = SystemSnapshot {
        os_name,
        os_version,
        arch: std::env::consts::ARCH.to_string(),
        cpu_name,
        cpu_cores: sys.cpus().len(),
        cpu_usage: sys.global_cpu_usage(),
        mem_total_bytes: sys.total_memory(),
        mem_used_bytes: sys.used_memory(),
        process_count: 0,
        uptime_secs: System::uptime(),
        disks: Vec::new(),
    };
    drop(guard);

    // Collect the bounded probes; each already enforces its own
    // timeout, so these waits are short. Partial is fine.
    let mut snap = snap;
    snap.disks = drx
        .recv_timeout(DISK_PROBE_TIMEOUT + Duration::from_millis(300))
        .unwrap_or_default();
    snap.process_count = prx
        .recv_timeout(PROC_PROBE_TIMEOUT + Duration::from_millis(300))
        .unwrap_or(0);
    snap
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
    /// How many processes were aggregated into this row (chrome.exe ×12).
    pub instances: u32,
    /// Real exe path, for the app icon + tooltip. Empty when unknown.
    pub exe_path: String,
    /// Share of total RAM, percent.
    pub mem_share_pct: f32,
}

/// Aggregate processes by exe (falling back to name): one row per app
/// with summed memory and an instance count, biggest first.
pub fn aggregate_processes(
    raw: Vec<(String, String, u64)>,
    total_mem: u64,
    limit: usize,
) -> Vec<ProcInfo> {
    let mut by_key: std::collections::HashMap<String, ProcInfo> = std::collections::HashMap::new();
    for (name, exe_path, memory) in raw {
        let key = if exe_path.is_empty() {
            name.to_lowercase()
        } else {
            exe_path.to_lowercase()
        };
        let entry = by_key.entry(key).or_insert_with(|| ProcInfo {
            name: name.clone(),
            memory_bytes: 0,
            instances: 0,
            exe_path: exe_path.clone(),
            mem_share_pct: 0.0,
        });
        entry.memory_bytes = entry.memory_bytes.saturating_add(memory);
        entry.instances += 1;
        if entry.exe_path.is_empty() && !exe_path.is_empty() {
            entry.exe_path = exe_path;
        }
    }
    let mut list: Vec<ProcInfo> = by_key.into_values().collect();
    for p in list.iter_mut() {
        p.mem_share_pct = if total_mem > 0 {
            (p.memory_bytes as f64 / total_mem as f64 * 100.0) as f32
        } else {
            0.0
        };
    }
    list.sort_by_key(|a| std::cmp::Reverse(a.memory_bytes));
    list.truncate(limit);
    list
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
        sys.refresh_memory();
        let total_mem = sys.total_memory();
        let limit = limit.unwrap_or(8).min(20);
        let raw: Vec<(String, String, u64)> = sys
            .processes()
            .values()
            .map(|p| {
                (
                    p.name().to_string_lossy().to_string(),
                    p.exe()
                        .map(|e| e.to_string_lossy().to_string())
                        .unwrap_or_default(),
                    p.memory(),
                )
            })
            .collect();
        aggregate_processes(raw, total_mem, limit)
    })
    .await
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_processes_aggregate_with_instances_and_share() {
        let raw = vec![
            ("chrome.exe".into(), r"C:\Chrome\chrome.exe".into(), 300),
            ("chrome.exe".into(), r"c:\chrome\CHROME.EXE".into(), 200),
            ("steam.exe".into(), r"C:\Steam\steam.exe".into(), 400),
            ("mystery".into(), String::new(), 100),
        ];
        let list = aggregate_processes(raw, 1000, 8);
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].name, "chrome.exe");
        assert_eq!(list[0].memory_bytes, 500);
        assert_eq!(list[0].instances, 2);
        assert!((list[0].mem_share_pct - 50.0).abs() < 0.01);
        assert_eq!(list[1].instances, 1);
    }
}

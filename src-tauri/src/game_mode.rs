//! Game Mode: game detection, per-game CPU affinity tweaks and real
//! Windows system optimizations (registry / powercfg).
//!
//! Everything here runs without admin except tweaks marked `needs_admin`,
//! which are applied through an elevated `reg import` (one UAC prompt).

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::PathBuf;

#[cfg(windows)]
use winreg::enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, KEY_SET_VALUE};
#[cfg(windows)]
use winreg::RegKey;

// ============================================================
// Persistence (games + per-game tweaks)
// ============================================================

/// Serialized snake_case — the exact keys ui/main.js reads
/// (disable_cpu0, exe_path, ...). Aliases keep games.json files written
/// by older camelCase builds loading correctly.
#[derive(Serialize, Deserialize, Clone, Default, Debug)]
#[serde(default)]
pub struct GameTweaks {
    #[serde(alias = "disableCpu0")]
    pub disable_cpu0: bool,
    #[serde(alias = "disableEcores")]
    pub disable_ecores: bool,
    #[serde(alias = "disableSmt")]
    pub disable_smt: bool,
    #[serde(alias = "fsoOff")]
    pub fso_off: bool,
}

impl GameTweaks {
    pub fn any_affinity(&self) -> bool {
        self.disable_cpu0 || self.disable_ecores || self.disable_smt
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(default)]
pub struct GameEntry {
    pub id: String,
    pub name: String,
    #[serde(alias = "exePath")]
    pub exe_path: String,
    #[serde(alias = "exeName")]
    pub exe_name: String,
    pub source: String,
    pub tweaks: GameTweaks,
    #[serde(default)]
    pub running: bool,
}

impl Default for GameEntry {
    fn default() -> Self {
        GameEntry {
            id: String::new(),
            name: String::new(),
            exe_path: String::new(),
            exe_name: String::new(),
            source: "Manual".to_string(),
            tweaks: GameTweaks::default(),
            running: false,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]
struct GamesFile {
    manual: Vec<GameEntry>,
    hidden: Vec<String>,
    tweaks: std::collections::HashMap<String, GameTweaks>,
}

pub(crate) fn data_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| {
            dirs::home_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join(".local/share")
        })
        .join("Optimakerpro")
}

fn games_file_path() -> PathBuf {
    data_dir().join("games.json")
}

fn load_games_file() -> GamesFile {
    std::fs::read_to_string(games_file_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_games_file(file: &GamesFile) -> Result<(), String> {
    let json = serde_json::to_string_pretty(file).map_err(|e| e.to_string())?;
    crate::settings::write_atomic(&games_file_path(), &json)
}

/// True when any per-game affinity tweak is configured. Cheap file read —
/// the guard thread uses this to decide whether watching is needed at all.
pub fn has_affinity_tweaks() -> bool {
    load_games_file()
        .tweaks
        .values()
        .any(|t| t.any_affinity())
}

/// Lowercase exe names of known games, for memory-boost protection.
/// Uses the cache / saved manual games only — never triggers detection.
pub fn known_game_exe_names() -> std::collections::HashSet<String> {
    let mut names = std::collections::HashSet::new();
    if let Ok(cache) = GAMES_CACHE.lock() {
        if let Some((_, games)) = cache.as_ref() {
            for g in games {
                names.insert(g.exe_name.to_lowercase());
            }
            return names;
        }
    }
    for g in load_games_file().manual {
        names.insert(g.exe_name.to_lowercase());
    }
    names
}

// ============================================================
// CPU topology (P-cores / E-cores / SMT)
// ============================================================

#[derive(Serialize, Clone)]
pub struct CoreTopology {
    pub cores: usize,
    pub logical: usize,
    pub e_cores: usize,
    pub smt: bool,
}

#[cfg(windows)]
mod topology {
    pub type Handle = *mut std::os::raw::c_void;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetLogicalProcessorInformationEx(
            relation: u32,
            buffer: *mut u8,
            length: *mut u32,
        ) -> i32;
        fn GetCurrentProcess() -> Handle;
        fn GetProcessAffinityMask(
            process: Handle,
            process_mask: *mut usize,
            system_mask: *mut usize,
        ) -> i32;
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
        fn CloseHandle(handle: Handle) -> i32;
        fn SetProcessAffinityMask(process: Handle, mask: usize) -> i32;
    }

    pub const RELATION_PROCESSOR_CORE: u32 = 0;
    pub const PROCESS_SET_INFORMATION: u32 = 0x0200;
    pub const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;

    fn le32(bytes: &[u8], off: usize) -> u32 {
        u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
    }

    /// Per-core (affinity mask, efficiency class). efficiency_class > 0
    /// marks a performance core on hybrid (P/E) CPUs.
    pub fn core_masks() -> Vec<(usize, u8)> {
        unsafe {
            let mut len: u32 = 0;
            let _ = GetLogicalProcessorInformationEx(
                RELATION_PROCESSOR_CORE,
                std::ptr::null_mut(),
                &mut len,
            );
            if len == 0 {
                return Vec::new();
            }
            let mut buf = vec![0u8; len as usize];
            let ok = GetLogicalProcessorInformationEx(
                RELATION_PROCESSOR_CORE,
                buf.as_mut_ptr(),
                &mut len,
            );
            if ok == 0 {
                return Vec::new();
            }
            buf.truncate(len as usize);

            let mut out = Vec::new();
            let mut pos = 0usize;
            while pos + 8 <= buf.len() {
                let size = le32(&buf, pos + 4) as usize;
                if size < 40 || pos + size > buf.len() {
                    break;
                }
                // SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX:
                //   Relation(4) Size(4)
                //   PROCESSOR_RELATIONSHIP:
                //     Flags(1) EfficiencyClass(1) Reserved(20) GroupCount(2)
                //     GroupMask[0]: Mask(usize) ...
                let class = buf[pos + 8 + 1];
                // GroupMask.Mask is a ULONG_PTR: 8 bytes on x86-64, 4 on i686.
                // Always parse the 8-byte window as u64 and truncate to usize.
                let raw = u64::from_le_bytes(buf[pos + 32..pos + 40].try_into().unwrap_or([0; 8]));
                let mask = raw as usize;
                if mask != 0 {
                    out.push((mask, class));
                }
                pos += size;
            }
            out
        }
    }

    pub fn system_mask() -> usize {
        unsafe {
            let (mut pmask, mut smask) = (0usize, 0usize);
            if GetProcessAffinityMask(GetCurrentProcess(), &mut pmask, &mut smask) != 0 {
                smask
            } else {
                0
            }
        }
    }

    pub fn set_affinity(pid: u32, mask: usize) -> Result<(), String> {
        unsafe {
            let handle = OpenProcess(
                PROCESS_SET_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid,
            );
            if handle.is_null() {
                return Err("Could not open the game process".to_string());
            }
            let (mut pmask, mut smask) = (0usize, 0usize);
            if GetProcessAffinityMask(handle, &mut pmask, &mut smask) == 0 {
                CloseHandle(handle);
                return Err("Could not read the process affinity".to_string());
            }
            let target = pmask & smask & mask;
            if target == 0 {
                CloseHandle(handle);
                return Err("Those cores aren't available to this process".to_string());
            }
            let ok = SetProcessAffinityMask(handle, target);
            CloseHandle(handle);
            if ok == 0 {
                Err("Windows refused to change the affinity (protected process?)".to_string())
            } else {
                Ok(())
            }
        }
    }
}

#[cfg(windows)]
fn has_perf_class(masks: &[(usize, u8)]) -> bool {
    masks.iter().any(|(_, c)| *c > 0)
}

#[cfg(windows)]
fn p_core_mask() -> usize {
    topology::core_masks()
        .iter()
        .filter(|(_, c)| *c > 0)
        .fold(0usize, |acc, (m, _)| acc | m)
}

#[cfg(windows)]
fn smt_free_mask() -> usize {
    topology::core_masks()
        .iter()
        .fold(0usize, |acc, (m, _)| {
            let lowest = m.trailing_zeros();
            if lowest < 64 {
                acc | (1usize << lowest)
            } else {
                acc
            }
        })
}

pub fn core_topology() -> CoreTopology {
    core_topology_impl()
}

#[cfg(windows)]
fn core_topology_impl() -> CoreTopology {
    let masks = topology::core_masks();
    let sys = topology::system_mask();
    let hybrid = has_perf_class(&masks);
    CoreTopology {
        cores: masks.len(),
        logical: sys.count_ones() as usize,
        e_cores: if hybrid {
            masks.iter().filter(|(_, c)| *c == 0).count()
        } else {
            0
        },
        smt: masks.iter().any(|(m, _)| m.count_ones() > 1),
    }
}

#[cfg(not(windows))]
fn core_topology_impl() -> CoreTopology {
    CoreTopology {
        cores: 0,
        logical: 0,
        e_cores: 0,
        smt: false,
    }
}

fn compute_mask(tweaks: &GameTweaks) -> Result<usize, String> {
    compute_mask_impl(tweaks)
}

#[cfg(windows)]
fn compute_mask_impl(tweaks: &GameTweaks) -> Result<usize, String> {
    let sys = topology::system_mask();
    if sys == 0 {
        return Err("Could not read CPU topology".to_string());
    }
    let hybrid = has_perf_class(&topology::core_masks());
    let mut target = sys;
    if tweaks.disable_ecores && hybrid {
        target &= p_core_mask();
    }
    if tweaks.disable_smt {
        target &= smt_free_mask();
    }
    if tweaks.disable_cpu0 {
        target &= !1usize;
    }
    if target == 0 {
        return Err("These tweaks cancel each other out — no cores left".to_string());
    }
    Ok(target)
}

#[cfg(not(windows))]
fn compute_mask_impl(_tweaks: &GameTweaks) -> Result<usize, String> {
    Err("Game tweaks are Windows-only".to_string())
}

pub fn apply_affinity_pid(pid: u32, tweaks: &GameTweaks) -> Result<(), String> {
    apply_affinity_pid_impl(pid, tweaks)
}

#[cfg(windows)]
fn apply_affinity_pid_impl(pid: u32, tweaks: &GameTweaks) -> Result<(), String> {
    let mask = compute_mask(tweaks)?;
    topology::set_affinity(pid, mask)
}

#[cfg(not(windows))]
fn apply_affinity_pid_impl(_pid: u32, _tweaks: &GameTweaks) -> Result<(), String> {
    Err("Game tweaks are Windows-only".to_string())
}

// ============================================================
// Running-process detection
// ============================================================

#[cfg(windows)]
fn running_exe_names() -> HashSet<String> {
    let mut sys = sysinfo::System::new();
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All);
    let mut names = HashSet::new();
    for process in sys.processes().values() {
        if let Some(exe) = process.exe() {
            if let Some(n) = exe.file_name() {
                names.insert(n.to_string_lossy().to_lowercase());
            }
        }
        names.insert(process.name().to_string_lossy().to_lowercase());
    }
    names
}

#[cfg(not(windows))]
fn running_exe_names() -> HashSet<String> {
    HashSet::new()
}

fn is_running(entry: &GameEntry, running: &HashSet<String>) -> bool {
    let n = entry.exe_name.to_lowercase();
    running.contains(&n) || running.contains(&n.trim_end_matches(".exe").to_string())
}

// ============================================================
// Game detection: Steam / Epic / Riot
// ============================================================

#[cfg(windows)]
fn steam_libraries() -> Vec<PathBuf> {
    let mut libs = Vec::new();
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let Ok(key) = hkcu.open_subkey_with_flags(r"Software\Valve\Steam", KEY_READ) else {
        return libs;
    };
    let Ok(steam_path) = key.get_value::<String, _>("SteamPath") else {
        return libs;
    };
    let steam = PathBuf::from(&steam_path);
    libs.push(steam.clone());
    let mut seen_libs = std::collections::HashSet::new();
    seen_libs.insert(steam.to_string_lossy().to_lowercase());
    let vdf = steam.join("steamapps").join("libraryfolders.vdf");
    if let Ok(text) = std::fs::read_to_string(&vdf) {
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.starts_with("\"path\"") {
                let raw = trimmed
                    .trim_start_matches("\"path\"")
                    .trim()
                    .trim_matches('"')
                    .replace("\\\\", "\\");
                if !raw.is_empty() && seen_libs.insert(raw.to_lowercase()) {
                    libs.push(PathBuf::from(raw));
                }
            }
        }
    }
    libs
}

fn acf_value(line: &str) -> String {
    line.split('"').nth(3).unwrap_or("").to_string()
}

#[cfg(windows)]
fn detect_steam() -> Vec<GameEntry> {
    let mut games = Vec::new();
    for lib in steam_libraries() {
        let steamapps = lib.join("steamapps");
        let Ok(entries) = std::fs::read_dir(&steamapps) else {
            continue;
        };
        for entry in entries.flatten() {
            let fname = entry.file_name().to_string_lossy().to_string();
            if !fname.starts_with("appmanifest_") || !fname.ends_with(".acf") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(entry.path()) else {
                continue;
            };
            let (mut app_name, mut install_dir) = (String::new(), String::new());
            for line in text.lines() {
                let t = line.trim();
                if app_name.is_empty() && t.starts_with("\"name\"") {
                    app_name = acf_value(t);
                } else if install_dir.is_empty() && t.starts_with("\"installdir\"") {
                    install_dir = acf_value(t);
                }
            }
            if app_name.is_empty() || install_dir.is_empty() {
                continue;
            }
            let install = steamapps.join("common").join(&install_dir);
            if !install.is_dir() {
                continue;
            }
            if let Some(exe) = find_main_exe(&install) {
                games.push(make_entry(app_name, exe, "Steam"));
            }
        }
    }
    games
}

fn normalize_name(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_lowercase()
}

fn find_main_exe(dir: &PathBuf) -> Option<PathBuf> {
    // Score: an exe named like the install folder is almost certainly the
    // game; otherwise the largest exe wins.
    let folder = dir
        .file_name()
        .map(|f| normalize_name(&f.to_string_lossy()))
        .unwrap_or_default();
    let mut best: Option<(u64, PathBuf)> = None;
    scan_dir(dir, 0, &folder, &mut best);
    best.map(|(_, p)| p)
}

fn scan_dir(dir: &PathBuf, depth: usize, folder: &str, best: &mut Option<(u64, PathBuf)>) {
    scan_dir_budget(dir, depth, folder, best, &mut 20_000u64);
}

fn scan_dir_budget(
    dir: &PathBuf,
    depth: usize,
    folder: &str,
    best: &mut Option<(u64, PathBuf)>,
    budget: &mut u64,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if *budget == 0 {
            return; // pathological install folder: stop, keep best-so-far
        }
        *budget -= 1;
        let path = entry.path();
        if path.is_dir() {
            if depth < 2 {
                scan_dir_budget(&path, depth + 1, folder, best, budget);
            }
        } else {
            consider_exe(&path, folder, best);
        }
    }
}

fn consider_exe(path: &PathBuf, folder: &str, best: &mut Option<(u64, PathBuf)>) {
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase());
    if ext.as_deref() != Some("exe") {
        return;
    }
    let name = path
        .file_name()
        .map(|f| f.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    // Helper/installer executables only. Broad substrings like "unity" or
    // "update" used to skip real games (Unity titles, "Update" in a name).
    const SKIP: [&str; 11] = [
        "uninstall", "crashhandler", "crashpad", "unitycrash", "redist", "dxsetup",
        "vcredist", "setup", "eula", "updater", "launcher_helper",
    ];
    if SKIP.iter().any(|s| name.contains(s)) {
        return;
    }
    if let Ok(meta) = std::fs::metadata(path) {
        let stem = path
            .file_stem()
            .map(|f| normalize_name(&f.to_string_lossy()))
            .unwrap_or_default();
        let name_bonus = if !folder.is_empty()
            && (stem == folder || stem.starts_with(folder) || folder.starts_with(&stem))
            && stem.len() >= 3
        {
            1u64 << 62
        } else {
            0
        };
        let score = name_bonus.saturating_add(meta.len());
        if best.as_ref().map(|(s, _)| score > *s).unwrap_or(true) {
            *best = Some((score, path.clone()));
        }
    }
}

#[cfg(windows)]
fn detect_epic() -> Vec<GameEntry> {
    let mut games = Vec::new();
    let manifests = PathBuf::from(std::env::var_os("PROGRAMDATA").unwrap_or_default())
        .join("Epic")
        .join("EpicGamesLauncher")
        .join("Data")
        .join("Manifests");
    let Ok(entries) = std::fs::read_dir(&manifests) else {
        return games;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.extension().map(|e| e.to_string_lossy().eq_ignore_ascii_case("item")).unwrap_or(false) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&text) else {
            continue;
        };
        let name = v.get("DisplayName").and_then(|s| s.as_str()).unwrap_or("").to_string();
        let install = v.get("InstallLocation").and_then(|s| s.as_str()).unwrap_or("").to_string();
        let launch = v.get("LaunchExecutable").and_then(|s| s.as_str()).unwrap_or("").to_string();
        if name.is_empty() || install.is_empty() || launch.is_empty() {
            continue;
        }
        let exe = PathBuf::from(&install).join(&launch);
        if exe.is_file() {
            games.push(make_entry(name, exe, "Epic"));
        }
    }
    games
}

#[cfg(windows)]
fn detect_riot() -> Vec<GameEntry> {
    let mut games = Vec::new();
    let Ok(uninstall) = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey_with_flags(
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall",
        KEY_READ,
    ) else {
        return games;
    };
    for sub in uninstall.enum_keys().flatten() {
        if let Ok(key) = uninstall.open_subkey_with_flags(&sub, KEY_READ) {
            let Ok(display) = key.get_value::<String, _>("DisplayName") else {
                continue;
            };
            let lower = display.to_lowercase();
            if !(lower.contains("league of legends") || lower.contains("valorant")) {
                continue;
            }
            if let Ok(location) = key.get_value::<String, _>("InstallLocation") {
                let dir = PathBuf::from(&location);
                for candidate in [
                    "VALORANT-Win64-Shipping.exe",
                    "VALORANT.exe",
                    "LeagueClient.exe",
                    "League of Legends.exe",
                ] {
                    let exe = dir.join(candidate);
                    if exe.is_file() {
                        games.push(make_entry(display.clone(), exe, "Riot"));
                        break;
                    }
                }
            }
        }
    }
    games
}

fn make_entry(name: String, exe: PathBuf, source: &str) -> GameEntry {
    let exe_path = exe.to_string_lossy().to_string();
    let exe_name = exe
        .file_name()
        .map(|f| f.to_string_lossy().to_string())
        .unwrap_or_default();
    let id = format!("{}-{:x}", source.to_lowercase(), crate::runtime::fnv1a(exe_path.as_bytes()));
    GameEntry {
        id,
        name,
        exe_path,
        exe_name,
        source: source.to_string(),
        tweaks: GameTweaks::default(),
        running: false,
    }
}

fn merge_saved_tweaks(mut entry: GameEntry, file: &GamesFile) -> GameEntry {
    if let Some(t) = file.tweaks.get(&entry.id) {
        entry.tweaks = t.clone();
    }
    entry
}

// ============================================================
// Commands
// ============================================================

#[tauri::command]
pub fn get_core_topology() -> CoreTopology {
    core_topology()
}

/// Detected+manual games, cached. Detection walks registries, manifests
/// and install folders — far too heavy to repeat on every UI refresh or
/// every tweak save. Running flags are recomputed per call.
static GAMES_CACHE: std::sync::Mutex<Option<(std::time::Instant, Vec<GameEntry>)>> =
    std::sync::Mutex::new(None);
const GAMES_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(300);

fn detect_all_games() -> Vec<GameEntry> {
    let file = load_games_file();
    #[cfg(windows)]
    let mut detected: Vec<GameEntry> = {
        let mut g = detect_steam();
        g.extend(detect_epic());
        g.extend(detect_riot());
        g
    };
    #[cfg(not(windows))]
    let mut detected: Vec<GameEntry> = Vec::new();

    let mut out: Vec<GameEntry> = Vec::new();
    let mut seen = HashSet::new();
    for g in detected.drain(..) {
        if file.hidden.contains(&g.id) || seen.contains(&g.id) {
            continue;
        }
        seen.insert(g.id.clone());
        out.push(merge_saved_tweaks(g, &file));
    }
    for m in file.manual.clone() {
        if file.hidden.contains(&m.id) || seen.contains(&m.id) {
            continue;
        }
        seen.insert(m.id.clone());
        out.push(merge_saved_tweaks(m, &file));
    }
    out.sort_by_key(|a| a.name.to_lowercase());
    out
}

pub fn list_games_cached(force_refresh: bool) -> Vec<GameEntry> {
    if !force_refresh {
        if let Ok(cache) = GAMES_CACHE.lock() {
            if let Some((at, games)) = cache.as_ref() {
                if at.elapsed() < GAMES_CACHE_TTL {
                    return games.clone();
                }
            }
        }
    }
    let games = detect_all_games();
    if let Ok(mut cache) = GAMES_CACHE.lock() {
        *cache = Some((std::time::Instant::now(), games.clone()));
    }
    games
}

fn invalidate_games_cache() {
    if let Ok(mut cache) = GAMES_CACHE.lock() {
        *cache = None;
    }
}

#[tauri::command]
pub async fn list_games(force_refresh: Option<bool>) -> Result<Vec<GameEntry>, String> {
    // Opening Game Mode is the user asking for detection — arm the watcher.
    crate::runtime::arm_game_watch();
    tauri::async_runtime::spawn_blocking(move || {
        let mut games = list_games_cached(force_refresh.unwrap_or(false));
        let running = running_exe_names();
        for g in &mut games {
            g.running = is_running(g, &running);
        }
        games
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn add_game_from_path(path: String) -> Result<GameEntry, String> {
    tauri::async_runtime::spawn_blocking(move || add_game_from_path_impl(path))
        .await
        .map_err(|e| e.to_string())?
}

fn add_game_from_path_impl(path: String) -> Result<GameEntry, String> {
    let exe = PathBuf::from(&path);
    if !exe.is_file() {
        return Err("That file doesn't exist".to_string());
    }
    if !exe.extension().map(|e| e.to_string_lossy().eq_ignore_ascii_case("exe")).unwrap_or(false) {
        return Err("Pick the game's .exe file".to_string());
    }
    let entry = make_entry(
        exe.file_stem()
            .map(|s| s.to_string_lossy().to_string())
            .unwrap_or_else(|| "Game".to_string()),
        exe,
        "Manual",
    );
    let mut file = load_games_file();
    // Re-adding a previously removed game must work: clear its hidden id.
    file.hidden.retain(|id| id != &entry.id);
    if !file.manual.iter().any(|g| g.id == entry.id) {
        file.manual.push(entry.clone());
    }
    save_games_file(&file)?;
    invalidate_games_cache();
    Ok(merge_saved_tweaks(entry, &file))
}

#[tauri::command]
pub async fn remove_game(id: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let mut file = load_games_file();
        file.manual.retain(|g| g.id != id);
        if !file.hidden.contains(&id) {
            file.hidden.push(id.clone());
        }
        file.tweaks.remove(&id);
        save_games_file(&file)?;
        invalidate_games_cache();
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[cfg(windows)]
fn set_fso(entry: &GameEntry, enable: bool) -> Result<(), String> {
    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    // The Layers key does not exist until something creates it.
    let (key, _) = hkcu
        .create_subkey_with_flags(
            r"Software\Microsoft\Windows NT\CurrentVersion\AppCompatFlags\Layers",
            KEY_SET_VALUE | KEY_READ,
        )
        .map_err(|e| e.to_string())?;
    let value_name = entry.exe_path.clone();
    const TOKEN: &str = "DISABLEDXMAXIMIZEDWINDOWEDMODE";
    let existing: String = key.get_value(&value_name).unwrap_or_default();
    if enable {
        if existing.contains(TOKEN) {
            return Ok(());
        }
        let new_val = if existing.trim().is_empty() {
            format!("~ {}", TOKEN)
        } else {
            format!("{} {}", existing.trim_end(), TOKEN)
        };
        key.set_value(&value_name, &new_val).map_err(|e| e.to_string())?;
    } else if existing.contains(TOKEN) {
        let cleaned = existing
            .split_whitespace()
            .filter(|w| *w != TOKEN)
            .collect::<Vec<_>>()
            .join(" ");
        if cleaned.is_empty() || cleaned == "~" {
            let _ = key.delete_value(&value_name);
        } else {
            key.set_value(&value_name, &cleaned).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

#[cfg(windows)]
fn apply_single(entry: &GameEntry, tweak: &str, tweaks: &GameTweaks, enabled: bool) -> Result<(), String> {
    match tweak {
        "fso_off" => set_fso(entry, enabled),
        _ => {
            // Not running? Nothing to do live — the watcher applies the
            // tweaks automatically the next time the game launches.
            let Some(pid) = find_pid_by_exe(&entry.exe_name) else {
                return Ok(());
            };
            if tweaks.any_affinity() {
                let mask = compute_mask(tweaks)?;
                topology::set_affinity(pid, mask)
            } else {
                let sys = topology::system_mask();
                if sys == 0 {
                    return Err("Could not read CPU topology".to_string());
                }
                topology::set_affinity(pid, sys)
            }
        }
    }
}

#[cfg(not(windows))]
fn apply_single(_entry: &GameEntry, _tweak: &str, _tweaks: &GameTweaks, _enabled: bool) -> Result<(), String> {
    Err("Game tweaks are Windows-only".to_string())
}

#[cfg(windows)]
pub fn apply_affinity_for_entry(entry: &GameEntry, tweaks: &GameTweaks) -> Result<(), String> {
    if !tweaks.any_affinity() {
        return Ok(());
    }
    let mask = compute_mask(tweaks)?;
    let pid = find_pid_by_exe(&entry.exe_name).ok_or("Game isn't running right now")?;
    topology::set_affinity(pid, mask)
}

#[cfg(not(windows))]
pub fn apply_affinity_for_entry(_entry: &GameEntry, _tweaks: &GameTweaks) -> Result<(), String> {
    Err("Game tweaks are Windows-only".to_string())
}

pub fn find_pid_by_exe(exe_name: &str) -> Option<u32> {
    let target = exe_name.to_lowercase();
    let stripped = target.trim_end_matches(".exe").to_string();
    let mut sys = sysinfo::System::new();
    sys.refresh_processes(sysinfo::ProcessesToUpdate::All);
    for (pid, process) in sys.processes() {
        let name = process.name().to_string_lossy().to_lowercase();
        let exe_match = process
            .exe()
            .and_then(|e| e.file_name())
            .map(|f| f.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        if name == target || exe_match == target || name == stripped || exe_match == stripped {
            return Some(pid.as_u32());
        }
    }
    None
}

fn find_game_entry(game_id: &str) -> Option<GameEntry> {
    // Cached list — saving a tweak must not re-run full game detection.
    list_games_cached(false)
        .into_iter()
        .find(|g| g.id == game_id)
}

#[tauri::command]
pub async fn set_game_tweak(
    game_id: String,
    tweak: String,
    enabled: bool,
) -> Result<GameTweaks, String> {
    tauri::async_runtime::spawn_blocking(move || set_game_tweak_impl(game_id, tweak, enabled))
        .await
        .map_err(|e| e.to_string())?
}

fn set_game_tweak_impl(game_id: String, tweak: String, enabled: bool) -> Result<GameTweaks, String> {
    let mut file = load_games_file();
    let mut tweaks = file.tweaks.get(&game_id).cloned().unwrap_or_default();
    match tweak.as_str() {
        "disable_cpu0" => tweaks.disable_cpu0 = enabled,
        "disable_ecores" => tweaks.disable_ecores = enabled,
        "disable_smt" => tweaks.disable_smt = enabled,
        "fso_off" => tweaks.fso_off = enabled,
        other => return Err(format!("Unknown tweak: {}", other)),
    }
    // Apply first, save second: a failed apply must not persist a state
    // the system never accepted.
    if let Some(entry) = find_game_entry(&game_id) {
        apply_single(&entry, &tweak, &tweaks, enabled)?;
    }
    file.tweaks.insert(game_id, tweaks.clone());
    save_games_file(&file)?;
    invalidate_games_cache();
    if tweaks.any_affinity() {
        crate::runtime::arm_game_watch();
    }
    Ok(tweaks)
}

/// Apply affinity to a running game right now (Boost button).
#[tauri::command]
pub async fn boost_game(game_id: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || boost_game_impl(game_id))
        .await
        .map_err(|e| e.to_string())?
}

fn boost_game_impl(game_id: String) -> Result<String, String> {
    let file = load_games_file();
    let tweaks = file.tweaks.get(&game_id).cloned().unwrap_or_default();
    let entry = find_game_entry(&game_id).ok_or("Game not found")?;
    if !tweaks.any_affinity() {
        return Err("Enable a core tweak for this game first".to_string());
    }
    apply_affinity_for_entry(&entry, &tweaks)?;
    Ok(format!("{} is now pinned to the selected cores", entry.name))
}

// ============================================================
// System tweaks catalog
// ============================================================

#[derive(Serialize, Clone)]
pub struct TweakDef {
    pub id: &'static str,
    pub category: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub detail: &'static str,
    pub badge: &'static str,
    pub needs_admin: bool,
    pub needs_restart: bool,
    pub keys: Vec<&'static str>,
    /// Real expected impact 1 (tiny) .. 5 (biggest). Drives the
    /// Recommended ordering — no invented FPS numbers anywhere.
    pub impact: u8,
    /// In the Recommended list (best first). Everything is in All.
    pub recommended: bool,
    /// Catalog generation for the Newest sort (2 = added in v1.2.3).
    pub added: u32,
}

#[derive(Serialize, Clone)]
pub struct TweakState {
    pub id: String,
    pub active: bool,
    pub error: Option<String>,
}

pub fn catalog() -> Vec<TweakDef> {
    vec![
        TweakDef {
            id: "windows_game_mode",
            category: "fps",
            title: "Windows Game Mode",
            description: "Lets Windows prioritise the game you're playing and pause background work.",
            detail: "Sets HKCU\\Software\\Microsoft\\GameBar → AutoGameModeEnabled=1 and AllowAutoGameMode=1. Windows then gives the foreground game priority for CPU and memory. Turning it off sets AutoGameModeEnabled=0.",
            badge: "safe",
            needs_admin: false,
            needs_restart: false,
            keys: vec!["HKCU\\Software\\Microsoft\\GameBar"],
            impact: 4,
            recommended: true,
            added: 1,
        },
        TweakDef {
            id: "game_dvr_off",
            category: "fps",
            title: "Disable Game DVR recording",
            description: "Stops Windows from silently recording gameplay in the background.",
            detail: "Sets HKCU\\System\\GameConfigStore → GameDVR_Enabled=0 and HKCU\\...\\GameDVR → AppCaptureEnabled=0. The background clip recorder (Win+G) stops consuming GPU time. Deactivating re-enables it.",
            badge: "safe",
            needs_admin: false,
            needs_restart: false,
            keys: vec!["HKCU\\System\\GameConfigStore", "HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\GameDVR"],
            impact: 5,
            recommended: true,
            added: 1,
        },
        TweakDef {
            id: "power_plan_high",
            category: "fps",
            title: "High performance power plan",
            description: "Switches Windows to the High Performance plan so the CPU doesn't idle down mid-game.",
            detail: "Runs powercfg /setactive for the High Performance scheme (8c5e7fda-…). Applies instantly, no restart. Deactivating switches back to the Balanced plan.",
            badge: "safe",
            needs_admin: false,
            needs_restart: false,
            keys: vec!["powercfg /getactivescheme"],
            impact: 4,
            recommended: true,
            added: 1,
        },
        TweakDef {
            id: "mouse_precision_off",
            category: "fps",
            title: "Disable mouse acceleration",
            description: "Turns off 'Enhance pointer precision' for 1:1 mouse movements — essential for aim.",
            detail: "Sets HKCU\\Control Panel\\Mouse → MouseSpeed=0, MouseThreshold1=0, MouseThreshold2=0. Applies at your next sign-in. Deactivating restores the Windows defaults (1 / 6 / 6).",
            badge: "safe",
            needs_admin: false,
            needs_restart: true,
            keys: vec!["HKCU\\Control Panel\\Mouse"],
            impact: 3,
            recommended: true,
            added: 1,
        },
        TweakDef {
            id: "gpu_scheduling",
            category: "fps",
            title: "Hardware-accelerated GPU scheduling",
            description: "Hands GPU scheduling to a dedicated processor for lower latency (restart required).",
            detail: "Sets HKLM\\SYSTEM\\CurrentControlSet\\Control\\GraphicsDrivers → HwSchMode=2. Needs administrator approval (UAC) and a full restart. Older GPUs/drivers ignore it.",
            badge: "advanced",
            needs_admin: true,
            needs_restart: true,
            keys: vec!["HKLM\\SYSTEM\\CurrentControlSet\\Control\\GraphicsDrivers"],
            impact: 4,
            recommended: true,
            added: 1,
        },
        TweakDef {
            id: "network_throttling",
            category: "network",
            title: "Disable network throttling",
            description: "Stops Windows from capping network traffic while multimedia plays.",
            detail: "Sets HKLM\\…\\Multimedia\\SystemProfile → NetworkThrottlingIndex=0xFFFFFFFF. Windows normally limits network throughput to 10 packets per millisecond while media plays — this removes that cap. Needs admin + restart.",
            badge: "advanced",
            needs_admin: true,
            needs_restart: true,
            keys: vec!["HKLM\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Multimedia\\SystemProfile"],
            impact: 3,
            recommended: false,
            added: 1,
        },
        TweakDef {
            id: "system_responsiveness",
            category: "network",
            title: "System responsiveness for games",
            description: "Reserves fewer CPU cycles for background tasks (20% → 10%).",
            detail: "Sets HKLM\\…\\Multimedia\\SystemProfile → SystemResponsiveness=10. Windows reserves CPU for background services; halving it gives games more headroom. Needs admin + restart. Deactivating restores the default 20.",
            badge: "advanced",
            needs_admin: true,
            needs_restart: true,
            keys: vec!["HKLM\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Multimedia\\SystemProfile"],
            impact: 3,
            recommended: false,
            added: 1,
        },
        TweakDef {
            id: "games_priority",
            category: "network",
            title: "Games task priority",
            description: "Raises CPU/GPU priority and I/O bandwidth for the 'Games' scheduling class.",
            detail: "Sets HKLM\\…\\Multimedia\\SystemProfile\\Tasks\\Games → Priority=6, Scheduling Category=High, SFIO Priority=High. Needs admin + restart. Deactivating restores Priority=2, Medium, Normal.",
            badge: "advanced",
            needs_admin: true,
            needs_restart: true,
            keys: vec!["HKLM\\SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Multimedia\\SystemProfile\\Tasks\\Games"],
            impact: 3,
            recommended: false,
            added: 1,
        },
        TweakDef {
            id: "nagle_off",
            category: "network",
            title: "Disable Nagle's algorithm",
            description: "Sends small packets immediately instead of batching — can shave ping in some games.",
            detail: "Sets TcpAckFrequency=1 and TCPNoDelay=1 on every network interface (HKLM\\SYSTEM\\…\\Tcpip\\Parameters\\Interfaces). Effect varies by game; most noticeable in older titles. Needs admin + restart.",
            badge: "advanced",
            needs_admin: true,
            needs_restart: true,
            keys: vec!["HKLM\\SYSTEM\\CurrentControlSet\\Services\\Tcpip\\Parameters\\Interfaces"],
            impact: 2,
            recommended: false,
            added: 1,
        },
        TweakDef {
            id: "animations_off",
            category: "qol",
            title: "Reduce window animations",
            description: "Disables minimise/restore animations and shortens menu delays.",
            detail: "Sets HKCU\\Control Panel\\Desktop\\WindowMetrics → MinAnimate=0 and HKCU\\Control Panel\\Desktop → MenuShowDelay=0. Makes the desktop feel snappier and frees a little GPU time. Applies at next sign-in.",
            badge: "safe",
            needs_admin: false,
            needs_restart: true,
            keys: vec!["HKCU\\Control Panel\\Desktop\\WindowMetrics", "HKCU\\Control Panel\\Desktop"],
            impact: 2,
            recommended: true,
            added: 1,
        },
        TweakDef {
            id: "startup_delay_off",
            category: "qol",
            title: "Remove startup app delay",
            description: "Removes Windows' staged delay when launching startup apps after sign-in.",
            detail: "Sets HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Serialize → StartupDelayInMSec=0. Your startup apps launch immediately instead of one-by-one. Applies on next boot.",
            badge: "safe",
            needs_admin: false,
            needs_restart: false,
            keys: vec!["HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Serialize"],
            impact: 3,
            recommended: true,
            added: 1,
        },
        TweakDef {
            id: "background_apps_off",
            category: "qol",
            title: "Disable background apps",
            description: "Stops store apps from running in the background when you're not using them.",
            detail: "Sets HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\BackgroundAccessApplications → GlobalUserDisabled=1. Fewer background processes means more CPU and RAM for games. Applies at next sign-in.",
            badge: "safe",
            needs_admin: false,
            needs_restart: true,
            keys: vec!["HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\BackgroundAccessApplications"],
            impact: 3,
            recommended: true,
            added: 1,
        },
        TweakDef {
            id: "advertising_id_off",
            category: "privacy",
            title: "Disable advertising ID",
            description: "Stops Windows from generating an ad-tracking ID for apps.",
            detail: "Sets HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\AdvertisingInfo → Enabled=0. No performance impact — just less tracking. Instant, no restart.",
            badge: "safe",
            needs_admin: false,
            needs_restart: false,
            keys: vec!["HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\AdvertisingInfo"],
            impact: 1,
            recommended: false,
            added: 1,
        },
        TweakDef {
            id: "input_personalization_off",
            category: "privacy",
            title: "Disable typing personalisation",
            description: "Stops Windows collecting your typing and inking history in the background.",
            detail: "Sets HKCU\\InputPersonalization → RestrictImplicitTextCollection=1 and RestrictImplicitInkCollection=1. Slightly less background chatter. Instant, no restart.",
            badge: "safe",
            needs_admin: false,
            needs_restart: false,
            keys: vec!["HKCU\\InputPersonalization"],
            impact: 1,
            recommended: false,
            added: 1,
        },
        TweakDef {
            id: "tailored_experiences_off",
            category: "privacy",
            title: "Disable tailored experiences",
            description: "Stops Windows using diagnostic data to personalise tips and ads.",
            detail: "Sets HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Privacy → TailoredExperiencesWithDiagnosticDataEnabled=0. Instant, no restart.",
            badge: "safe",
            needs_admin: false,
            needs_restart: false,
            keys: vec!["HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Privacy"],
            impact: 1,
            recommended: false,
            added: 1,
        },
        TweakDef {
            id: "diagnostic_data_off",
            category: "privacy",
            title: "Diagnostic data to minimum",
            description: "Sets the diagnostic data policy to the lowest level Windows allows.",
            detail: "Sets HKLM\\SOFTWARE\\Policies\\Microsoft\\Windows\\DataCollection → AllowTelemetry=0 (policy). Needs administrator approval (UAC). Deactivating removes the policy.",
            badge: "advanced",
            needs_admin: true,
            needs_restart: false,
            keys: vec!["HKLM\\SOFTWARE\\Policies\\Microsoft\\Windows\\DataCollection"],
            impact: 1,
            recommended: false,
            added: 1,
        },
        TweakDef {
            id: "ultimate_performance",
            category: "fps",
            title: "Ultimate Performance power plan",
            description: "Windows' hidden maximum-performance scheme — CPU stays ready, no idle downclocking mid-game.",
            detail: "Activates the Ultimate Performance scheme (e9a42b02-…) via powercfg, duplicating it into existence first if Windows hides it. Your previous plan is snapshotted and Reset restores it exactly. Uses more power — best on desktop/plugged in.",
            badge: "advanced",
            needs_admin: false,
            needs_restart: false,
            keys: vec!["powercfg /setactive (Ultimate Performance)"],
            impact: 5,
            recommended: true,
            added: 2,
        },
        TweakDef {
            id: "core_parking_off",
            category: "fps",
            title: "Disable CPU core parking",
            description: "Keeps all cores awake so threads never wait for a parked core to wake.",
            detail: "Sets the current power plan's minimum unparked cores (CPMINCORES) to 100% on AC and battery via powercfg. Original values are snapshotted for Reset. Uses more power at idle.",
            badge: "advanced",
            needs_admin: false,
            needs_restart: false,
            keys: vec!["powercfg CPMINCORES=100"],
            impact: 4,
            recommended: false,
            added: 2,
        },
        TweakDef {
            id: "fso_global_off",
            category: "fps",
            title: "Fullscreen optimizations off (global)",
            description: "Disables the borderless-fullscreen wrapper for every game — lower input latency.",
            detail: "Sets HKCU\\System\\GameConfigStore → GameDVR_FSEBehaviorMode=2 and GameDVR_HonorUserFSEBehaviorMode=1. Applies to games launched after the change.",
            badge: "safe",
            needs_admin: false,
            needs_restart: false,
            keys: vec!["HKCU\\System\\GameConfigStore"],
            impact: 4,
            recommended: true,
            added: 2,
        },
        TweakDef {
            id: "win32_priority",
            category: "fps",
            title: "Foreground app priority",
            description: "Gives the app in front (your game) a bigger share of CPU time slices.",
            detail: "Sets HKLM\\SYSTEM\\CurrentControlSet\\Control\\PriorityControl → Win32PrioritySeparation=38 (0x26: short, variable quanta with maximum foreground boost). Needs admin; restart recommended.",
            badge: "advanced",
            needs_admin: true,
            needs_restart: true,
            keys: vec!["HKLM\\SYSTEM\\CurrentControlSet\\Control\\PriorityControl"],
            impact: 4,
            recommended: false,
            added: 2,
        },
        TweakDef {
            id: "visual_effects_performance",
            category: "qol",
            title: "Visual effects: performance mode",
            description: "Turns off shadows, fading and taskbar animation so the desktop feels instant.",
            detail: "Sets VisualFXSetting=2 (adjust for best performance) plus TaskbarAnimations=0 and DragFullWindows=0. Text stays smooth; only decorative effects go. Applies at next sign-in.",
            badge: "safe",
            needs_admin: false,
            needs_restart: true,
            keys: vec!["HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\VisualEffects"],
            impact: 3,
            recommended: true,
            added: 2,
        },
        TweakDef {
            id: "transparency_off",
            category: "qol",
            title: "Disable transparency effects",
            description: "Stops the acrylic blur behind windows and taskbar — frees GPU time.",
            detail: "Sets HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize → EnableTransparency=0. Instant on most systems.",
            badge: "safe",
            needs_admin: false,
            needs_restart: false,
            keys: vec!["HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"],
            impact: 2,
            recommended: false,
            added: 2,
        },
        TweakDef {
            id: "gamebar_panel_off",
            category: "fps",
            title: "Game Bar startup panel off",
            description: "Stops the Game Bar panel popping up when a game launches.",
            detail: "Sets HKCU\\Software\\Microsoft\\GameBar → ShowStartupPanel=0. Win+G still works when you ask for it.",
            badge: "safe",
            needs_admin: false,
            needs_restart: false,
            keys: vec!["HKCU\\Software\\Microsoft\\GameBar"],
            impact: 2,
            recommended: false,
            added: 2,
        },
        TweakDef {
            id: "usb_selective_suspend_off",
            category: "network",
            title: "USB selective suspend off",
            description: "Stops Windows powering down USB devices — no mouse/keyboard/controller dropouts.",
            detail: "Sets the current power plan's USB selective suspend to Disabled on AC and battery via powercfg. Original values are snapshotted for Reset.",
            badge: "advanced",
            needs_admin: false,
            needs_restart: false,
            keys: vec!["powercfg USB selective suspend=0"],
            impact: 2,
            recommended: false,
            added: 2,
        },
        TweakDef {
            id: "pcie_link_state_off",
            category: "fps",
            title: "PCIe link state power off",
            description: "Keeps the GPU's PCIe link at full speed instead of power-saving states.",
            detail: "Sets the current power plan's PCI Express Link State Power Management to Off on AC and battery via powercfg. Original values are snapshotted for Reset.",
            badge: "advanced",
            needs_admin: false,
            needs_restart: false,
            keys: vec!["powercfg PCIe ASPM=0"],
            impact: 2,
            recommended: false,
            added: 2,
        },
        TweakDef {
            id: "delivery_optimization_off",
            category: "network",
            title: "Delivery Optimization sharing off",
            description: "Stops your PC uploading Windows Update files to other PCs in the background.",
            detail: "Sets HKLM\\SOFTWARE\\Policies\\Microsoft\\Windows\\DeliveryOptimization → DODownloadMode=0 (HTTP only, no peer sharing). Your own updates still download normally. Needs admin.",
            badge: "advanced",
            needs_admin: true,
            needs_restart: false,
            keys: vec!["HKLM\\SOFTWARE\\Policies\\Microsoft\\Windows\\DeliveryOptimization"],
            impact: 2,
            recommended: false,
            added: 2,
        },
        TweakDef {
            id: "sysmain_off",
            category: "qol",
            title: "SysMain (Superfetch) off",
            description: "Stops background preloading that causes disk/CPU spikes — best with an SSD.",
            detail: "Sets the SysMain service start type to Disabled (HKLM\\SYSTEM\\CurrentControlSet\\Services\\SysMain → Start=4). On SSD systems prefetching mostly wastes cycles. Needs admin + restart. On a spinning hard drive, leave this off.",
            badge: "advanced",
            needs_admin: true,
            needs_restart: true,
            keys: vec!["HKLM\\SYSTEM\\CurrentControlSet\\Services\\SysMain"],
            impact: 3,
            recommended: false,
            added: 2,
        },
        TweakDef {
            id: "search_indexing_off",
            category: "qol",
            title: "Windows Search indexing off",
            description: "Stops the indexer crawling your drive in the background during games.",
            detail: "Sets the Windows Search service start type to Disabled (HKLM\\SYSTEM\\CurrentControlSet\\Services\\WSearch → Start=4). File search still works, just slower. Needs admin + restart.",
            badge: "advanced",
            needs_admin: true,
            needs_restart: true,
            keys: vec!["HKLM\\SYSTEM\\CurrentControlSet\\Services\\WSearch"],
            impact: 3,
            recommended: false,
            added: 2,
        },
        TweakDef {
            id: "activity_history_off",
            category: "privacy",
            title: "Activity history off",
            description: "Stops Windows recording and uploading your app/file activity timeline.",
            detail: "Sets HKLM\\SOFTWARE\\Policies\\Microsoft\\Windows\\System → EnableActivityFeed=0, PublishUserActivities=0, UploadUserActivities=0. Needs admin.",
            badge: "advanced",
            needs_admin: true,
            needs_restart: false,
            keys: vec!["HKLM\\SOFTWARE\\Policies\\Microsoft\\Windows\\System"],
            impact: 1,
            recommended: false,
            added: 2,
        },
        TweakDef {
            id: "taskbar_end_task",
            category: "qol",
            title: "End task from taskbar",
            description: "Right-click a taskbar icon to kill a frozen app instantly, no Task Manager trip.",
            detail: "Sets HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced\\TaskbarDeveloperSettings → TaskbarEndTask=1 (Windows 11).",
            badge: "safe",
            needs_admin: false,
            needs_restart: false,
            keys: vec!["HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced\\TaskbarDeveloperSettings"],
            impact: 1,
            recommended: false,
            added: 2,
        },
        TweakDef {
            id: "show_file_extensions",
            category: "qol",
            title: "Show file extensions",
            description: "Always show .exe/.zip/.pdf in Explorer — safer and clearer.",
            detail: "Sets HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced → HideFileExt=0.",
            badge: "safe",
            needs_admin: false,
            needs_restart: false,
            keys: vec!["HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced"],
            impact: 1,
            recommended: false,
            added: 2,
        },
        TweakDef {
            id: "classic_context_menu",
            category: "qol",
            title: "Classic right-click menu",
            description: "Full Windows 10-style context menu in Explorer, no extra 'Show more options' click.",
            detail: "Creates HKCU\\Software\\Classes\\CLSID\\{86ca1aa0-34aa-4e8b-a509-50c905bae2a2}\\InprocServer32 with an empty default value (Windows 11). Explorer restart or sign-in to apply; Reset removes it.",
            badge: "safe",
            needs_admin: false,
            needs_restart: true,
            keys: vec!["HKCU\\Software\\Classes\\CLSID\\{86ca1aa0-34aa-4e8b-a509-50c905bae2a2}"],
            impact: 1,
            recommended: false,
            added: 2,
        },

    ]
}

#[tauri::command]
pub fn get_tweak_catalog() -> Vec<TweakDef> {
    catalog()
}

pub fn all_tweak_states() -> Vec<TweakState> {
    catalog()
        .iter()
        .map(|d| TweakState {
            id: d.id.to_string(),
            active: tweak_active(d.id),
            error: None,
        })
        .collect()
}

#[tauri::command]
pub async fn get_tweak_states() -> Result<Vec<TweakState>, String> {
    tauri::async_runtime::spawn_blocking(all_tweak_states)
        .await
        .map_err(|e| e.to_string())
}

// ------------------------------------------------------------
// Registry value specs — the single source of truth for what each
// tweak writes. Apply, revert, and the Optimize snapshot/reset all
// read from here, so they can never disagree.
// ------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", content = "value", rename_all = "lowercase")]
pub enum RegVal {
    Dword(u32),
    Str(String),
}

pub struct ValueSpec {
    /// "HKCU" or "HKLM".
    pub hive: &'static str,
    pub path: &'static str,
    pub name: String,
    /// Value when the tweak is ON. None = delete the value.
    pub on: Option<RegVal>,
    /// Value when the tweak is OFF. None = delete (Windows default).
    pub off: Option<RegVal>,
}

fn spec(
    hive: &'static str,
    path: &'static str,
    name: &str,
    on: Option<RegVal>,
    off: Option<RegVal>,
) -> ValueSpec {
    ValueSpec {
        hive,
        path,
        name: name.to_string(),
        on,
        off,
    }
}

fn dw(v: u32) -> Option<RegVal> {
    Some(RegVal::Dword(v))
}
fn st(v: &str) -> Option<RegVal> {
    Some(RegVal::Str(v.to_string()))
}

const GAMEBAR: &str = r"Software\Microsoft\GameBar";
const GAMECONFIG: &str = r"System\GameConfigStore";
const GAMEDVR: &str = r"Software\Microsoft\Windows\CurrentVersion\GameDVR";
const MOUSE: &str = r"Control Panel\Mouse";
const GRAPHICS: &str = r"SYSTEM\CurrentControlSet\Control\GraphicsDrivers";
const SYSPROFILE: &str =
    r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Multimedia\SystemProfile";
const GAMES_TASK: &str =
    r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Multimedia\SystemProfile\Tasks\Games";
const TCP_INTERFACES: &str = r"SYSTEM\CurrentControlSet\Services\Tcpip\Parameters\Interfaces";

/// Every registry value a tweak touches. `power_plan_high` has no specs —
/// it is a powercfg scheme switch, snapshotted separately.
pub fn tweak_specs(id: &str) -> Vec<ValueSpec> {
    match id {
        "windows_game_mode" => vec![
            spec("HKCU", GAMEBAR, "AutoGameModeEnabled", dw(1), dw(0)),
            spec("HKCU", GAMEBAR, "AllowAutoGameMode", dw(1), None),
        ],
        "game_dvr_off" => vec![
            spec("HKCU", GAMECONFIG, "GameDVR_Enabled", dw(0), dw(1)),
            spec("HKCU", GAMEDVR, "AppCaptureEnabled", dw(0), None),
        ],
        "power_plan_high" => vec![],
        "mouse_precision_off" => vec![
            spec("HKCU", MOUSE, "MouseSpeed", st("0"), st("1")),
            spec("HKCU", MOUSE, "MouseThreshold1", st("0"), st("6")),
            spec("HKCU", MOUSE, "MouseThreshold2", st("0"), st("6")),
        ],
        "gpu_scheduling" => vec![spec("HKLM", GRAPHICS, "HwSchMode", dw(2), None)],
        "network_throttling" => vec![spec(
            "HKLM",
            SYSPROFILE,
            "NetworkThrottlingIndex",
            dw(0xffff_ffff),
            None,
        )],
        "system_responsiveness" => vec![spec(
            "HKLM",
            SYSPROFILE,
            "SystemResponsiveness",
            dw(10),
            None,
        )],
        "games_priority" => vec![
            spec("HKLM", GAMES_TASK, "Priority", dw(6), dw(2)),
            spec("HKLM", GAMES_TASK, "GPU Priority", dw(8), None),
            spec("HKLM", GAMES_TASK, "Scheduling Category", st("High"), st("Medium")),
            spec("HKLM", GAMES_TASK, "SFIO Priority", st("High"), st("Normal")),
        ],
        "nagle_off" => nagle_specs(),
        "animations_off" => vec![
            spec(
                "HKCU",
                r"Control Panel\Desktop\WindowMetrics",
                "MinAnimate",
                st("0"),
                st("1"),
            ),
            spec("HKCU", r"Control Panel\Desktop", "MenuShowDelay", st("0"), st("400")),
        ],
        "startup_delay_off" => vec![spec(
            "HKCU",
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\Serialize",
            "StartupDelayInMSec",
            dw(0),
            None,
        )],
        "background_apps_off" => vec![spec(
            "HKCU",
            r"Software\Microsoft\Windows\CurrentVersion\BackgroundAccessApplications",
            "GlobalUserDisabled",
            dw(1),
            None,
        )],
        "advertising_id_off" => vec![spec(
            "HKCU",
            r"Software\Microsoft\Windows\CurrentVersion\AdvertisingInfo",
            "Enabled",
            dw(0),
            None,
        )],
        "input_personalization_off" => vec![
            spec("HKCU", "InputPersonalization", "RestrictImplicitTextCollection", dw(1), None),
            spec("HKCU", "InputPersonalization", "RestrictImplicitInkCollection", dw(1), None),
        ],
        "tailored_experiences_off" => vec![spec(
            "HKCU",
            r"Software\Microsoft\Windows\CurrentVersion\Privacy",
            "TailoredExperiencesWithDiagnosticDataEnabled",
            dw(0),
            None,
        )],
        "diagnostic_data_off" => vec![spec(
            "HKLM",
            r"SOFTWARE\Policies\Microsoft\Windows\DataCollection",
            "AllowTelemetry",
            dw(0),
            None,
        )],
        // Power-plan / powercfg-value tweaks: no registry specs, they are
        // applied and snapshotted through powercfg (see below).
        "ultimate_performance" | "core_parking_off" | "usb_selective_suspend_off"
        | "pcie_link_state_off" => vec![],
        "fso_global_off" => vec![
            spec("HKCU", GAMECONFIG, "GameDVR_FSEBehaviorMode", dw(2), None),
            spec("HKCU", GAMECONFIG, "GameDVR_HonorUserFSEBehaviorMode", dw(1), None),
        ],
        "win32_priority" => vec![spec(
            "HKLM",
            r"SYSTEM\CurrentControlSet\Control\PriorityControl",
            "Win32PrioritySeparation",
            dw(38),
            dw(2),
        )],
        "visual_effects_performance" => vec![
            spec(
                "HKCU",
                r"Software\Microsoft\Windows\CurrentVersion\Explorer\VisualEffects",
                "VisualFXSetting",
                dw(2),
                None,
            ),
            spec(
                "HKCU",
                r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced",
                "TaskbarAnimations",
                dw(0),
                dw(1),
            ),
            spec("HKCU", r"Control Panel\Desktop", "DragFullWindows", st("0"), st("1")),
        ],
        "transparency_off" => vec![spec(
            "HKCU",
            r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
            "EnableTransparency",
            dw(0),
            dw(1),
        )],
        "gamebar_panel_off" => vec![spec("HKCU", GAMEBAR, "ShowStartupPanel", dw(0), dw(1))],
        "delivery_optimization_off" => vec![spec(
            "HKLM",
            r"SOFTWARE\Policies\Microsoft\Windows\DeliveryOptimization",
            "DODownloadMode",
            dw(0),
            None,
        )],
        "sysmain_off" => vec![spec(
            "HKLM",
            r"SYSTEM\CurrentControlSet\Services\SysMain",
            "Start",
            dw(4),
            dw(2),
        )],
        "search_indexing_off" => vec![spec(
            "HKLM",
            r"SYSTEM\CurrentControlSet\Services\WSearch",
            "Start",
            dw(4),
            dw(2),
        )],
        "activity_history_off" => vec![
            spec("HKLM", r"SOFTWARE\Policies\Microsoft\Windows\System", "EnableActivityFeed", dw(0), None),
            spec("HKLM", r"SOFTWARE\Policies\Microsoft\Windows\System", "PublishUserActivities", dw(0), None),
            spec("HKLM", r"SOFTWARE\Policies\Microsoft\Windows\System", "UploadUserActivities", dw(0), None),
        ],
        "taskbar_end_task" => vec![spec(
            "HKCU",
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced\TaskbarDeveloperSettings",
            "TaskbarEndTask",
            dw(1),
            None,
        )],
        "show_file_extensions" => vec![spec(
            "HKCU",
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced",
            "HideFileExt",
            dw(0),
            dw(1),
        )],
        "classic_context_menu" => vec![spec(
            "HKCU",
            r"Software\Classes\CLSID\{86ca1aa0-34aa-4e8b-a509-50c905bae2a2}\InprocServer32",
            "",
            st(""),
            None,
        )],
        _ => vec![],
    }
}

#[cfg(windows)]
fn nagle_specs() -> Vec<ValueSpec> {
    // One pair of values per network interface. Paths are owned Strings in
    // the snapshot; specs leak the path to &'static via a small cache so
    // the spec type stays simple. Interface GUIDs are stable per machine.
    use std::sync::OnceLock;
    static PATHS: OnceLock<Vec<&'static str>> = OnceLock::new();
    let paths = PATHS.get_or_init(|| {
        let mut out = Vec::new();
        if let Ok(interfaces) = RegKey::predef(HKEY_LOCAL_MACHINE)
            .open_subkey_with_flags(TCP_INTERFACES, KEY_READ)
        {
            for sub in interfaces.enum_keys().flatten() {
                let full = format!(r"{}\{}", TCP_INTERFACES, sub);
                out.push(Box::leak(full.into_boxed_str()) as &'static str);
            }
        }
        out
    });
    let mut specs = Vec::new();
    for path in paths.iter() {
        specs.push(spec("HKLM", path, "TcpAckFrequency", dw(1), None));
        specs.push(spec("HKLM", path, "TCPNoDelay", dw(1), None));
    }
    specs
}

#[cfg(not(windows))]
fn nagle_specs() -> Vec<ValueSpec> {
    vec![]
}

// ------------------------------------------------------------
// Registry read/write (generic, used by apply + snapshot/reset)
// ------------------------------------------------------------

#[cfg(windows)]
pub fn read_reg_value(hive: &str, path: &str, name: &str) -> Option<RegVal> {
    let root = if hive == "HKLM" {
        HKEY_LOCAL_MACHINE
    } else {
        HKEY_CURRENT_USER
    };
    let key = RegKey::predef(root)
        .open_subkey_with_flags(path, KEY_READ)
        .ok()?;
    if let Ok(v) = key.get_value::<u32, _>(name) {
        return Some(RegVal::Dword(v));
    }
    if let Ok(v) = key.get_value::<String, _>(name) {
        return Some(RegVal::Str(v));
    }
    None
}

#[cfg(not(windows))]
pub fn read_reg_value(_hive: &str, _path: &str, _name: &str) -> Option<RegVal> {
    None
}

/// Write (or delete, when `value` is None) an HKCU value directly.
#[cfg(windows)]
pub fn write_hkcu_value(path: &str, name: &str, value: &Option<RegVal>) -> Result<(), String> {
    let hk = RegKey::predef(HKEY_CURRENT_USER);
    let (key, _) = hk
        .create_subkey_with_flags(path, KEY_SET_VALUE)
        .map_err(|e| e.to_string())?;
    match value {
        Some(RegVal::Dword(v)) => key.set_value(name, v).map_err(|e| e.to_string()),
        Some(RegVal::Str(v)) => key.set_value(name, v).map_err(|e| e.to_string()),
        None => {
            let _ = key.delete_value(name);
            Ok(())
        }
    }
}

#[cfg(windows)]
fn run_powercfg(args: &str) -> Result<String, String> {
    use std::os::windows::process::CommandExt;
    let mut cmd = crate::tools::hidden_command("powercfg.exe");
    cmd.raw_arg(args);
    // Bounded: a hung powercfg must not hang Scan PC / tweak states.
    let (ok, out) =
        crate::tools::run_with_timeout(cmd, std::time::Duration::from_secs(10))?;
    if !ok {
        return Err(if out.is_empty() {
            "powercfg failed".to_string()
        } else {
            out
        });
    }
    Ok(out)
}

pub const HIGH_PERF_GUID: &str = "8c5e7fda-e8bf-4a96-9a85-a6e23a8c635c";
pub const ULTIMATE_GUID: &str = "e9a42b02-d5df-448d-aa00-03f14749eb61";

/// Power-scheme tweaks (snapshotted via the active scheme GUID).
pub fn is_power_scheme_tweak(id: &str) -> bool {
    matches!(id, "power_plan_high" | "ultimate_performance")
}

/// powercfg value tweaks: (subgroup GUID, setting GUID, on, off).
pub fn power_value_spec(id: &str) -> Option<(&'static str, &'static str, u32, u32)> {
    match id {
        // SUB_PROCESSOR / CPMINCORES: minimum unparked cores %.
        "core_parking_off" => Some((
            "54533251-82be-4824-96c1-47b60b740e00",
            "ea062031-0e34-4ff1-9b6d-eb1059334028",
            100,
            10,
        )),
        // SUB_USB / selective suspend: 0 = disabled.
        "usb_selective_suspend_off" => Some((
            "2a737441-1930-4402-8d77-b2bebba308a3",
            "48e6b7a6-50f5-4782-a5d4-53bb8f07e226",
            0,
            1,
        )),
        // SUB_PCIEXPRESS / ASPM: 0 = off, 1 = moderate, 2 = maximum.
        "pcie_link_state_off" => Some((
            "501a4d13-42af-4429-9fd1-a8218c268e20",
            "ee12f906-d277-404b-b6da-e5fa1a576df5",
            0,
            1,
        )),
        _ => None,
    }
}

/// Parse `powercfg /query` output for the current AC/DC indexes.
/// English labels first; falls back to the first two hex indexes in
/// order (AC then DC) so localized Windows still parses.
pub fn parse_power_query(out: &str) -> (Option<u32>, Option<u32>) {
    let mut ac = None;
    let mut dc = None;
    let mut hexes: Vec<u32> = Vec::new();
    for line in out.lines() {
        let Some(pos) = line.find("0x") else { continue };
        let hex: String = line[pos + 2..]
            .chars()
            .take_while(|c| c.is_ascii_hexdigit())
            .collect();
        let Ok(v) = u32::from_str_radix(&hex, 16) else {
            continue;
        };
        hexes.push(v);
        let upper = line.to_uppercase();
        if upper.contains(" AC ") || upper.contains("AC POWER") {
            ac = Some(v);
        } else if upper.contains(" DC ") || upper.contains("DC POWER") {
            dc = Some(v);
        }
    }
    if ac.is_none() {
        ac = hexes.first().copied();
    }
    if dc.is_none() {
        dc = hexes.get(1).copied();
    }
    (ac, dc)
}

#[cfg(windows)]
pub fn read_power_value(id: &str) -> (Option<u32>, Option<u32>) {
    let Some((sub, setting, _, _)) = power_value_spec(id) else {
        return (None, None);
    };
    match run_powercfg(&format!("/query SCHEME_CURRENT {sub} {setting}")) {
        Ok(out) => parse_power_query(&out),
        Err(_) => (None, None),
    }
}

#[cfg(not(windows))]
pub fn read_power_value(_id: &str) -> (Option<u32>, Option<u32>) {
    (None, None)
}

#[cfg(windows)]
pub fn set_power_value(id: &str, ac: u32, dc: u32) -> Result<(), String> {
    let Some((sub, setting, _, _)) = power_value_spec(id) else {
        return Err(format!("Unknown power tweak: {id}"));
    };
    run_powercfg(&format!("/setacvalueindex SCHEME_CURRENT {sub} {setting} {ac}"))?;
    run_powercfg(&format!("/setdcvalueindex SCHEME_CURRENT {sub} {setting} {dc}"))?;
    run_powercfg("/setactive SCHEME_CURRENT")?;
    Ok(())
}

#[cfg(not(windows))]
pub fn set_power_value(_id: &str, _ac: u32, _dc: u32) -> Result<(), String> {
    Err("Power settings are Windows-only".to_string())
}
pub const BALANCED_GUID: &str = "381b4222-f694-41f0-9685-ff5bb260df2e";

#[cfg(windows)]
pub fn current_power_scheme_guid() -> Option<String> {
    let out = run_powercfg("/getactivescheme").ok()?;
    // "Power Scheme GUID: xxxxxxxx-xxxx-...  (Balanced)"
    out.split_whitespace()
        .find(|w| w.len() == 36 && w.matches('-').count() == 4)
        .map(|w| w.to_lowercase())
}

#[cfg(not(windows))]
pub fn current_power_scheme_guid() -> Option<String> {
    None
}

#[cfg(windows)]
pub fn set_power_scheme(guid: &str) -> Result<(), String> {
    match run_powercfg(&format!("/setactive {}", guid)) {
        Ok(_) => Ok(()),
        Err(first) => {
            // The High Performance scheme is hidden on some installs:
            // duplicate it into existence, then activate.
            if guid.eq_ignore_ascii_case(HIGH_PERF_GUID)
                || guid.eq_ignore_ascii_case(ULTIMATE_GUID)
            {
                let _ = run_powercfg(&format!("/duplicatescheme {}", guid));
                run_powercfg(&format!("/setactive {}", guid)).map(|_| ()).map_err(|_| {
                    format!("Windows refused that power plan ({})", first)
                })
            } else {
                Err(first)
            }
        }
    }
}

#[cfg(not(windows))]
pub fn set_power_scheme(_guid: &str) -> Result<(), String> {
    Err("Power plans are Windows-only".to_string())
}

// ------------------------------------------------------------
// Elevated (UAC) application via reg import of a .reg file
// ------------------------------------------------------------

#[cfg(windows)]
#[derive(Default)]
pub struct RegScript {
    lines: Vec<String>,
}

#[cfg(windows)]
fn reg_section(hive: &str, path: &str) -> String {
    let hive = if hive == "HKLM" {
        "HKEY_LOCAL_MACHINE"
    } else {
        "HKEY_CURRENT_USER"
    };
    format!("[{}\\{}]", hive, path)
}

#[cfg(windows)]
impl RegScript {
    pub fn add_value(&mut self, hive: &str, path: &str, name: &str, value: &Option<RegVal>) {
        let rendered = match value {
            Some(RegVal::Dword(v)) => format!("dword:{:08x}", v),
            Some(RegVal::Str(v)) => format!("\"{}\"", v.replace('\\', "\\\\").replace('"', "\\\"")),
            None => "-".to_string(),
        };
        self.lines.push(format!(
            "{}\n\"{}\"={}",
            reg_section(hive, path),
            name,
            rendered
        ));
    }
    pub fn is_empty(&self) -> bool {
        self.lines.is_empty()
    }
}

#[cfg(windows)]
pub fn import_elevated(script: &RegScript) -> Result<(), String> {
    use std::io::Write;

    let content = format!(
        "Windows Registry Editor Version 5.00\n\n{}",
        script.lines.join("\n\n")
    );
    // Unique, unpredictable-enough name + create_new: a predictable temp
    // path is a symlink/race target for an elevated reg import.
    let nonce = crate::runtime::fnv1a(
        format!(
            "{}-{:?}",
            std::process::id(),
            std::time::SystemTime::now()
        )
        .as_bytes(),
    );
    let path = std::env::temp_dir().join(format!("optimakerpro-tweaks-{:x}.reg", nonce));

    {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| e.to_string())?;
        f.write_all(&[0xFF, 0xFE]).map_err(|e| e.to_string())?; // UTF-16 LE BOM — required by reg import
        for unit in content.encode_utf16() {
            f.write_all(&unit.to_le_bytes()).map_err(|e| e.to_string())?;
        }
    }

    let ps_command = format!(
        "Start-Process reg -ArgumentList 'import \"{}\"' -Verb RunAs -Wait",
        path.display().to_string().replace('\'', "''")
    );
    let mut cmd = crate::tools::hidden_command("powershell");
    cmd.args(["-NoProfile", "-WindowStyle", "Hidden", "-Command", &ps_command]);
    // The user may take a while on the UAC prompt, but not forever.
    let result = crate::tools::run_with_timeout(cmd, std::time::Duration::from_secs(180));
    let _ = std::fs::remove_file(&path);
    match result {
        Ok((true, _)) => Ok(()),
        Ok((false, _)) => Err(
            "Windows declined the elevation request (UAC was cancelled or denied)".to_string(),
        ),
        Err(e) => Err(e),
    }
}

// ------------------------------------------------------------
// Per-tweak apply / revert / status
// ------------------------------------------------------------

#[cfg(windows)]
fn apply_one(id: &str, enable: bool, script: &mut RegScript) -> Result<(), String> {
    if id == "power_plan_high" {
        return set_power_scheme(if enable { HIGH_PERF_GUID } else { BALANCED_GUID });
    }
    if id == "ultimate_performance" {
        return set_power_scheme(if enable { ULTIMATE_GUID } else { BALANCED_GUID });
    }
    if let Some((_, _, on, off)) = power_value_spec(id) {
        let v = if enable { on } else { off };
        return set_power_value(id, v, v);
    }
    let specs = tweak_specs(id);
    if specs.is_empty() {
        return Err(format!("Unknown tweak: {}", id));
    }
    for s in &specs {
        let value = if enable { &s.on } else { &s.off };
        if s.hive == "HKLM" {
            script.add_value(s.hive, s.path, &s.name, value);
        } else {
            write_hkcu_value(s.path, &s.name, value)?;
        }
    }
    Ok(())
}

#[cfg(windows)]
pub(crate) fn tweak_active(id: &str) -> bool {
    // Truth from readback, never from a saved flag: a toggle shows On
    // only when every value it writes is really there. Fresh install =
    // values absent = every toggle Off, exactly as the user asked.
    if id == "power_plan_high" {
        return current_power_scheme_guid()
            .map(|g| g.eq_ignore_ascii_case(HIGH_PERF_GUID))
            .unwrap_or(false);
    }
    if id == "ultimate_performance" {
        return current_power_scheme_guid()
            .map(|g| g.eq_ignore_ascii_case(ULTIMATE_GUID))
            .unwrap_or(false);
    }
    if let Some((_, _, on, _)) = power_value_spec(id) {
        let (ac, _dc) = read_power_value(id);
        return ac == Some(on);
    }
    let specs = tweak_specs(id);
    if specs.is_empty() {
        return false;
    }
    specs
        .iter()
        .all(|sp| read_reg_value(sp.hive, sp.path, &sp.name) == sp.on)
}

#[cfg(not(windows))]
pub(crate) fn tweak_active(_id: &str) -> bool {
    false
}

/// Apply or revert a batch of tweaks. Admin tweaks go through ONE elevated
/// reg import (single UAC prompt); non-admin ones are written directly.
/// Runs on a background thread: UAC waits and verification must never
/// freeze the window.
#[tauri::command]
pub async fn set_tweaks(ids: Vec<String>, enabled: bool) -> Result<Vec<TweakState>, String> {
    tauri::async_runtime::spawn_blocking(move || set_tweaks_impl(ids, enabled))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(windows)]
pub(crate) fn set_tweaks_impl(ids: Vec<String>, enabled: bool) -> Result<Vec<TweakState>, String> {
    let defs = catalog();
    let mut script = RegScript::default();
    // Per-tweak failures are collected, never abort the batch: one
    // failing tweak (e.g. the power plan on a Modern Standby laptop)
    // used to make the whole Optimize press report total failure even
    // though the other tweaks had already been written.
    let mut errors: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut admin_ids: Vec<String> = Vec::new();

    // Power schemes last (Ultimate after High Performance) so when
    // both are ticked the stronger plan is the one left active.
    let mut ordered: Vec<String> = ids.to_vec();
    ordered.sort_by_key(|id| match id.as_str() {
        "power_plan_high" => 1,
        "ultimate_performance" => 2,
        _ => 0,
    });
    for id in &ordered {
        let Some(def) = defs.iter().find(|d| d.id == *id) else {
            errors.insert(id.clone(), format!("Unknown tweak: {id}"));
            continue;
        };
        let result = if def.needs_admin {
            admin_ids.push(id.clone());
            apply_one(id, enabled, &mut script)
        } else {
            let mut scratch = RegScript::default();
            apply_one(id, enabled, &mut scratch)
        };
        if let Err(e) = result {
            errors.insert(id.clone(), e);
        }
    }

    if !script.is_empty() {
        if let Err(e) = import_elevated(&script) {
            for id in &admin_ids {
                errors.entry(id.clone()).or_insert_with(|| e.clone());
            }
        }
    }

    // Verify by reading the values back. Direct writes are instant; the
    // elevated import can lag a beat, so re-check mismatches once after
    // a short pause instead of sleeping per tweak (which could stack
    // to many seconds and look like a hang).
    let mut states: Vec<TweakState> = ids
        .iter()
        .filter(|id| defs.iter().any(|d| d.id == *id))
        .map(|id| TweakState {
            id: id.clone(),
            active: tweak_active(id),
            error: errors.get(id).cloned(),
        })
        .collect();
    if states
        .iter()
        .any(|st| st.error.is_none() && st.active != enabled)
    {
        std::thread::sleep(std::time::Duration::from_millis(400));
        for st in states.iter_mut() {
            if st.error.is_none() && st.active != enabled {
                st.active = tweak_active(&st.id);
            }
        }
    }
    for st in states.iter_mut() {
        if st.error.is_none() && st.active != enabled {
            st.error = Some(
                "Windows didn't apply it \u{2014} UAC was declined or the value is managed by policy"
                    .to_string(),
            );
        }
    }
    // Unknown ids still get a reported state instead of vanishing.
    for id in &ids {
        if !defs.iter().any(|d| d.id == *id) {
            states.push(TweakState {
                id: id.clone(),
                active: false,
                error: errors.get(id).cloned(),
            });
        }
    }
    Ok(states)
}

#[cfg(not(windows))]
pub(crate) fn set_tweaks_impl(_ids: Vec<String>, _enabled: bool) -> Result<Vec<TweakState>, String> {
    Err("System tweaks are Windows-only".to_string())
}

/// Mode presets: balanced = conservative, performance = safe tweaks on
/// (advanced ones stay opt-in), custom = whatever the user toggled.
/// A preset only turns its own tweaks ON — it never silently turns off
/// optimizations the user enabled themselves.
#[tauri::command]
pub async fn set_game_mode(mode: String) -> Result<Vec<TweakState>, String> {
    tauri::async_runtime::spawn_blocking(move || set_game_mode_blocking(mode))
        .await
        .map_err(|e| e.to_string())?
}

fn set_game_mode_blocking(mode: String) -> Result<Vec<TweakState>, String> {
    let ids: Vec<String> = match mode.as_str() {
        "balanced" => vec!["windows_game_mode".into(), "game_dvr_off".into(), "fso_global_off".into()],
        "performance" => vec![
            "windows_game_mode".into(),
            "game_dvr_off".into(),
            "fso_global_off".into(),
            "ultimate_performance".into(),
            "startup_delay_off".into(),
            "background_apps_off".into(),
            "visual_effects_performance".into(),
        ],
        "custom" => Vec::new(),
        other => return Err(format!("Unknown mode: {}", other)),
    };
    set_game_mode_impl(ids)
}

#[cfg(windows)]
fn set_game_mode_impl(ids: Vec<String>) -> Result<Vec<TweakState>, String> {
    if !ids.is_empty() {
        let results = set_tweaks_impl(ids, true)?;
        // Surface the first hard failure, but always return full state so
        // the UI can sync every card, not just the preset's.
        if let Some(failed) = results.iter().find(|r| r.error.is_some()) {
            let mut states = all_tweak_states();
            for st in states.iter_mut() {
                if st.id == failed.id {
                    st.error = failed.error.clone();
                }
            }
            return Ok(states);
        }
    }
    Ok(all_tweak_states())
}

#[cfg(not(windows))]
fn set_game_mode_impl(_ids: Vec<String>) -> Result<Vec<TweakState>, String> {
    Err("Game Mode presets are Windows-only".to_string())
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_tweaks_serialize_snake_case_for_the_ui() {
        let t = GameTweaks {
            disable_cpu0: true,
            disable_ecores: false,
            disable_smt: true,
            fso_off: false,
        };
        let json = serde_json::to_string(&t).unwrap();
        assert!(json.contains("\"disable_cpu0\":true"), "{}", json);
        assert!(json.contains("\"disable_smt\":true"), "{}", json);
        assert!(!json.contains("disableCpu0"), "{}", json);
    }

    #[test]
    fn old_camel_case_games_file_still_loads() {
        let json = r#"{"manual":[{"id":"m1","name":"Game","exePath":"C:\\g.exe",
            "exeName":"g.exe","source":"Manual",
            "tweaks":{"disableCpu0":true,"disableEcores":false,"disableSmt":false,"fsoOff":true}}],
            "hidden":[],"tweaks":{"m1":{"disableCpu0":false,"disableEcores":true,
            "disableSmt":false,"fsoOff":false}}}"#;
        let file: GamesFile = serde_json::from_str(json).unwrap();
        assert_eq!(file.manual[0].exe_path, r"C:\g.exe");
        assert!(file.manual[0].tweaks.disable_cpu0);
        assert!(file.manual[0].tweaks.fso_off);
        assert!(file.tweaks["m1"].disable_ecores);
    }

    #[test]
    fn every_catalog_tweak_has_specs_or_is_power() {
        for def in catalog() {
            if is_power_scheme_tweak(def.id) || power_value_spec(def.id).is_some() {
                assert!(tweak_specs(def.id).is_empty(), "{}", def.id);
                continue;
            }
            assert!((1..=5).contains(&def.impact), "{}", def.id);
            #[cfg(not(windows))]
            if def.id == "nagle_off" {
                continue; // interface list only exists on Windows
            }
            let specs = tweak_specs(def.id);
            assert!(!specs.is_empty(), "{} has no value specs", def.id);
            for s in &specs {
                assert_ne!(s.on, s.off, "{} {} on==off", def.id, s.name);
                // Admin tweaks must write HKLM, safe ones HKCU — the UAC
                // batching depends on it.
                if def.needs_admin {
                    assert_eq!(s.hive, "HKLM", "{} {}", def.id, s.name);
                } else {
                    assert_eq!(s.hive, "HKCU", "{} {}", def.id, s.name);
                }
            }
        }
    }

    #[test]
    fn catalog_ids_unique_and_recommended_subset() {
        let cat = catalog();
        let mut ids: Vec<&str> = cat.iter().map(|d| d.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), cat.len(), "duplicate tweak ids");
        assert!(cat.len() >= 32, "premium catalog, got {}", cat.len());
        let rec: Vec<_> = cat.iter().filter(|d| d.recommended).collect();
        assert!(!rec.is_empty() && rec.len() < cat.len());
        assert!(cat.iter().any(|d| d.added == 2), "newest sort needs new tweaks");
    }

    #[test]
    fn power_query_parses_ac_dc_indexes() {
        let out = "Power Setting GUID: x\n  Current AC Power Setting Index: 0x00000064\n  Current DC Power Setting Index: 0x0000000a\n";
        assert_eq!(parse_power_query(out), (Some(100), Some(10)));
        // Localized labels: order fallback.
        let out2 = "Index: 0x00000000\nIndex: 0x00000001\n";
        assert_eq!(parse_power_query(out2), (Some(0), Some(1)));
        assert_eq!(parse_power_query("nothing"), (None, None));
    }

    #[test]
    fn find_main_exe_prefers_folder_named_exe_and_skips_helpers() {
        let root = std::env::temp_dir().join(format!(
            "optimakerpro-test-{}-game",
            std::process::id()
        ));
        let game_dir = root.join("Star Racer");
        std::fs::create_dir_all(&game_dir).unwrap();
        std::fs::write(game_dir.join("StarRacer.exe"), vec![0u8; 100]).unwrap();
        std::fs::write(game_dir.join("BigEngine.exe"), vec![0u8; 5000]).unwrap();
        std::fs::write(game_dir.join("UnityCrashHandler64.exe"), vec![0u8; 9000]).unwrap();
        std::fs::write(game_dir.join("setup.exe"), vec![0u8; 9000]).unwrap();
        let found = find_main_exe(&game_dir).unwrap();
        assert_eq!(found.file_name().unwrap(), "StarRacer.exe");
        let _ = std::fs::remove_dir_all(&root);
    }
}

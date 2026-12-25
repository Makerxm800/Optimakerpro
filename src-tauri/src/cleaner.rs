use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

/// A file must be at least this old before it is counted or deleted.
const MIN_AGE: Duration = Duration::from_secs(3600);
/// Recursion guard so a pathological folder tree can't hang a scan.
const MAX_DEPTH: usize = 32;
/// Hard bounds per category. A real PC can have hundreds of thousands of
/// cache files; without a bound (and a cancel button) Scan PC could spin
/// for many minutes looking broken. When a bound is hit the category is
/// reported as truncated — its size is a lower bound, never a fake total.
const MAX_VISITED_PER_CATEGORY: u64 = 400_000;
const MAX_CATEGORY_TIME: Duration = Duration::from_secs(45);

/// Set by the `cancel_scan` command; checked inside every walk so both
/// scanning and cleaning stop promptly and return partial, honest results.
static CANCEL: AtomicBool = AtomicBool::new(false);

pub fn request_cancel() {
    CANCEL.store(true, Ordering::Relaxed);
}
fn cancelled() -> bool {
    CANCEL.load(Ordering::Relaxed)
}

#[derive(Serialize, Clone, Default)]
pub struct CleanItem {
    pub id: String,
    pub label: String,
    pub description: String,
    /// Bytes that would actually be deleted (old enough, matching).
    pub size_bytes: u64,
    pub file_count: u64,
    /// Matching files left alone because they are younger than an hour.
    /// Surfaced so "found 0" never hides "found plenty, all too recent".
    pub recent_bytes: u64,
    pub recent_count: u64,
    /// Files/folders that could not be read (locked, no permission).
    pub unreadable: u64,
    /// True when a bound/cancel stopped this category early: size_bytes
    /// is a lower bound.
    pub truncated: bool,
    /// Per-category problem (folder missing/rejected, cancelled, ...).
    /// One bad category must never fail the whole scan.
    pub error: Option<String>,
}

#[derive(Serialize, Clone, Default)]
pub struct ScanResult {
    pub items: Vec<CleanItem>,
    pub cancelled: bool,
}

#[derive(Serialize, Clone, Default)]
pub struct CategoryCleanResult {
    pub id: String,
    pub freed_bytes: u64,
    pub removed_files: u64,
    pub skipped: u64,
    pub error: Option<String>,
}

#[derive(Serialize, Clone, Default)]
pub struct CleanResult {
    pub freed_bytes: u64,
    pub removed_files: u64,
    pub skipped: u64,
    pub cancelled: bool,
    pub categories: Vec<CategoryCleanResult>,
}

struct ItemDef {
    id: &'static str,
    label: &'static str,
    description: &'static str,
    paths: Vec<PathBuf>,
    /// Filename patterns (lowercase, `*` wildcards). Empty = every file.
    patterns: Vec<String>,
    /// Shared folders (e.g. /tmp): only files owned by the current user
    /// may be counted or removed.
    own_files_only: bool,
    /// Specific single files (e.g. C:\\Windows\\MEMORY.DMP).
    files: Vec<PathBuf>,
    /// Why this category cannot be scanned here (folder missing, unsafe
    /// root rejected, Windows-only). The category is still reported with
    /// this reason instead of silently vanishing from the results.
    unavailable: Option<String>,
    /// Recycle Bin is measured/emptied through the Shell API, not by
    /// walking a folder.
    recycle_bin: bool,
}

impl ItemDef {
    fn new(
        id: &'static str,
        label: &'static str,
        description: &'static str,
        paths: Vec<PathBuf>,
    ) -> Self {
        ItemDef {
            id,
            label,
            description,
            paths,
            patterns: vec![],
            own_files_only: false,
            files: vec![],
            unavailable: None,
            recycle_bin: false,
        }
    }

    fn unavailable(
        id: &'static str,
        label: &'static str,
        description: &'static str,
        reason: String,
    ) -> Self {
        let mut def = ItemDef::new(id, label, description, vec![]);
        def.unavailable = Some(reason);
        def
    }
}

/// Build a def from candidate roots, keeping the category visible with an
/// honest reason when none of the roots exist or pass the safety check —
/// previously such categories silently disappeared, so a scan could
/// report almost nothing with no explanation.
fn def_from_roots(
    id: &'static str,
    label: &'static str,
    description: &'static str,
    candidates: Vec<PathBuf>,
) -> ItemDef {
    let existing: Vec<PathBuf> = candidates.iter().filter(|p| p.is_dir()).cloned().collect();
    let safe = safe_paths(existing.clone());
    if !safe.is_empty() {
        return ItemDef::new(id, label, description, safe);
    }
    if existing.is_empty() {
        let shown = candidates
            .first()
            .map(|p| p.display().to_string())
            .unwrap_or_default();
        ItemDef::unavailable(
            id,
            label,
            description,
            format!("Folder not found on this PC ({}) — nothing to scan.", shown),
        )
    } else {
        ItemDef::unavailable(
            id,
            label,
            description,
            format!(
                "Skipped for safety: {} is not a dedicated cache/temp folder.",
                existing[0].display()
            ),
        )
    }
}

/// A cleanup root is only trusted when it is a real, specific folder —
/// never a filesystem root, the home folder, or an ancestor of home.
/// This is what stops a mis-set TEMP variable (pointing at home or C:\)
/// from turning "clean temp files" into recursive deletion of user data.
pub fn is_safe_clean_root(path: &Path) -> bool {
    let Ok(canon) = path.canonicalize() else {
        return false;
    };
    if !canon.is_dir() {
        return false;
    }
    if !path_depth_ok(&canon) {
        return false;
    }
    if let Some(home) = dirs::home_dir() {
        if let Ok(home) = home.canonicalize() {
            // Compare with verbatim prefixes stripped on both sides:
            // canonicalize() on Windows returns \\?\C:\\Users\\... while
            // home may not, and a raw comparison would miss the match.
            let canon_s = strip_verbatim(&canon.to_string_lossy()).to_lowercase();
            let home_s = strip_verbatim(&home.to_string_lossy()).to_lowercase();
            if canon_s == home_s || home_s.starts_with(&format!("{}\\", canon_s.trim_end_matches('\\'))) {
                return false;
            }
        }
    }
    true
}

/// Strip a Windows verbatim prefix (`\\?\`) so depth counting and path
/// comparison see the real path. Pure string logic — unit-tested with
/// Windows-style paths on every platform.
pub fn strip_verbatim(path: &str) -> &str {
    path.strip_prefix(r"\\?\").unwrap_or(path)
}

/// Depth rule on the *logical* path: a dedicated cache/temp folder is at
/// least drive + two folders on Windows (`C:\\Windows\\Temp`) or two
/// levels deep on Unix (`/var/tmp/...`). Counting raw components of a
/// canonicalized Windows path is wrong: `\\?\C:\\Temp` has a Prefix and
/// a RootDir component, which inflated the count and let shallow roots
/// like `C:\\Temp` (or worse, a mis-set TEMP) qualify.
pub fn logical_depth_ok(path: &str) -> bool {
    let stripped = strip_verbatim(path);
    let parts: Vec<&str> = stripped
        .split(['\\', '/'])
        .filter(|c| !c.is_empty())
        .collect();
    // Windows drive form: ["C:", "Windows", "Temp"] needs >= 3.
    // Unix form: ["var", "tmp", "x"] needs >= 3; "/tmp" itself (1) and
    // "/home" (1) never qualify here (shared /tmp is handled separately).
    parts.len() >= 3
}

fn path_depth_ok(canon: &Path) -> bool {
    logical_depth_ok(&canon.to_string_lossy())
}

fn safe_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = std::collections::HashSet::new();
    paths
        .into_iter()
        .filter(|p| is_safe_clean_root(p))
        .filter(|p| seen.insert(p.clone()))
        .collect()
}

fn user_temp_def() -> ItemDef {
    #[cfg(windows)]
    {
        let temp = std::env::var_os("TEMP")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        // If TEMP points somewhere unsafe (home, C:\, a shallow folder)
        // the category stays visible with the reason instead of vanishing.
        def_from_roots(
            "user_temp",
            "Temporary files",
            "Leftovers from apps and installers in your user temp folder",
            vec![temp],
        )
    }
    #[cfg(not(windows))]
    {
        // /tmp is shared between users: only this user's own old files
        // are ever counted or removed.
        let temp = std::env::temp_dir();
        if !temp.is_dir() {
            return ItemDef::unavailable(
                "user_temp",
                "Temporary files",
                "Your own old files in the shared temp folder (other users' files are never touched)",
                "Temp folder not found on this system — nothing to scan.".to_string(),
            );
        }
        let mut def = ItemDef::new(
            "user_temp",
            "Temporary files",
            "Your own old files in the shared temp folder (other users' files are never touched)",
            vec![temp],
        );
        def.own_files_only = true;
        def
    }
}

fn browser_cache_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut chromium_roots: Vec<PathBuf> = Vec::new();
    let mut firefox_roots: Vec<PathBuf> = Vec::new();

    #[cfg(windows)]
    if let Some(local) = dirs::data_local_dir() {
        chromium_roots.push(local.join("Google").join("Chrome").join("User Data"));
        chromium_roots.push(local.join("Microsoft").join("Edge").join("User Data"));
        chromium_roots.push(local.join("BraveSoftware").join("Brave-Browser").join("User Data"));
        firefox_roots.push(local.join("Mozilla").join("Firefox").join("Profiles"));
    }
    #[cfg(target_os = "macos")]
    if let Some(home) = dirs::home_dir() {
        let caches = home.join("Library").join("Caches");
        chromium_roots.push(caches.join("Google").join("Chrome"));
        chromium_roots.push(caches.join("Microsoft Edge"));
        chromium_roots.push(caches.join("BraveSoftware").join("Brave-Browser"));
        firefox_roots.push(caches.join("Firefox").join("Profiles"));
    }
    #[cfg(target_os = "linux")]
    if let Some(cache) = dirs::cache_dir() {
        chromium_roots.push(cache.join("google-chrome"));
        chromium_roots.push(cache.join("chromium"));
        chromium_roots.push(cache.join("BraveSoftware").join("Brave-Browser"));
        chromium_roots.push(cache.join("microsoft-edge"));
        if let Some(home) = dirs::home_dir() {
            firefox_roots.push(home.join(".mozilla").join("firefox"));
        }
        firefox_roots.push(cache.join("mozilla").join("firefox"));
    }

    for root in chromium_roots {
        // The root itself may be a profile ("Default") or hold profiles.
        let mut profiles = vec![root.clone()];
        if let Ok(entries) = std::fs::read_dir(&root) {
            for entry in entries.flatten() {
                if entry.path().is_dir() {
                    profiles.push(entry.path());
                }
            }
        }
        for profile in profiles {
            for cache in ["Cache", "Code Cache", "GPUCache"] {
                let p = profile.join(cache);
                if p.is_dir() {
                    paths.push(p);
                }
            }
        }
    }
    for root in firefox_roots {
        if let Ok(entries) = std::fs::read_dir(&root) {
            for profile in entries.flatten() {
                let p = profile.path().join("cache2");
                if p.is_dir() {
                    paths.push(p);
                }
            }
        }
    }
    safe_paths(paths)
}

fn item_defs() -> Vec<ItemDef> {
    let mut defs: Vec<ItemDef> = Vec::new();
    defs.push(user_temp_def());

    #[cfg_attr(not(any(windows, target_os = "macos")), allow(unused_mut))]
    let mut dump_paths: Vec<PathBuf> = Vec::new();
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut dump_files: Vec<PathBuf> = Vec::new();

    #[cfg(windows)]
    {
        let w = std::env::var_os("WINDIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        let program_data = std::env::var_os("PROGRAMDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        // WINDIR itself is never a cleanup root; only its known
        // subfolders, and only when they pass the safety check. Every
        // category is reported even when its folder is missing, with
        // the reason, so a scan result can always be explained.
        defs.push(def_from_roots(
            "windows_temp",
            "Windows temp",
            "System temp files that are safe to remove (may need admin to delete)",
            vec![w.join("Temp")],
        ));
        defs.push(def_from_roots(
            "update_cache",
            "Windows Update leftovers",
            "Old downloaded update packages (may need admin to delete)",
            vec![w.join("SoftwareDistribution").join("Download")],
        ));
        defs.push(def_from_roots(
            "delivery_optimization",
            "Delivery Optimization cache",
            "Update files Windows keeps to share with other PCs on your network",
            vec![
                program_data
                    .join("Microsoft")
                    .join("Windows")
                    .join("DeliveryOptimization")
                    .join("Cache"),
                w.join("SoftwareDistribution").join("DeliveryOptimization"),
            ],
        ));
        defs.push(def_from_roots(
            "error_reports",
            "Windows Error Reporting",
            "Crash reports Windows queued or archived after apps failed",
            vec![
                program_data
                    .join("Microsoft")
                    .join("Windows")
                    .join("WER")
                    .join("ReportArchive"),
                program_data
                    .join("Microsoft")
                    .join("Windows")
                    .join("WER")
                    .join("ReportQueue"),
            ],
        ));
        let mut logs = def_from_roots(
            "windows_logs",
            "Old Windows logs",
            "Setup and servicing log files older than an hour (may need admin)",
            vec![w.join("Logs"), w.join("Panther")],
        );
        logs.patterns = vec!["*.log".to_string()];
        defs.push(logs);
        dump_paths.push(w.join("Minidump"));
        dump_paths.push(w.join("LiveKernelReports"));
        dump_files.push(w.join("MEMORY.DMP"));

        if let Some(local) = dirs::data_local_dir() {
            dump_paths.push(local.join("CrashDumps"));
            defs.push(def_from_roots(
                "shader_cache",
                "Shader & DirectX cache",
                "Compiled GPU/DirectX shader caches that rebuild themselves as needed",
                vec![
                    local.join("D3DSCache"),
                    local.join("Microsoft").join("DirectX Shader Cache"),
                    local.join("NVIDIA").join("DXCache"),
                    local.join("NVIDIA").join("GLCache"),
                    local.join("AMD").join("DxCache"),
                    local.join("AMD").join("GLCache"),
                ],
            ));
            let mut thumbs = def_from_roots(
                "thumbnails",
                "Thumbnail cache",
                "Cached image previews for File Explorer",
                vec![local.join("Microsoft").join("Windows").join("Explorer")],
            );
            thumbs.patterns = vec!["thumbcache_*.db".to_string()];
            defs.push(thumbs);
            // Per-user error reports live under LocalAppData too.
            if let Some(def) = defs.iter_mut().find(|d| d.id == "error_reports") {
                let user_wer = local.join("Microsoft").join("Windows").join("WER");
                if is_safe_clean_root(&user_wer) {
                    def.paths.push(user_wer);
                    def.unavailable = None;
                }
            }
        }

        // Recycle Bin: measured and emptied via the Shell API.
        let mut bin = ItemDef::new(
            "recycle_bin",
            "Recycle Bin",
            "Everything currently in the Recycle Bin. Emptying it is permanent.",
            vec![],
        );
        bin.recycle_bin = true;
        defs.push(bin);
    }

    #[cfg(target_os = "linux")]
    if let Some(cache) = dirs::cache_dir() {
        // Scoped caches only — never the whole ~/.cache tree, which holds
        // data apps expect to keep.
        defs.push(def_from_roots(
            "shader_cache",
            "Shader cache",
            "Compiled GPU shader cache that rebuilds itself as needed",
            vec![
                cache.join("mesa_shader_cache"),
                cache.join("mesa_shader_cache_db"),
                cache.join("nvidia").join("GLCache"),
            ],
        ));
        defs.push(def_from_roots(
            "thumbnails",
            "Thumbnail cache",
            "Cached image previews for your file manager",
            vec![cache.join("thumbnails")],
        ));
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(home) = dirs::home_dir() {
            dump_paths.push(home.join("Library").join("Logs").join("DiagnosticReports"));
        }
        // shader_cache and thumbnails are in AUTO_CLEAN_IDS, so macOS
        // must define them too — listed with an honest unavailable
        // reason when the folders are absent, exactly like Windows and
        // Linux — otherwise the category catalog differs per OS.
        let caches = dirs::home_dir().map(|h| h.join("Library").join("Caches"));
        let shader_roots = caches
            .as_ref()
            .map(|c| vec![c.join("com.apple.metal"), c.join("com.apple.opengl")])
            .unwrap_or_default();
        defs.push(def_from_roots(
            "shader_cache",
            "Shader cache",
            "Compiled GPU shader cache that rebuilds itself as needed",
            shader_roots,
        ));
        let thumb_roots = caches
            .as_ref()
            .map(|c| vec![c.join("com.apple.QuickLook.thumbnailcache")])
            .unwrap_or_default();
        defs.push(def_from_roots(
            "thumbnails",
            "Thumbnail cache",
            "Cached Quick Look image previews for Finder",
            thumb_roots,
        ));
    }

    let browser = browser_cache_paths();
    if browser.is_empty() {
        defs.push(ItemDef::unavailable(
            "browser_cache",
            "Browser caches",
            "Cached pages and images from Chrome, Edge, Brave and Firefox",
            "No Chrome, Edge, Brave or Firefox cache folders found on this PC.".to_string(),
        ));
    } else {
        defs.push(ItemDef::new(
            "browser_cache",
            "Browser caches",
            "Cached pages and images from Chrome, Edge, Brave and Firefox",
            browser,
        ));
    }

    let mut dumps = def_from_roots(
        "crash_dumps",
        "Crash dumps & memory dumps",
        "Dumps collected when apps or Windows crashed",
        dump_paths,
    );
    dumps.files = dump_files.into_iter().filter(|f| f.is_file()).collect();
    if dumps.unavailable.is_some() && !dumps.files.is_empty() {
        dumps.unavailable = None;
    }
    defs.push(dumps);

    defs
}

/// Category ids in scan order — used by tests and the report.
#[allow(dead_code)] // catalog surface for tests/report
pub fn category_ids() -> Vec<&'static str> {
    item_defs().iter().map(|d| d.id).collect()
}

fn is_old_enough(meta: &std::fs::Metadata) -> bool {
    let modified = meta.modified().unwrap_or(SystemTime::now());
    SystemTime::now()
        .duration_since(modified)
        .unwrap_or_default()
        >= MIN_AGE
}

#[cfg(unix)]
fn owned_by_current_user(meta: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc_getuid() };
    meta.uid() == uid
}

#[cfg(unix)]
unsafe fn libc_getuid() -> u32 {
    extern "C" {
        fn getuid() -> u32;
    }
    getuid()
}

#[cfg(not(unix))]
fn owned_by_current_user(_meta: &std::fs::Metadata) -> bool {
    true
}

pub fn wildcard_match(s: &str, p: &str) -> bool {
    // Iterative glob match for '*' only — no exponential recursion.
    let s: Vec<char> = s.chars().collect();
    let p: Vec<char> = p.chars().collect();
    let (mut si, mut pi) = (0usize, 0usize);
    let (mut star, mut mark) = (usize::MAX, 0usize);
    while si < s.len() {
        if pi < p.len() && p[pi] == s[si] {
            si += 1;
            pi += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = pi;
            mark = si;
            pi += 1;
        } else if star != usize::MAX {
            pi = star + 1;
            mark += 1;
            si = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn matches_patterns(path: &Path, patterns: &[String]) -> bool {
    if patterns.is_empty() {
        return true;
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    patterns.iter().any(|p| wildcard_match(&name, p))
}

/// Why a file is or isn't counted. Recent files are reported separately
/// instead of being silently ignored.
#[derive(PartialEq)]
enum Eligibility {
    Eligible,
    TooRecent,
    Skip,
}

fn eligibility(path: &Path, meta: &std::fs::Metadata, def: &ItemDef) -> Eligibility {
    if !meta.is_file()
        || !matches_patterns(path, &def.patterns)
        || (def.own_files_only && !owned_by_current_user(meta))
    {
        return Eligibility::Skip;
    }
    if is_old_enough(meta) {
        Eligibility::Eligible
    } else {
        Eligibility::TooRecent
    }
}

fn file_eligible(path: &Path, meta: &std::fs::Metadata, def: &ItemDef) -> bool {
    eligibility(path, meta, def) == Eligibility::Eligible
}

/// Mutable state for one bounded walk (scan or clean).
struct Walk {
    visited: u64,
    deadline: Instant,
    truncated: bool,
    last_progress: Instant,
}

impl Walk {
    fn new() -> Self {
        Walk {
            visited: 0,
            deadline: Instant::now() + MAX_CATEGORY_TIME,
            truncated: false,
            last_progress: Instant::now(),
        }
    }
    /// Returns false when the walk must stop (cancelled or bounded).
    fn tick(&mut self) -> bool {
        self.visited += 1;
        if cancelled() {
            self.truncated = true;
            return false;
        }
        if self.visited > MAX_VISITED_PER_CATEGORY || Instant::now() > self.deadline {
            self.truncated = true;
            return false;
        }
        true
    }
    fn progress_due(&mut self) -> bool {
        if self.last_progress.elapsed() >= Duration::from_millis(300) {
            self.last_progress = Instant::now();
            true
        } else {
            false
        }
    }
}

type ProgressFn<'a> = &'a mut dyn FnMut(u64, u64);

fn measure_dir(
    dir: &Path,
    def: &ItemDef,
    depth: usize,
    item: &mut CleanItem,
    walk: &mut Walk,
    progress: ProgressFn,
) {
    if depth > MAX_DEPTH {
        item.truncated = true;
        return;
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => {
            item.unreadable += 1;
            return;
        }
    };
    for entry in entries {
        if !walk.tick() {
            return;
        }
        let entry = match entry {
            Ok(e) => e,
            Err(_) => {
                item.unreadable += 1;
                continue;
            }
        };
        let path = entry.path();
        let meta = match std::fs::symlink_metadata(&path) {
            Ok(m) => m,
            Err(_) => {
                item.unreadable += 1;
                continue;
            }
        };
        if meta.file_type().is_symlink() {
            continue; // never follow links out of the cleanup root
        }
        if meta.is_dir() {
            measure_dir(&path, def, depth + 1, item, walk, progress);
            if walk.truncated {
                return;
            }
        } else {
            match eligibility(&path, &meta, def) {
                Eligibility::Eligible => {
                    item.size_bytes += meta.len();
                    item.file_count += 1;
                }
                Eligibility::TooRecent => {
                    item.recent_bytes += meta.len();
                    item.recent_count += 1;
                }
                Eligibility::Skip => {}
            }
        }
        if walk.progress_due() {
            progress(item.file_count + item.recent_count, item.size_bytes);
        }
    }
}

fn purge_dir(
    dir: &Path,
    def: &ItemDef,
    depth: usize,
    result: &mut CategoryCleanResult,
    walk: &mut Walk,
) {
    if depth > MAX_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        result.skipped += 1;
        return;
    };
    for entry in entries {
        if !walk.tick() {
            return;
        }
        let Ok(entry) = entry else {
            result.skipped += 1;
            continue;
        };
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            result.skipped += 1;
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            purge_dir(&path, def, depth + 1, result, walk);
            // Empty subfolders inside the root may go; the root itself
            // (depth 0) is NEVER removed.
            if depth > 0 {
                let _ = std::fs::remove_dir(&path);
            }
            if walk.truncated {
                return;
            }
        } else if file_eligible(&path, &meta, def) {
            let size = meta.len();
            match std::fs::remove_file(&path) {
                Ok(()) => {
                    result.freed_bytes += size;
                    result.removed_files += 1;
                }
                Err(_) => result.skipped += 1,
            }
        }
    }
}

// ------------------------------------------------------------
// Recycle Bin (Windows Shell API)
// ------------------------------------------------------------

#[cfg(windows)]
mod recycle {
    #[repr(C)]
    struct ShQueryRbInfo {
        cb_size: u32,
        i64_size: i64,
        i64_num_items: i64,
    }
    #[link(name = "shell32")]
    extern "system" {
        fn SHQueryRecycleBinW(psz_root_path: *const u16, info: *mut ShQueryRbInfo) -> i32;
        fn SHEmptyRecycleBinW(
            hwnd: *mut std::ffi::c_void,
            psz_root_path: *const u16,
            flags: u32,
        ) -> i32;
    }
    const SHERB_NOCONFIRMATION: u32 = 0x0000_0001;
    const SHERB_NOPROGRESSUI: u32 = 0x0000_0002;
    const SHERB_NOSOUND: u32 = 0x0000_0004;

    /// (total bytes, item count) across all drives.
    pub fn query() -> Result<(u64, u64), String> {
        let mut info = ShQueryRbInfo {
            cb_size: std::mem::size_of::<ShQueryRbInfo>() as u32,
            i64_size: 0,
            i64_num_items: 0,
        };
        let hr = unsafe { SHQueryRecycleBinW(std::ptr::null(), &mut info) };
        if hr < 0 {
            return Err(format!(
                "Windows could not read the Recycle Bin (HRESULT 0x{:08x})",
                hr as u32
            ));
        }
        Ok((
            info.i64_size.max(0) as u64,
            info.i64_num_items.max(0) as u64,
        ))
    }

    pub fn empty() -> Result<(), String> {
        let hr = unsafe {
            SHEmptyRecycleBinW(
                std::ptr::null_mut(),
                std::ptr::null(),
                SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND,
            )
        };
        // S_OK, or S_FALSE-ish codes when already empty, are fine; the
        // caller re-queries and reports what actually remains.
        if hr < 0 {
            return Err(format!(
                "Windows could not empty the Recycle Bin (HRESULT 0x{:08x})",
                hr as u32
            ));
        }
        Ok(())
    }
}

/// Public for the Tools button. Honest error off Windows.
pub fn empty_recycle_bin() -> Result<(u64, u64), String> {
    #[cfg(windows)]
    {
        let (before_bytes, before_items) = recycle::query()?;
        if before_items == 0 {
            return Ok((0, 0));
        }
        recycle::empty()?;
        let (after_bytes, after_items) = recycle::query().unwrap_or((0, 0));
        Ok((
            before_bytes.saturating_sub(after_bytes),
            before_items.saturating_sub(after_items),
        ))
    }
    #[cfg(not(windows))]
    {
        Err("The Recycle Bin tool is Windows-only.".to_string())
    }
}

fn scan_def(def: &ItemDef, progress: ProgressFn) -> CleanItem {
    let mut item = CleanItem {
        id: def.id.to_string(),
        label: def.label.to_string(),
        description: def.description.to_string(),
        ..Default::default()
    };
    if let Some(reason) = &def.unavailable {
        item.error = Some(reason.clone());
        return item;
    }
    if def.recycle_bin {
        #[cfg(windows)]
        match recycle::query() {
            Ok((bytes, count)) => {
                item.size_bytes = bytes;
                item.file_count = count;
            }
            Err(e) => item.error = Some(e),
        }
        #[cfg(not(windows))]
        {
            item.error = Some("The Recycle Bin is a Windows feature.".to_string());
        }
        return item;
    }
    let mut walk = Walk::new();
    for p in &def.paths {
        measure_dir(p, def, 0, &mut item, &mut walk, progress);
        if walk.truncated {
            break;
        }
    }
    for f in &def.files {
        if let Ok(meta) = std::fs::symlink_metadata(f) {
            match eligibility(f, &meta, def) {
                Eligibility::Eligible => {
                    item.size_bytes += meta.len();
                    item.file_count += 1;
                }
                Eligibility::TooRecent => {
                    item.recent_bytes += meta.len();
                    item.recent_count += 1;
                }
                Eligibility::Skip => {}
            }
        }
    }
    if walk.truncated {
        item.truncated = true;
        item.error = Some(if cancelled() {
            "Scan cancelled — this total is partial.".to_string()
        } else {
            "Stopped early to keep the scan responsive — this total is a lower bound. Run the scan again after cleaning to see the rest.".to_string()
        });
    }
    item
}

/// Scan every category, reporting each one as it finishes. A category
/// that fails is reported with its error; the scan as a whole only
/// fails if it cannot run at all.
#[allow(dead_code)] // non-streaming entry used by tests
pub fn scan_all(progress: &mut dyn FnMut(usize, usize, &CleanItem)) -> ScanResult {
    CANCEL.store(false, Ordering::Relaxed);
    let defs = item_defs();
    let total = defs.len();
    let mut items = Vec::with_capacity(total);
    for (index, def) in defs.iter().enumerate() {
        let mut noop = |_files: u64, _bytes: u64| {};
        let item = scan_def(def, &mut noop);
        progress(index, total, &item);
        items.push(item);
        if cancelled() {
            // Remaining categories are reported as not scanned rather
            // than silently missing.
            for rest in &defs[index + 1..] {
                items.push(CleanItem {
                    id: rest.id.to_string(),
                    label: rest.label.to_string(),
                    description: rest.description.to_string(),
                    truncated: true,
                    error: Some("Not scanned — scan was cancelled.".to_string()),
                    ..Default::default()
                });
            }
            break;
        }
    }
    ScanResult {
        cancelled: cancelled(),
        items,
    }
}

fn clean_def(def: &ItemDef) -> CategoryCleanResult {
    let mut result = CategoryCleanResult {
        id: def.id.to_string(),
        ..Default::default()
    };
    if let Some(reason) = &def.unavailable {
        result.error = Some(reason.clone());
        return result;
    }
    if def.recycle_bin {
        return match empty_recycle_bin() {
            Ok((freed, removed)) => {
                result.freed_bytes = freed;
                result.removed_files = removed;
                result
            }
            Err(e) => {
                result.error = Some(e);
                result
            }
        };
    }
    let mut walk = Walk::new();
    for p in &def.paths {
        purge_dir(p, def, 0, &mut result, &mut walk);
        if walk.truncated {
            break;
        }
    }
    for f in &def.files {
        if let Ok(meta) = std::fs::symlink_metadata(f) {
            if file_eligible(f, &meta, def) {
                let size = meta.len();
                match std::fs::remove_file(f) {
                    Ok(()) => {
                        result.freed_bytes += size;
                        result.removed_files += 1;
                    }
                    Err(_) => result.skipped += 1,
                }
            }
        }
    }
    if walk.truncated {
        result.error = Some(if cancelled() {
            "Cleaning cancelled — some files in this category remain.".to_string()
        } else {
            "Stopped early to stay responsive — run Clean again to remove the rest.".to_string()
        });
    } else if result.skipped > 0 && result.removed_files == 0 {
        result.error = Some(
            "Nothing could be removed — the files are locked or need administrator rights."
                .to_string(),
        );
    }
    result
}

pub fn clean_items(ids: &[String]) -> CleanResult {
    clean_items_with_progress(ids, &mut |_, _, _| {})
}

pub fn clean_items_with_progress(
    ids: &[String],
    progress: &mut dyn FnMut(usize, usize, &str),
) -> CleanResult {
    CANCEL.store(false, Ordering::Relaxed);
    let defs = item_defs();
    let mut result = CleanResult::default();
    let mut seen = std::collections::HashSet::new();
    let unique: Vec<&String> = ids.iter().filter(|id| seen.insert((*id).clone())).collect();
    for (index, id) in unique.iter().enumerate() {
        progress(index, unique.len(), id);
        match defs.iter().find(|d| d.id == id.as_str()) {
            Some(def) => {
                let cat = clean_def(def);
                result.freed_bytes += cat.freed_bytes;
                result.removed_files += cat.removed_files;
                result.skipped += cat.skipped;
                result.categories.push(cat);
            }
            None => result.categories.push(CategoryCleanResult {
                id: (*id).clone(),
                error: Some("Unknown category — nothing was deleted.".to_string()),
                ..Default::default()
            }),
        }
        if cancelled() {
            break;
        }
    }
    result.cancelled = cancelled();
    result
}

/// Categories the scheduled auto-cleanup may touch: user-level only.
/// System folders (Windows temp, update cache) need admin and are only
/// cleaned when the user explicitly selects them.
pub const AUTO_CLEAN_IDS: [&str; 4] = ["user_temp", "shader_cache", "thumbnails", "crash_dumps"];

/// Scan on a background thread. Each finished category is streamed to
/// the UI (`scan-category`) so results appear as they are found, and
/// `scan-progress` carries real file counts for the category in flight.
/// The command resolves with every category, including failed ones.
#[tauri::command]
pub async fn scan_junk(app: tauri::AppHandle) -> Result<ScanResult, String> {
    use tauri::Emitter;
    tauri::async_runtime::spawn_blocking(move || {
        CANCEL.store(false, Ordering::Relaxed);
        let defs = item_defs();
        let total = defs.len();
        let mut items = Vec::with_capacity(total);
        for (index, def) in defs.iter().enumerate() {
            let progress_app = app.clone();
            let label = def.label;
            let id = def.id;
            let mut on_progress = |files: u64, bytes: u64| {
                let _ = progress_app.emit(
                    "scan-progress",
                    serde_json::json!({
                        "index": index, "total": total, "id": id,
                        "label": label, "files": files, "sizeBytes": bytes,
                    }),
                );
            };
            let item = scan_def(def, &mut on_progress);
            let _ = app.emit(
                "scan-category",
                serde_json::json!({ "index": index, "total": total, "item": item }),
            );
            items.push(item);
            if cancelled() {
                for rest in &defs[index + 1..] {
                    let skipped = CleanItem {
                        id: rest.id.to_string(),
                        label: rest.label.to_string(),
                        description: rest.description.to_string(),
                        truncated: true,
                        error: Some("Not scanned \u{2014} scan was cancelled.".to_string()),
                        ..Default::default()
                    };
                    let _ = app.emit(
                        "scan-category",
                        serde_json::json!({ "index": index + 1, "total": total, "item": skipped }),
                    );
                    items.push(skipped);
                }
                break;
            }
        }
        ScanResult { cancelled: cancelled(), items }
    })
    .await
    .map_err(|e| e.to_string())
}

/// Stop the running scan/clean. It returns promptly with partial results.
#[tauri::command]
pub fn cancel_scan() {
    request_cancel();
}

#[tauri::command]
pub async fn clean_junk(app: tauri::AppHandle, ids: Vec<String>) -> Result<CleanResult, String> {
    use tauri::Emitter;
    tauri::async_runtime::spawn_blocking(move || {
        clean_items_with_progress(&ids, &mut |index, total, id| {
            let _ = app.emit(
                "clean-progress",
                serde_json::json!({ "index": index + 1, "total": total, "id": id }),
            );
        })
    })
    .await
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    // CANCEL is a process-global; serialize tests that touch it.
    static TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn temp_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join(format!("optimakerpro-test-{}-{}", std::process::id(), name))
            .join("nested")
            .join("root");
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_old(path: &Path) {
        // Backdate mtime by 2 hours (portable).
        let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(7200))
            .unwrap();
    }

    #[test]
    fn wildcard_matches() {
        assert!(wildcard_match("thumbcache_256.db", "thumbcache_*.db"));
        assert!(wildcard_match("thumbcache_.db", "thumbcache_*.db"));
        assert!(!wildcard_match("thumbcache_256.dat", "thumbcache_*.db"));
        assert!(wildcard_match("anything", "*"));
        assert!(wildcard_match("", ""));
        assert!(!wildcard_match("a", ""));
        assert!(wildcard_match("aaab", "a*b"));
        assert!(!wildcard_match("aaac", "a*b"));
    }

    #[test]
    fn safe_root_rejects_dangerous_paths() {
        assert!(!is_safe_clean_root(Path::new("/")));
        if let Some(home) = dirs::home_dir() {
            assert!(!is_safe_clean_root(&home));
            if let Some(parent) = home.parent() {
                assert!(!is_safe_clean_root(parent));
            }
        }
        assert!(!is_safe_clean_root(Path::new("/definitely/not/here/xyz")));
        let root = temp_root("safe");
        assert!(is_safe_clean_root(&root));
        let _ = std::fs::remove_dir_all(root.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn windows_style_depth_logic() {
        // Canonicalized Windows paths carry a verbatim prefix; the depth
        // rule must see through it (this is the C:\Temp loophole).
        assert_eq!(strip_verbatim(r"\\?\C:\Windows\Temp"), r"C:\Windows\Temp");
        assert_eq!(strip_verbatim(r"C:\Windows\Temp"), r"C:\Windows\Temp");
        assert!(logical_depth_ok(r"\\?\C:\Windows\Temp"));
        assert!(logical_depth_ok(r"C:\Users\me\AppData\Local\Temp"));
        assert!(!logical_depth_ok(r"\\?\C:\Temp"));
        assert!(!logical_depth_ok(r"C:\"));
        assert!(!logical_depth_ok(r"C:\Users"));
        assert!(logical_depth_ok("/home/me/.cache/thumbnails"));
        assert!(!logical_depth_ok("/tmp"));
        assert!(!logical_depth_ok("/home"));
        assert!(!logical_depth_ok("/"));
    }

    #[test]
    fn purge_never_deletes_the_root_itself() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        CANCEL.store(false, Ordering::Relaxed);
        let root = temp_root("purge");
        let old = root.join("old.tmp");
        std::fs::write(&old, b"12345").unwrap();
        make_old(&old);
        let sub = root.join("sub");
        std::fs::create_dir_all(&sub).unwrap();
        let old2 = sub.join("old2.tmp");
        std::fs::write(&old2, b"123").unwrap();
        make_old(&old2);
        let fresh = root.join("fresh.tmp");
        std::fs::write(&fresh, b"keep me").unwrap();

        let def = ItemDef::new("t", "t", "t", vec![root.clone()]);
        let mut result = CategoryCleanResult::default();
        let mut walk = Walk::new();
        purge_dir(&root, &def, 0, &mut result, &mut walk);

        assert!(root.is_dir(), "cleanup root must survive");
        assert!(!old.exists());
        assert!(!old2.exists());
        assert!(fresh.exists(), "files younger than an hour are untouched");
        assert_eq!(result.removed_files, 2);
        assert_eq!(result.freed_bytes, 8);
        let _ = std::fs::remove_dir_all(root.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn measure_counts_old_and_reports_recent_separately() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        CANCEL.store(false, Ordering::Relaxed);
        let root = temp_root("measure");
        let a = root.join("thumbcache_1.db");
        std::fs::write(&a, b"1234").unwrap();
        make_old(&a);
        let b = root.join("other.db");
        std::fs::write(&b, b"123456").unwrap();
        make_old(&b);
        let fresh = root.join("thumbcache_2.db");
        std::fs::write(&fresh, b"1234567").unwrap();

        let mut def = ItemDef::new("t", "t", "t", vec![root.clone()]);
        def.patterns = vec!["thumbcache_*.db".to_string()];
        let mut noop = |_f: u64, _b: u64| {};
        let item = scan_def(&def, &mut noop);
        assert_eq!(item.file_count, 1);
        assert_eq!(item.size_bytes, 4);
        // The fresh matching file is reported as too-recent, not hidden.
        assert_eq!(item.recent_count, 1);
        assert_eq!(item.recent_bytes, 7);
        assert!(item.error.is_none());
        let _ = std::fs::remove_dir_all(root.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn unavailable_category_reports_reason_instead_of_vanishing() {
        let def = def_from_roots(
            "x",
            "X",
            "x",
            vec![PathBuf::from("/definitely/not/here/xyz")],
        );
        let mut noop = |_f: u64, _b: u64| {};
        let item = scan_def(&def, &mut noop);
        assert_eq!(item.size_bytes, 0);
        assert!(item.error.unwrap().contains("not found"));
    }

    #[test]
    fn cancelled_walk_stops_and_marks_truncated() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let root = temp_root("cancel");
        for i in 0..20 {
            let f = root.join(format!("f{}.tmp", i));
            std::fs::write(&f, b"1234").unwrap();
            make_old(&f);
        }
        let def = ItemDef::new("t", "t", "t", vec![root.clone()]);
        CANCEL.store(true, Ordering::Relaxed);
        let mut noop = |_f: u64, _b: u64| {};
        let item = scan_def(&def, &mut noop);
        CANCEL.store(false, Ordering::Relaxed);
        assert!(item.truncated);
        assert!(item.error.unwrap().contains("cancelled"));
        assert_eq!(item.file_count, 0);
        let _ = std::fs::remove_dir_all(root.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn duplicate_and_unknown_ids_are_reported_once() {
        let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let r = clean_items(&["nope".to_string(), "nope".to_string()]);
        assert_eq!(r.removed_files, 0);
        assert_eq!(r.freed_bytes, 0);
        assert_eq!(r.categories.len(), 1);
        assert!(r.categories[0].error.is_some());
    }

    #[test]
    fn category_catalog_is_complete_and_unique() {
        let ids = category_ids();
        let mut seen = std::collections::HashSet::new();
        for id in &ids {
            assert!(seen.insert(id), "duplicate category {}", id);
        }
        for expected in ["user_temp", "browser_cache", "crash_dumps"] {
            assert!(ids.contains(&expected), "missing {}", expected);
        }
        #[cfg(windows)]
        for expected in [
            "windows_temp",
            "update_cache",
            "delivery_optimization",
            "error_reports",
            "windows_logs",
            "shader_cache",
            "thumbnails",
            "recycle_bin",
        ] {
            assert!(ids.contains(&expected), "missing {}", expected);
        }
        // shader_cache/thumbnails exist on every desktop OS (macOS
        // included) so AUTO_CLEAN_IDS always resolves.
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        for expected in ["shader_cache", "thumbnails"] {
            assert!(ids.contains(&expected), "missing {}", expected);
        }
        // Auto-clean must never include admin/recycle categories.
        for id in AUTO_CLEAN_IDS {
            assert!(ids.contains(&id));
            assert_ne!(id, "recycle_bin");
        }
    }
}

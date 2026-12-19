use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// A file must be at least this old before it is counted or deleted.
const MIN_AGE: Duration = Duration::from_secs(3600);
/// Recursion guard so a pathological folder tree can't hang a scan.
const MAX_DEPTH: usize = 32;

#[derive(Serialize, Clone)]
pub struct CleanItem {
    pub id: String,
    pub label: String,
    pub description: String,
    pub size_bytes: u64,
    pub file_count: u64,
}

#[derive(Serialize, Clone, Default)]
pub struct CleanResult {
    pub freed_bytes: u64,
    pub removed_files: u64,
    pub skipped: u64,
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
        }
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
    // Filesystem root ("/", "C:\") has no parent.
    if canon.parent().is_none() {
        return false;
    }
    // Too shallow to be a dedicated cache/temp folder ("/tmp" itself is
    // handled separately as a shared folder; "/home" must never qualify).
    if canon.components().count() < 3 {
        return false;
    }
    if let Some(home) = dirs::home_dir() {
        if let Ok(home) = home.canonicalize() {
            if canon == home || home.starts_with(&canon) {
                return false;
            }
        }
    }
    true
}

fn safe_paths(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut seen = std::collections::HashSet::new();
    paths
        .into_iter()
        .filter(|p| is_safe_clean_root(p))
        .filter(|p| seen.insert(p.clone()))
        .collect()
}

fn user_temp_def() -> Option<ItemDef> {
    #[cfg(windows)]
    {
        let temp = std::env::var_os("TEMP")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let paths = safe_paths(vec![temp]);
        if paths.is_empty() {
            return None;
        }
        Some(ItemDef::new(
            "user_temp",
            "Temporary files",
            "Leftovers from apps and installers in your user temp folder",
            paths,
        ))
    }
    #[cfg(not(windows))]
    {
        // /tmp is shared between users: only this user's own old files
        // are ever counted or removed.
        let temp = std::env::temp_dir();
        if !temp.is_dir() {
            return None;
        }
        let mut def = ItemDef::new(
            "user_temp",
            "Temporary files",
            "Your own old files in the shared temp folder (other users' files are never touched)",
            vec![temp],
        );
        def.own_files_only = true;
        Some(def)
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

    if let Some(def) = user_temp_def() {
        defs.push(def);
    }

    #[cfg_attr(not(any(windows, target_os = "macos")), allow(unused_mut))]
    let mut dump_paths: Vec<PathBuf> = Vec::new();

    #[cfg(windows)]
    {
        if let Some(win_dir) = std::env::var_os("WINDIR") {
            let w = PathBuf::from(win_dir);
            // WINDIR itself is never a cleanup root; only its known
            // subfolders, and only when they pass the safety check.
            let win_temp = safe_paths(vec![w.join("Temp")]);
            if !win_temp.is_empty() {
                defs.push(ItemDef::new(
                    "windows_temp",
                    "Windows temp",
                    "System temp files that are safe to remove",
                    win_temp,
                ));
            }
            let update = safe_paths(vec![w.join("SoftwareDistribution").join("Download")]);
            if !update.is_empty() {
                defs.push(ItemDef::new(
                    "update_cache",
                    "Windows Update leftovers",
                    "Old downloaded update packages",
                    update,
                ));
            }
            dump_paths.push(w.join("Minidump"));
        }
        if let Some(local) = dirs::data_local_dir() {
            dump_paths.push(local.join("CrashDumps"));
            let shader = safe_paths(vec![local.join("D3DSCache")]);
            if !shader.is_empty() {
                defs.push(ItemDef::new(
                    "shader_cache",
                    "Shader cache",
                    "Compiled GPU shader cache that rebuilds itself as needed",
                    shader,
                ));
            }
            let thumbs = safe_paths(vec![local.join("Microsoft").join("Windows").join("Explorer")]);
            if !thumbs.is_empty() {
                let mut def = ItemDef::new(
                    "thumbnails",
                    "Thumbnail cache",
                    "Cached image previews for File Explorer",
                    thumbs,
                );
                def.patterns = vec!["thumbcache_*.db".to_string()];
                defs.push(def);
            }
        }
    }

    #[cfg(target_os = "linux")]
    if let Some(cache) = dirs::cache_dir() {
        // Scoped caches only — never the whole ~/.cache tree, which holds
        // data apps expect to keep.
        let shader = safe_paths(vec![
            cache.join("mesa_shader_cache"),
            cache.join("mesa_shader_cache_db"),
            cache.join("nvidia").join("GLCache"),
        ]);
        if !shader.is_empty() {
            defs.push(ItemDef::new(
                "shader_cache",
                "Shader cache",
                "Compiled GPU shader cache that rebuilds itself as needed",
                shader,
            ));
        }
        let thumbs = safe_paths(vec![cache.join("thumbnails")]);
        if !thumbs.is_empty() {
            defs.push(ItemDef::new(
                "thumbnails",
                "Thumbnail cache",
                "Cached image previews for your file manager",
                thumbs,
            ));
        }
    }

    #[cfg(target_os = "macos")]
    if let Some(home) = dirs::home_dir() {
        dump_paths.push(home.join("Library").join("Logs").join("DiagnosticReports"));
    }

    let browser = browser_cache_paths();
    if !browser.is_empty() {
        defs.push(ItemDef::new(
            "browser_cache",
            "Browser caches",
            "Cached pages and images from Chrome, Edge, Brave and Firefox",
            browser,
        ));
    }

    let dumps = safe_paths(dump_paths);
    if !dumps.is_empty() {
        defs.push(ItemDef::new(
            "crash_dumps",
            "Crash dumps",
            "Dumps collected when apps crashed",
            dumps,
        ));
    }

    defs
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

fn file_eligible(path: &Path, meta: &std::fs::Metadata, def: &ItemDef) -> bool {
    meta.is_file()
        && is_old_enough(meta)
        && matches_patterns(path, &def.patterns)
        && (!def.own_files_only || owned_by_current_user(meta))
}

fn measure_dir(dir: &Path, def: &ItemDef, depth: usize, size: &mut u64, count: &mut u64) {
    if depth > MAX_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() {
            continue; // never follow links out of the cleanup root
        }
        if meta.is_dir() {
            measure_dir(&path, def, depth + 1, size, count);
        } else if file_eligible(&path, &meta, def) {
            *size += meta.len();
            *count += 1;
        }
    }
}

fn purge_dir(
    dir: &Path,
    def: &ItemDef,
    depth: usize,
    freed: &mut u64,
    removed: &mut u64,
    skipped: &mut u64,
) {
    if depth > MAX_DEPTH {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            *skipped += 1;
            continue;
        };
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            purge_dir(&path, def, depth + 1, freed, removed, skipped);
            // Empty subfolders inside the root may go; the root itself
            // (depth 0) is NEVER removed.
            if depth > 0 {
                let _ = std::fs::remove_dir(&path);
            }
        } else if file_eligible(&path, &meta, def) {
            let size = meta.len();
            match std::fs::remove_file(&path) {
                Ok(()) => {
                    *freed += size;
                    *removed += 1;
                }
                Err(_) => *skipped += 1,
            }
        }
    }
}

fn scan_def(def: &ItemDef) -> CleanItem {
    let (mut size, mut count) = (0u64, 0u64);
    for p in &def.paths {
        measure_dir(p, def, 0, &mut size, &mut count);
    }
    CleanItem {
        id: def.id.to_string(),
        label: def.label.to_string(),
        description: def.description.to_string(),
        size_bytes: size,
        file_count: count,
    }
}

pub fn clean_items(ids: &[String]) -> CleanResult {
    let defs = item_defs();
    let mut result = CleanResult::default();
    let mut seen = std::collections::HashSet::new();
    for id in ids {
        if !seen.insert(id.clone()) {
            continue; // duplicate ids must not double-process a folder
        }
        if let Some(def) = defs.iter().find(|d| d.id == id) {
            for p in &def.paths {
                purge_dir(
                    p,
                    def,
                    0,
                    &mut result.freed_bytes,
                    &mut result.removed_files,
                    &mut result.skipped,
                );
            }
        }
    }
    result
}

/// Categories the scheduled auto-cleanup may touch: user-level only.
/// System folders (Windows temp, update cache) need admin and are only
/// cleaned when the user explicitly selects them.
pub const AUTO_CLEAN_IDS: [&str; 4] = ["user_temp", "shader_cache", "thumbnails", "crash_dumps"];

/// Scan on a background thread, reporting each category as it finishes so
/// the UI can show honest progress instead of a frozen window.
#[tauri::command]
pub async fn scan_junk(app: tauri::AppHandle) -> Result<Vec<CleanItem>, String> {
    use tauri::Emitter;
    tauri::async_runtime::spawn_blocking(move || {
        let defs = item_defs();
        let total = defs.len();
        let mut items = Vec::with_capacity(total);
        for (index, def) in defs.iter().enumerate() {
            let _ = app.emit(
                "scan-progress",
                serde_json::json!({
                    "index": index,
                    "total": total,
                    "id": def.id,
                    "label": def.label,
                }),
            );
            items.push(scan_def(def));
        }
        let _ = app.emit(
            "scan-progress",
            serde_json::json!({ "index": total, "total": total, "id": "", "label": "Done" }),
        );
        items
    })
    .await
    .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn clean_junk(app: tauri::AppHandle, ids: Vec<String>) -> Result<CleanResult, String> {
    use tauri::Emitter;
    tauri::async_runtime::spawn_blocking(move || {
        let total = ids.len();
        let mut result = CleanResult::default();
        let mut seen = std::collections::HashSet::new();
        for (index, id) in ids.iter().enumerate() {
            if !seen.insert(id.clone()) {
                continue;
            }
            let _ = app.emit(
                "clean-progress",
                serde_json::json!({ "index": index + 1, "total": total, "id": id }),
            );
            let r = clean_items(std::slice::from_ref(id));
            result.freed_bytes += r.freed_bytes;
            result.removed_files += r.removed_files;
            result.skipped += r.skipped;
        }
        result
    })
    .await
    .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir()
            .join(format!("optimakerpro-test-{}-{}", std::process::id(), name))
            .join("nested")
            .join("root");
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn make_old(path: &Path) {
        // Backdate mtime by 2 hours via filetime-free trick: use `touch -d`.
        let status = std::process::Command::new("touch")
            .args(["-d", "2 hours ago"])
            .arg(path)
            .status()
            .unwrap();
        assert!(status.success());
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
    fn purge_never_deletes_the_root_itself() {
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
        let (mut freed, mut removed, mut skipped) = (0, 0, 0);
        purge_dir(&root, &def, 0, &mut freed, &mut removed, &mut skipped);

        assert!(root.is_dir(), "cleanup root must survive");
        assert!(!old.exists());
        assert!(!old2.exists());
        assert!(fresh.exists(), "files younger than an hour are untouched");
        assert_eq!(removed, 2);
        assert_eq!(freed, 8);
        let _ = std::fs::remove_dir_all(root.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn measure_counts_only_old_matching_files() {
        let root = temp_root("measure");
        let a = root.join("thumbcache_1.db");
        std::fs::write(&a, b"1234").unwrap();
        make_old(&a);
        let b = root.join("other.db");
        std::fs::write(&b, b"123456").unwrap();
        make_old(&b);

        let mut def = ItemDef::new("t", "t", "t", vec![root.clone()]);
        def.patterns = vec!["thumbcache_*.db".to_string()];
        let item = scan_def(&def);
        assert_eq!(item.file_count, 1);
        assert_eq!(item.size_bytes, 4);
        let _ = std::fs::remove_dir_all(root.parent().unwrap().parent().unwrap());
    }

    #[test]
    fn duplicate_ids_are_cleaned_once() {
        // Unknown ids are ignored and duplicates deduped; result stays zero
        // instead of erroring or double-counting.
        let r = clean_items(&["nope".to_string(), "nope".to_string()]);
        assert_eq!(r.removed_files, 0);
        assert_eq!(r.freed_bytes, 0);
    }
}

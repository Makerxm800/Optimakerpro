mod boost;
mod cleaner;
// Much of Game Mode / Optimize is Windows registry code; on other
// platforms those helpers are compiled but unused. Windows builds
// still warn if something is genuinely dead there.
#[cfg_attr(not(windows), allow(dead_code))]
mod game_mode;
mod guard;
mod icons;
#[cfg_attr(not(windows), allow(dead_code))]
mod optimize;
mod runtime;
mod settings;
mod startup;
mod system_info;
mod tools;
mod updates;

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Instant;
use sysinfo::System;

pub struct SysInner {
    pub system: Mutex<System>,
    pub disks: Mutex<Option<(Instant, Vec<system_info::DiskInfo>)>>,
    pub proc_count: Mutex<Option<(Instant, usize)>>,
    pub cpu_primed: AtomicBool,
    // In-flight guards so a hung disk/process probe can't pile up a
    // new stuck thread on every dashboard poll.
    pub disks_refreshing: AtomicBool,
    pub proc_refreshing: AtomicBool,
}

pub struct SysState {
    pub inner: Arc<SysInner>,
}

// Commands are defined inside their own modules (settings::, system_info::).
// Defining #[tauri::command] functions directly in the crate root makes the
// macro-generated helper macros collide in the root macro namespace (E0255).

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_updater::Builder::new().build())
        .plugin(tauri_plugin_dialog::init())
        .manage(SysState {
            // No process scan before the first window appears; the first
            // stats snapshot runs on a background thread.
            inner: Arc::new(SysInner {
                system: Mutex::new(System::new()),
                disks: Mutex::new(None),
                proc_count: Mutex::new(None),
                cpu_primed: AtomicBool::new(false),
                disks_refreshing: AtomicBool::new(false),
                proc_refreshing: AtomicBool::new(false),
            }),
        })
        .invoke_handler(tauri::generate_handler![
            system_info::get_app_info,
            settings::load_settings,
            settings::save_settings,
            system_info::get_system_info,
            system_info::top_processes,
            cleaner::scan_junk,
            cleaner::clean_junk,
            cleaner::cancel_scan,
            boost::boost_memory,
            startup::list_startup,
            startup::set_launch_on_startup,
            startup::remove_startup_item,
            startup::set_startup_enabled,
            game_mode::get_core_topology,
            game_mode::list_games,
            game_mode::add_game_from_path,
            game_mode::remove_game,
            game_mode::set_game_tweak,
            game_mode::boost_game,
            game_mode::get_tweak_catalog,
            game_mode::get_tweak_states,
            game_mode::set_tweaks,
            game_mode::set_game_mode,
            optimize::get_optimize_state,
            optimize::apply_optimization,
            optimize::reset_optimization,
            updates::check_for_updates,
            updates::install_update,
            tools::create_restore_point,
            tools::flush_dns,
            tools::empty_recycle_bin,
            tools::open_storage_settings,
            tools::open_download_page,
            tools::save_report,
            icons::get_icons,
        ])
        .setup(|app| {
            guard::spawn(app.handle().clone());
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running Optimakerpro");
}

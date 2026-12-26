//! The one-button Optimize toggle.
//!
//! Flow: the user scans first (junk + current tweak states), sees exactly
//! which optimizations will change, then presses Optimize once. Before
//! anything is applied, the original value of every registry entry the
//! optimization touches — including "this value did not exist" — plus the
//! active power scheme are snapshotted to a state file. The same button
//! becomes Reset and restores those originals exactly, verifying each one
//! by reading it back. State survives app restarts. Junk deletion is a
//! separate, permanent action and is never part of this toggle.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::game_mode::{RegVal, TweakState};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SnapshotEntry {
    pub hive: String,
    pub path: String,
    pub name: String,
    /// Original value before Optimize; None = the value did not exist
    /// and Reset must delete it again.
    pub original: Option<RegVal>,
}

#[derive(Serialize, Deserialize, Clone, Default, Debug)]
#[serde(default)]
pub struct OptimizeState {
    pub applied: bool,
    /// Unix seconds when Optimize was pressed.
    pub applied_at: u64,
    pub tweak_ids: Vec<String>,
    pub entries: Vec<SnapshotEntry>,
    /// Original power scheme GUID, when the power-plan tweak is included.
    pub power_scheme: Option<String>,
    /// Original powercfg values (core parking / USB / PCIe), restored
    /// exactly by Reset.
    #[serde(default)]
    pub power_values: Vec<PowerValueSnapshot>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct PowerValueSnapshot {
    pub tweak_id: String,
    pub ac: Option<u32>,
    pub dc: Option<u32>,
}

#[derive(Serialize)]
pub struct OptimizeResult {
    pub state: OptimizeState,
    pub results: Vec<TweakState>,
}

#[derive(Serialize)]
pub struct ResetResult {
    pub state: OptimizeState,
    pub restored: usize,
    /// Human-readable failures; empty means everything is back to original.
    pub failures: Vec<String>,
}

fn state_path() -> PathBuf {
    crate::game_mode::data_dir().join("optimize-state.json")
}

pub fn load_state() -> OptimizeState {
    std::fs::read_to_string(state_path())
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_state(state: &OptimizeState) -> Result<(), String> {
    let json = serde_json::to_string_pretty(state).map_err(|e| e.to_string())?;
    crate::settings::write_atomic(&state_path(), &json)
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Snapshot the current values for the given tweaks, skipping entries that
/// are already snapshotted (re-applying more tweaks must never overwrite
/// the true originals with optimized values).
fn snapshot_for(state: &mut OptimizeState, ids: &[String]) {
    for id in ids {
        for spec in crate::game_mode::tweak_specs(id) {
            let already = state.entries.iter().any(|e| {
                e.hive == spec.hive && e.path == spec.path && e.name == spec.name
            });
            if already {
                continue;
            }
            state.entries.push(SnapshotEntry {
                hive: spec.hive.to_string(),
                path: spec.path.to_string(),
                name: spec.name.clone(),
                original: crate::game_mode::read_reg_value(spec.hive, spec.path, &spec.name),
            });
        }
        if crate::game_mode::is_power_scheme_tweak(id) && state.power_scheme.is_none() {
            state.power_scheme = crate::game_mode::current_power_scheme_guid();
        }
        if crate::game_mode::power_value_spec(id).is_some()
            && !state.power_values.iter().any(|v| v.tweak_id == *id)
        {
            let (ac, dc) = crate::game_mode::read_power_value(id);
            state.power_values.push(PowerValueSnapshot {
                tweak_id: id.clone(),
                ac,
                dc,
            });
        }
    }
}

#[tauri::command]
pub async fn get_optimize_state() -> Result<OptimizeState, String> {
    tauri::async_runtime::spawn_blocking(load_state)
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn apply_optimization(ids: Vec<String>) -> Result<OptimizeResult, String> {
    tauri::async_runtime::spawn_blocking(move || apply_optimization_impl(ids))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(windows)]
fn apply_optimization_impl(ids: Vec<String>) -> Result<OptimizeResult, String> {
    let catalog = crate::game_mode::catalog();
    let mut wanted: Vec<String> = Vec::new();
    for id in ids {
        if catalog.iter().any(|d| d.id == id) && !wanted.contains(&id) {
            wanted.push(id);
        }
    }
    if wanted.is_empty() {
        return Err("Nothing selected to optimize".to_string());
    }

    let mut state = load_state();
    let new_ids: Vec<String> = wanted
        .iter()
        .filter(|id| !state.tweak_ids.contains(id))
        .cloned()
        .collect();
    if state.applied && new_ids.is_empty() {
        return Err(
            "Optimization is already on — press Reset first if you want to redo it".to_string(),
        );
    }

    // Snapshot BEFORE applying, and persist it first: even if the app
    // closes mid-apply, Reset can still restore the true originals.
    let previous = state.clone();
    snapshot_for(&mut state, &wanted);
    for id in &wanted {
        if !state.tweak_ids.contains(id) {
            state.tweak_ids.push(id.clone());
        }
    }
    state.applied = true;
    state.applied_at = now_secs();
    save_state(&state)?;

    let results = crate::game_mode::set_tweaks_impl(wanted.clone(), true)?;
    let succeeded: Vec<String> = results
        .iter()
        .filter(|r| r.error.is_none())
        .map(|r| r.id.clone())
        .collect();
    if succeeded.is_empty() {
        // Nothing actually applied: the toggle must not claim ON.
        // Restore the previous state file exactly.
        save_state(&previous)?;
        return Ok(OptimizeResult {
            state: previous,
            results,
        });
    }
    if succeeded.len() < wanted.len() {
        // Partial apply: keep only what really applied (plus anything
        // applied earlier) so Reset and the toggle tell the truth.
        state.tweak_ids.retain(|id| {
            previous.tweak_ids.contains(id) || succeeded.contains(id)
        });
        save_state(&state)?;
    }
    Ok(OptimizeResult { state, results })
}

#[cfg(not(windows))]
fn apply_optimization_impl(_ids: Vec<String>) -> Result<OptimizeResult, String> {
    Err("System optimizations are Windows-only".to_string())
}

#[tauri::command]
pub async fn reset_optimization() -> Result<ResetResult, String> {
    tauri::async_runtime::spawn_blocking(reset_optimization_impl)
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(windows)]
fn reset_optimization_impl() -> Result<ResetResult, String> {
    let mut state = load_state();
    if !state.applied {
        return Err("Optimization is not on — nothing to reset".to_string());
    }

    let mut failures: Vec<String> = Vec::new();
    let mut restored = 0usize;
    let mut remaining: Vec<SnapshotEntry> = Vec::new();

    // HKCU entries restore directly; HKLM entries go through one elevated
    // import (single UAC prompt).
    let mut script = crate::game_mode::RegScript::default();
    let mut hklm_entries: Vec<SnapshotEntry> = Vec::new();
    for entry in state.entries.drain(..) {
        if entry.hive == "HKLM" {
            script.add_value(&entry.hive, &entry.path, &entry.name, &entry.original);
            hklm_entries.push(entry);
        } else {
            match crate::game_mode::write_hkcu_value(&entry.path, &entry.name, &entry.original) {
                Ok(()) => {
                    if verify(&entry) {
                        restored += 1;
                    } else {
                        failures.push(format!(
                            "{} (value did not read back as the original)",
                            entry.name
                        ));
                        remaining.push(entry);
                    }
                }
                Err(e) => {
                    failures.push(format!("{}: {}", entry.name, e));
                    remaining.push(entry);
                }
            }
        }
    }

    if !script.is_empty() {
        match crate::game_mode::import_elevated(&script) {
            Ok(()) => {
                for entry in hklm_entries {
                    if verify(&entry) {
                        restored += 1;
                    } else {
                        failures.push(format!(
                            "{} (needs admin — value did not read back as the original)",
                            entry.name
                        ));
                        remaining.push(entry);
                    }
                }
            }
            Err(e) => {
                failures.push(format!("Administrator values: {}", e));
                remaining.extend(hklm_entries);
            }
        }
    }

    let mut power_restored = true;
    if let Some(guid) = state.power_scheme.clone() {
        match crate::game_mode::set_power_scheme(&guid) {
            Ok(()) => {
                restored += 1;
            }
            Err(e) => {
                power_restored = false;
                failures.push(format!("Power plan: {}", e));
            }
        }
    }

    // Restore snapshotted powercfg values exactly (AC and DC).
    let mut remaining_power: Vec<PowerValueSnapshot> = Vec::new();
    for snap in state.power_values.drain(..) {
        let Some((_, _, _, off)) = crate::game_mode::power_value_spec(&snap.tweak_id) else {
            continue;
        };
        let ac = snap.ac.unwrap_or(off);
        let dc = snap.dc.unwrap_or(off);
        match crate::game_mode::set_power_value(&snap.tweak_id, ac, dc) {
            Ok(()) => {
                restored += 1;
            }
            Err(e) => {
                failures.push(format!("{}: {}", snap.tweak_id, e));
                remaining_power.push(snap);
            }
        }
    }

    if failures.is_empty() {
        state = OptimizeState::default();
    } else {
        state.power_values = remaining_power;
        // Keep only what could not be restored, so Reset can be retried
        // and the toggle keeps telling the truth.
        state.entries = remaining;
        if power_restored {
            state.power_scheme = None;
        }
        state.applied = true;
    }
    save_state(&state)?;
    Ok(ResetResult {
        state,
        restored,
        failures,
    })
}

#[cfg(windows)]
fn verify(entry: &SnapshotEntry) -> bool {
    crate::game_mode::read_reg_value(&entry.hive, &entry.path, &entry.name) == entry.original
}

#[cfg(not(windows))]
fn reset_optimization_impl() -> Result<ResetResult, String> {
    Err("System optimizations are Windows-only".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_round_trips_including_missing_values() {
        let state = OptimizeState {
            applied: true,
            applied_at: 123,
            tweak_ids: vec!["game_dvr_off".to_string(), "power_plan_high".to_string()],
            entries: vec![
                SnapshotEntry {
                    hive: "HKCU".to_string(),
                    path: r"System\GameConfigStore".to_string(),
                    name: "GameDVR_Enabled".to_string(),
                    original: Some(RegVal::Dword(1)),
                },
                SnapshotEntry {
                    hive: "HKLM".to_string(),
                    path: r"SYSTEM\CurrentControlSet\Control\GraphicsDrivers".to_string(),
                    name: "HwSchMode".to_string(),
                    original: None, // did not exist — reset must delete it
                },
                SnapshotEntry {
                    hive: "HKCU".to_string(),
                    path: r"Control Panel\Mouse".to_string(),
                    name: "MouseSpeed".to_string(),
                    original: Some(RegVal::Str("1".to_string())),
                },
            ],
            power_scheme: Some("381b4222-f694-41f0-9685-ff5bb260df2e".to_string()),
            power_values: vec![PowerValueSnapshot {
                tweak_id: "core_parking_off".to_string(),
                ac: Some(10),
                dc: Some(5),
            }],
        };
        let json = serde_json::to_string(&state).unwrap();
        let back: OptimizeState = serde_json::from_str(&json).unwrap();
        assert_eq!(back.entries, state.entries);
        assert_eq!(back.tweak_ids, state.tweak_ids);
        assert_eq!(back.power_scheme, state.power_scheme);
        assert_eq!(back.power_values, state.power_values);
        assert!(back.applied);
    }

    #[test]
    fn snapshot_never_overwrites_existing_originals() {
        let mut state = OptimizeState {
            applied: true,
            entries: vec![SnapshotEntry {
                hive: "HKCU".to_string(),
                path: r"System\GameConfigStore".to_string(),
                name: "GameDVR_Enabled".to_string(),
                original: Some(RegVal::Dword(1)),
            }],
            ..OptimizeState::default()
        };
        // On this (non-Windows) test machine read_reg_value returns None;
        // the pre-existing entry must survive untouched either way.
        snapshot_for(&mut state, &["game_dvr_off".to_string()]);
        let entry = state
            .entries
            .iter()
            .find(|e| e.name == "GameDVR_Enabled")
            .unwrap();
        assert_eq!(entry.original, Some(RegVal::Dword(1)));
        // The second value of the tweak gets snapshotted fresh.
        assert!(state.entries.iter().any(|e| e.name == "AppCaptureEnabled"));
    }

    #[test]
    fn default_state_is_not_applied() {
        let state = OptimizeState::default();
        assert!(!state.applied);
        assert!(state.entries.is_empty());
    }
}

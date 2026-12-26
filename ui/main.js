/* ============================================================
   Optimakerpro — frontend logic
   Talks to the Rust backend through Tauri IPC.
   Falls back to demo data when opened outside Tauri (preview mode).
   ============================================================ */

/* Wrapped in an IIFE with a re-entry guard: on some Windows installs
   this script executes twice in the same realm, and top-level const
   declarations (isTauri, ...) then throw "already been declared",
   killing startup. Second execution is now a harmless no-op. */
(function () {
  "use strict";
  if (typeof window !== "undefined") {
    if (window.__OPM_MAIN_STARTED) return;
    window.__OPM_MAIN_STARTED = true;
  }

"use strict";

/* Single source for the version shown in preview/demo strings.
   Keep in sync with package.json, Cargo.toml and tauri.conf.json. */
const APP_VERSION = "1.2.3";

const T = (typeof window !== "undefined" && window.__TAURI__) || null;
// Only treat Tauri as available when the IPC surface is actually present —
// a half-injected global must never kill the whole script.
const isTauri = !!(T && T.core && typeof T.core.invoke === "function");
const invoke = isTauri ? T.core.invoke.bind(T.core) : demoInvoke;

const $ = (sel) => document.querySelector(sel);
const $$ = (sel) => Array.from(document.querySelectorAll(sel));
const userAgent = typeof navigator === "undefined" ? "" : `${navigator.platform || ""} ${navigator.userAgent || ""}`.toLowerCase();
const detectedOs = /windows|win32|win64/.test(userAgent) ? "windows" : /macintosh|mac os|darwin/.test(userAgent) ? "macos" : userAgent.includes("linux") ? "linux" : null;

const state = {
  settings: null,
  snapshot: null,
  junk: null,
  page: "dashboard",
  update: { available: false, version: null, checking: false, installable: false, source: "none", downloadUrl: null },
  scanErrors: [],
  scanCancelled: false,
  cleaning: false,
  activity: [],
  history: loadJSON("opm-history", { cleans: [], boosts: [] }),
  // Game mode
  games: [],
  catalog: [],
  tweakStates: {}, // id -> { active, error }
  topology: null,
  mode: "balanced",
  gameCat: "all",
  tweakView: "recommended",
  tweakSort: "recommended",
  iconCache: {},
  busyTweaks: new Set(),
  busySettings: new Set(),
  runningGame: null,
  // Settings overlay
  settingsOpen: false,
  settingsSection: "general",
  platform: { id: detectedOs, label: detectedOs ? platformName(detectedOs) : "Detecting system", arch: "" },
  systemCheck: "checking",
  scannedAt: null,
  scanning: false,
  optimize: { applied: false, tweak_ids: [], applied_at: 0 },
  catalogLoaded: false,
  statsPolling: false,
  statsTimer: null,
  statsUpdatedAt: null,
};

/* ============================================================
   Helpers
   ============================================================ */

function loadJSON(key, fallback) {
  try {
    return JSON.parse(localStorage.getItem(key)) || fallback;
  } catch {
    return fallback;
  }
}

function saveJSON(key, value) {
  try {
    localStorage.setItem(key, JSON.stringify(value));
    return true;
  } catch {
    return false;
  }
}

function fmtBytes(bytes) {
  if (!bytes || bytes <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let i = 0;
  let v = bytes;
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024;
    i++;
  }
  return `${v >= 100 || i === 0 ? Math.round(v) : v.toFixed(1)} ${units[i]}`;
}

function fmtGB(bytes) {
  return `${(bytes / 1024 ** 3).toFixed(1)} GB`;
}

function timeAgo(ts) {
  const s = Math.max(1, Math.floor((Date.now() - ts) / 1000));
  if (s < 60) return `${s}s ago`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m} min ago`;
  const h = Math.floor(m / 60);
  if (h < 24) return `${h}h ago`;
  const d = Math.floor(h / 24);
  return `${d}d ago`;
}

function esc(str) {
  const div = document.createElement("div");
  div.textContent = String(str ?? "");
  return div.innerHTML;
}

function sleep(ms) {
  return new Promise((r) => setTimeout(r, ms));
}

function hueFromString(str) {
  let h = 0;
  for (let i = 0; i < str.length; i++) h = (h * 31 + str.charCodeAt(i)) % 360;
  return h;
}

function animateBar(barEl, to, duration = 600) {
  return new Promise((resolve) => {
    barEl.style.transition = `width ${duration}ms cubic-bezier(0.22, 1, 0.36, 1)`;
    requestAnimationFrame(() => {
      barEl.style.width = `${to}%`;
    });
    setTimeout(resolve, duration);
  });
}

function animateNumber(el, from, to, duration = 700) {
  const start = performance.now();
  function tick(now) {
    const t = Math.min(1, (now - start) / duration);
    const eased = 1 - Math.pow(1 - t, 3);
    el.textContent = Math.round(from + (to - from) * eased);
    if (t < 1) requestAnimationFrame(tick);
  }
  requestAnimationFrame(tick);
}

/* ============================================================
   Toasts
   ============================================================ */

const TOAST_LIMIT = 3;
const activeToasts = new Map();

function toast(title, { body = "", kind = "", actions = [], sticky = false, dedupe = true } = {}) {
  const wrap = $("#toasts");
  const key = `${kind}|${title}|${body}`;

  // Identical toast already on screen → bump its counter, never stack a copy.
  if (dedupe && !actions.length && activeToasts.has(key)) {
    const rec = activeToasts.get(key);
    rec.count += 1;
    const badge = rec.el.querySelector(".toast-count");
    if (badge) {
      badge.textContent = `×${rec.count}`;
      badge.classList.add("show");
      badge.classList.remove("bump");
      void badge.offsetWidth;
      badge.classList.add("bump");
    }
    rec.restart();
    return rec.dismiss;
  }

  // Keep the stack short: retire the oldest toast when at capacity.
  if (wrap.children.length >= TOAST_LIMIT) {
    const oldest = activeToasts.values().next().value;
    if (oldest) oldest.dismiss(true);
  }

  const el = document.createElement("div");
  el.className = `toast ${kind}`;
  el.innerHTML = `
    <div class="toast-top">
      <strong>${esc(title)}</strong>
      <span class="toast-count"></span>
      <span class="toast-x" title="Dismiss" role="button" aria-label="Dismiss">✕</span>
    </div>
    ${body ? `<p>${esc(body)}</p>` : ""}
    ${actions.length ? `<div class="toast-actions"></div>` : ""}
  `;
  const actionRow = el.querySelector(".toast-actions");
  actions.forEach((a) => {
    const btn = document.createElement("button");
    btn.className = `btn ${a.primary ? "btn-primary" : ""}`;
    btn.textContent = a.label;
    btn.addEventListener("click", () => {
      dismiss(true);
      a.cb && a.cb();
    });
    actionRow.appendChild(btn);
  });
  wrap.appendChild(el);

  const rec = { el, count: 1, timer: null, dismiss, restart: null };

  function startTimer(ms) {
    if (rec.timer) clearTimeout(rec.timer);
    if (sticky || actions.length) return;
    rec.timer = setTimeout(() => dismiss(), ms);
  }
  rec.restart = () => startTimer(4500);

  function dismiss(instant = false) {
    if (!activeToasts.has(key)) return;
    activeToasts.delete(key);
    if (rec.timer) clearTimeout(rec.timer);
    if (instant) {
      el.remove();
    } else {
      el.classList.add("leaving");
      setTimeout(() => el.remove(), 250);
    }
  }

  el.querySelector(".toast-x").addEventListener("click", () => dismiss());
  // Hovering a toast pauses the auto-hide so it can be read in peace.
  el.addEventListener("mouseenter", () => {
    if (rec.timer) clearTimeout(rec.timer);
    rec.timer = null;
  });
  el.addEventListener("mouseleave", () => rec.restart());

  startTimer(kind === "err" ? 8000 : 4500);
  activeToasts.set(key, rec);
  return dismiss;
}

/* One summary toast for a whole batch of tweak results — never N toasts. */
function summarizeTweakResults(states, enabling, fallbackTitle = "") {
  if (!states || !states.length) return;
  const failed = states.filter((s) => s.error);
  const ok = states.filter((s) => !s.error);

  if (!failed.length && ok.length === 1) {
    const def = state.catalog.find((d) => d.id === ok[0].id);
    const t = (def && def.title) || fallbackTitle || "Tweak";
    if (enabling) {
      if (def && def.needs_restart) {
        toast("Restart required", { kind: "good", body: `${t} applied — restart your PC to fully apply it.` });
      } else {
        toast("Applied", { kind: "good", body: `${t} is active and verified on your system.` });
      }
    } else {
      toast("Reverted", { body: `${t} is back to Windows defaults.` });
    }
    return;
  }

  if (!failed.length) {
    const restarts = ok.filter((s) => {
      const d = state.catalog.find((c) => c.id === s.id);
      return d && d.needs_restart;
    }).length;
    if (enabling && restarts) {
      toast("Applied — restart needed", {
        kind: "good",
        body: `${ok.length} optimizations active — ${restarts} need${restarts === 1 ? "s" : ""} a PC restart to fully take effect.`,
      });
    } else {
      toast(enabling ? "Applied" : "Reverted", {
        kind: "good",
        body: `${ok.length} optimization${ok.length === 1 ? "" : "s"} ${enabling ? "active and verified." : "back to Windows defaults."}`,
      });
    }
    return;
  }

  toast("Some tweaks didn't apply", {
    kind: "err",
    body: `${failed.length} of ${states.length} failed — ${failed[0].error}`,
  });
}

/* ============================================================
   Modal
   ============================================================ */

function motionMs(ms) {
  return document.body.classList.contains("no-anim") ? 0 : ms;
}

/* Popups animate OUT the same way they animate in — they used to
   vanish instantly on close. */
function closeWithAnimation(overlay, done) {
  if (!overlay || overlay.classList.contains("hidden")) {
    done && done();
    return;
  }
  if (overlay.classList.contains("closing")) return;
  overlay.classList.add("closing");
  setTimeout(() => {
    overlay.classList.remove("closing");
    overlay.classList.add("hidden");
    done && done();
  }, motionMs(220));
}

function openModal(html) {
  const overlay = $("#modalOverlay");
  const box = $("#modalBox");
  box.innerHTML = `<button class="modal-close" aria-label="Close">✕</button>${html}`;
  overlay.classList.remove("hidden", "closing");
  void overlay.offsetWidth; // restart the open animation cleanly
  box.querySelector(".modal-close").addEventListener("click", closeModal);
  overlay.onclick = (e) => {
    if (e.target === overlay) closeModal();
  };
  document.addEventListener("keydown", escClose);
  return box;
}

function closeModal() {
  document.removeEventListener("keydown", escClose);
  closeWithAnimation($("#modalOverlay"), () => {
    $("#modalBox").innerHTML = "";
  });
}

function escClose(e) {
  if (e.key === "Escape") closeModal();
}

function confirmDialog(title, body, actionLabel = "Remove") {
  return new Promise((resolve) => {
    const box = openModal(`
      <h2>${esc(title)}</h2>
      <p class="modal-detail">${esc(body)}</p>
      <div class="modal-actions">
        <button class="btn" id="confirmCancel">Cancel</button>
        <button class="btn btn-primary" id="confirmOk">${esc(actionLabel)}</button>
      </div>
    `);
    box.querySelector("#confirmCancel").addEventListener("click", () => {
      closeModal();
      resolve(false);
    });
    box.querySelector("#confirmOk").addEventListener("click", () => {
      closeModal();
      resolve(true);
    });
  });
}

/* ============================================================
   Demo mode (when opened in a plain browser, outside Tauri)
   ============================================================ */

const demoSettings = {
  autoMemoryBoost: false,
  autoCleanup: false,
  silentMode: false,
  cleanupIntervalHours: 12,
  launchOnStartup: false,
  reduceAnimations: false,
  gameMode: "balanced",
  theme: "device",
  textSize: "normal",
  tweakView: "recommended",
  tweakSort: "recommended",
  tweakCategory: "all",
  selectedTweaks: [],
  restorePointFirst: false,
  confirmBeforeClean: false,
};

const demoCatalog = [
  { id: "windows_game_mode", category: "fps", title: "Windows Game Mode", description: "Lets Windows prioritise the game you're playing and pause background work.", badge: "safe", needs_admin: false, needs_restart: false, keys: ["HKCU\\Software\\Microsoft\\GameBar"], detail: "Sets AutoGameModeEnabled=1 and AllowAutoGameMode=1 so the foreground game gets CPU and memory priority.", impact: 4, recommended: true, added: 1 },
  { id: "game_dvr_off", category: "fps", title: "Disable Game DVR recording", description: "Stops Windows from silently recording gameplay in the background.", badge: "safe", needs_admin: false, needs_restart: false, keys: ["HKCU\\System\\GameConfigStore", "HKCU\\...\\GameDVR"], detail: "The background clip recorder (Win+G) stops consuming GPU time.", impact: 5, recommended: true, added: 1 },
  { id: "power_plan_high", category: "fps", title: "High performance power plan", description: "Switches Windows to the High Performance plan so the CPU doesn't idle down mid-game.", badge: "safe", needs_admin: false, needs_restart: false, keys: ["powercfg /getactivescheme"], detail: "Applies instantly — no restart needed. Deactivating switches back to Balanced.", impact: 4, recommended: true, added: 1 },
  { id: "mouse_precision_off", category: "fps", title: "Disable mouse acceleration", description: "Turns off 'Enhance pointer precision' for 1:1 mouse movements — essential for aim.", badge: "safe", needs_admin: false, needs_restart: true, keys: ["HKCU\\Control Panel\\Mouse"], detail: "Applies at your next sign-in.", impact: 3, recommended: true, added: 1 },
  { id: "gpu_scheduling", category: "fps", title: "Hardware-accelerated GPU scheduling", description: "Hands GPU scheduling to a dedicated processor for lower latency (restart required).", badge: "advanced", needs_admin: true, needs_restart: true, keys: ["HKLM\\SYSTEM\\CurrentControlSet\\Control\\GraphicsDrivers"], detail: "Needs administrator approval (UAC) and a full restart.", impact: 4, recommended: true, added: 1 },
  { id: "network_throttling", category: "network", title: "Disable network throttling", description: "Stops Windows from capping network traffic while multimedia plays.", badge: "advanced", needs_admin: true, needs_restart: true, keys: ["HKLM\\...\\Multimedia\\SystemProfile"], detail: "Removes the 10 packets/ms cap Windows applies while media plays.", impact: 3, recommended: false, added: 1 },
  { id: "system_responsiveness", category: "network", title: "System responsiveness for games", description: "Reserves fewer CPU cycles for background tasks (20% → 10%).", badge: "advanced", needs_admin: true, needs_restart: true, keys: ["HKLM\\...\\Multimedia\\SystemProfile"], detail: "Gives games more CPU headroom.", impact: 3, recommended: false, added: 1 },
  { id: "games_priority", category: "network", title: "Games task priority", description: "Raises CPU/GPU priority and I/O bandwidth for the 'Games' scheduling class.", badge: "advanced", needs_admin: true, needs_restart: true, keys: ["HKLM\\...\\SystemProfile\\Tasks\\Games"], detail: "Priority=6, Scheduling Category=High, SFIO Priority=High.", impact: 3, recommended: false, added: 1 },
  { id: "nagle_off", category: "network", title: "Disable Nagle's algorithm", description: "Sends small packets immediately instead of batching — can shave ping in some games.", badge: "advanced", needs_admin: true, needs_restart: true, keys: ["HKLM\\SYSTEM\\...\\Tcpip\\Parameters\\Interfaces"], detail: "Effect varies by game; most noticeable in older titles.", impact: 2, recommended: false, added: 1 },
  { id: "animations_off", category: "qol", title: "Reduce window animations", description: "Disables minimise/restore animations and shortens menu delays.", badge: "safe", needs_admin: false, needs_restart: true, keys: ["HKCU\\Control Panel\\Desktop\\WindowMetrics"], detail: "Makes the desktop feel snappier.", impact: 2, recommended: true, added: 1 },
  { id: "startup_delay_off", category: "qol", title: "Remove startup app delay", description: "Removes Windows' staged delay when launching startup apps after sign-in.", badge: "safe", needs_admin: false, needs_restart: false, keys: ["HKCU\\...\\Explorer\\Serialize"], detail: "Your startup apps launch immediately.", impact: 3, recommended: true, added: 1 },
  { id: "background_apps_off", category: "qol", title: "Disable background apps", description: "Stops store apps from running in the background when you're not using them.", badge: "safe", needs_admin: false, needs_restart: true, keys: ["HKCU\\...\\BackgroundAccessApplications"], detail: "More CPU and RAM headroom for games.", impact: 3, recommended: true, added: 1 },
  { id: "advertising_id_off", category: "privacy", title: "Disable advertising ID", description: "Stops Windows from generating an ad-tracking ID for apps.", badge: "safe", needs_admin: false, needs_restart: false, keys: ["HKCU\\...\\AdvertisingInfo"], detail: "No performance impact — just less tracking.", impact: 1, recommended: false, added: 1 },
  { id: "input_personalization_off", category: "privacy", title: "Disable typing personalisation", description: "Stops Windows collecting your typing and inking history in the background.", badge: "safe", needs_admin: false, needs_restart: false, keys: ["HKCU\\InputPersonalization"], detail: "Slightly less background chatter.", impact: 1, recommended: false, added: 1 },
  { id: "tailored_experiences_off", category: "privacy", title: "Disable tailored experiences", description: "Stops Windows using diagnostic data to personalise tips and ads.", badge: "safe", needs_admin: false, needs_restart: false, keys: ["HKCU\\...\\Privacy"], detail: "Instant, no restart.", impact: 1, recommended: false, added: 1 },
  { id: "diagnostic_data_off", category: "privacy", title: "Diagnostic data to minimum", description: "Sets the diagnostic data policy to the lowest level Windows allows.", badge: "advanced", needs_admin: true, needs_restart: false, keys: ["HKLM\\SOFTWARE\\Policies\\Microsoft\\Windows\\DataCollection"], detail: "Needs administrator approval (UAC).", impact: 1, recommended: false, added: 1 },
  { id: "ultimate_performance", category: "fps", title: "Ultimate Performance power plan", description: "Windows' hidden maximum-performance scheme — CPU stays ready, no idle downclocking mid-game.", badge: "advanced", needs_admin: false, needs_restart: false, keys: ["powercfg /setactive (Ultimate Performance)"], detail: "Your previous plan is snapshotted and Reset restores it exactly. Uses more power — best plugged in.", impact: 5, recommended: true, added: 2 },
  { id: "core_parking_off", category: "fps", title: "Disable CPU core parking", description: "Keeps all cores awake so threads never wait for a parked core to wake.", badge: "advanced", needs_admin: false, needs_restart: false, keys: ["powercfg CPMINCORES=100"], detail: "Minimum unparked cores 100% via powercfg; originals snapshotted for Reset.", impact: 4, recommended: false, added: 2 },
  { id: "fso_global_off", category: "fps", title: "Fullscreen optimizations off (global)", description: "Disables the borderless-fullscreen wrapper for every game — lower input latency.", badge: "safe", needs_admin: false, needs_restart: false, keys: ["HKCU\\System\\GameConfigStore"], detail: "GameDVR_FSEBehaviorMode=2 for every game launched after.", impact: 4, recommended: true, added: 2 },
  { id: "win32_priority", category: "fps", title: "Foreground app priority", description: "Gives the app in front (your game) a bigger share of CPU time slices.", badge: "advanced", needs_admin: true, needs_restart: true, keys: ["HKLM\\SYSTEM\\CurrentControlSet\\Control\\PriorityControl"], detail: "Win32PrioritySeparation=38. Needs admin; restart recommended.", impact: 4, recommended: false, added: 2 },
  { id: "visual_effects_performance", category: "qol", title: "Visual effects: performance mode", description: "Turns off shadows, fading and taskbar animation so the desktop feels instant.", badge: "safe", needs_admin: false, needs_restart: true, keys: ["HKCU\\...\\Explorer\\VisualEffects"], detail: "VisualFXSetting=2. Applies at next sign-in.", impact: 3, recommended: true, added: 2 },
  { id: "transparency_off", category: "qol", title: "Disable transparency effects", description: "Stops the acrylic blur behind windows and taskbar — frees GPU time.", badge: "safe", needs_admin: false, needs_restart: false, keys: ["HKCU\\...\\Themes\\Personalize"], detail: "EnableTransparency=0.", impact: 2, recommended: false, added: 2 },
  { id: "gamebar_panel_off", category: "fps", title: "Game Bar startup panel off", description: "Stops the Game Bar panel popping up when a game launches.", badge: "safe", needs_admin: false, needs_restart: false, keys: ["HKCU\\Software\\Microsoft\\GameBar"], detail: "ShowStartupPanel=0. Win+G still works.", impact: 2, recommended: false, added: 2 },
  { id: "usb_selective_suspend_off", category: "network", title: "USB selective suspend off", description: "Stops Windows powering down USB devices — no mouse/keyboard/controller dropouts.", badge: "advanced", needs_admin: false, needs_restart: false, keys: ["powercfg USB selective suspend=0"], detail: "Via powercfg; originals snapshotted for Reset.", impact: 2, recommended: false, added: 2 },
  { id: "pcie_link_state_off", category: "fps", title: "PCIe link state power off", description: "Keeps the GPU's PCIe link at full speed instead of power-saving states.", badge: "advanced", needs_admin: false, needs_restart: false, keys: ["powercfg PCIe ASPM=0"], detail: "Via powercfg; originals snapshotted for Reset.", impact: 2, recommended: false, added: 2 },
  { id: "delivery_optimization_off", category: "network", title: "Delivery Optimization sharing off", description: "Stops your PC uploading Windows Update files to other PCs in the background.", badge: "advanced", needs_admin: true, needs_restart: false, keys: ["HKLM\\SOFTWARE\\Policies\\Microsoft\\Windows\\DeliveryOptimization"], detail: "DODownloadMode=0. Your own updates still download. Needs admin.", impact: 2, recommended: false, added: 2 },
  { id: "sysmain_off", category: "qol", title: "SysMain (Superfetch) off", description: "Stops background preloading that causes disk/CPU spikes — best with an SSD.", badge: "advanced", needs_admin: true, needs_restart: true, keys: ["HKLM\\SYSTEM\\CurrentControlSet\\Services\\SysMain"], detail: "Service start Disabled. Needs admin + restart.", impact: 3, recommended: false, added: 2 },
  { id: "search_indexing_off", category: "qol", title: "Windows Search indexing off", description: "Stops the indexer crawling your drive in the background during games.", badge: "advanced", needs_admin: true, needs_restart: true, keys: ["HKLM\\SYSTEM\\CurrentControlSet\\Services\\WSearch"], detail: "Service start Disabled. Needs admin + restart.", impact: 3, recommended: false, added: 2 },
  { id: "activity_history_off", category: "privacy", title: "Activity history off", description: "Stops Windows recording and uploading your app/file activity timeline.", badge: "advanced", needs_admin: true, needs_restart: false, keys: ["HKLM\\SOFTWARE\\Policies\\Microsoft\\Windows\\System"], detail: "Activity feed/publish/upload policies off. Needs admin.", impact: 1, recommended: false, added: 2 },
  { id: "taskbar_end_task", category: "qol", title: "End task from taskbar", description: "Right-click a taskbar icon to kill a frozen app instantly, no Task Manager trip.", badge: "safe", needs_admin: false, needs_restart: false, keys: ["HKCU\\...\\TaskbarDeveloperSettings"], detail: "TaskbarEndTask=1 (Windows 11).", impact: 1, recommended: false, added: 2 },
  { id: "show_file_extensions", category: "qol", title: "Show file extensions", description: "Always show .exe/.zip/.pdf in Explorer — safer and clearer.", badge: "safe", needs_admin: false, needs_restart: false, keys: ["HKCU\\...\\Explorer\\Advanced"], detail: "HideFileExt=0.", impact: 1, recommended: false, added: 2 },
  { id: "classic_context_menu", category: "qol", title: "Classic right-click menu", description: "Full Windows 10-style context menu in Explorer, no extra 'Show more options' click.", badge: "safe", needs_admin: false, needs_restart: true, keys: ["HKCU\\Software\\Classes\\CLSID\\{86ca1aa0-...}"], detail: "Windows 11 classic menu; Reset removes it.", impact: 1, recommended: false, added: 2 },
];

let demoGames = [
  { id: "steam-1", name: "Cyberpunk 2077", exe_name: "Cyberpunk2077.exe", exe_path: "C:\\Games\\Cyberpunk 2077\\Cyberpunk2077.exe", source: "Steam", running: true, tweaks: { disable_cpu0: false, disable_ecores: false, disable_smt: false, fso_off: false } },
  { id: "steam-2", name: "Rocket League", exe_name: "RocketLeague.exe", exe_path: "C:\\Games\\RocketLeague\\RocketLeague.exe", source: "Steam", running: false, tweaks: { disable_cpu0: false, disable_ecores: false, disable_smt: false, fso_off: false } },
  { id: "epic-1", name: "Fortnite", exe_name: "FortniteClient-Win64-Shipping.exe", exe_path: "C:\\Games\\Fortnite\\FortniteClient-Win64-Shipping.exe", source: "Epic", running: false, tweaks: { disable_cpu0: false, disable_ecores: false, disable_smt: false, fso_off: false } },
  { id: "riot-1", name: "VALORANT", exe_name: "VALORANT-Win64-Shipping.exe", exe_path: "C:\\Games\\VALORANT\\VALORANT-Win64-Shipping.exe", source: "Riot", running: false, tweaks: { disable_cpu0: false, disable_ecores: false, disable_smt: false, fso_off: false } },
];

let demoTweakStates = {}; // fresh install: every optimization OFF

const demoAddPool = ["Elden Ring", "Hades II", "Baldur's Gate 3", "Apex Legends"];

let demoOptimizeState = { applied: false, applied_at: 0, tweak_ids: [] };
let demoOptimizeSnapshot = null;

async function demoInvoke(cmd, args = {}) {
  await sleep(180 + Math.random() * 350);
  switch (cmd) {
    case "load_settings":
      return { ...demoSettings };
    case "save_settings":
      Object.assign(demoSettings, args.newSettings);
      return { ...demoSettings };
    case "get_icons": {
      // Preview has no real exes to extract from: letter fallback.
      const out = {};
      for (const path of args.paths || []) out[path] = null;
      return out;
    }
    case "get_app_info":
      return { name: "Optimakerpro", version: APP_VERSION, os: detectedOs || "windows", arch: "x86_64" };
    case "get_system_info":
      return {
        os_name: platformName(detectedOs || "windows"),
        os_version: "11",
        arch: "x86_64",
        cpu_name: "8-Core Processor",
        cpu_cores: 8,
        cpu_usage: 14 + Math.random() * 30,
        mem_total_bytes: 17_000_000_000,
        mem_used_bytes: (0.42 + Math.random() * 0.25) * 17_000_000_000,
        process_count: 214,
        uptime_secs: 3600 * (6 + Math.random()),
        disks: [{ mount: "C:\\", total_bytes: 1_000_000_000_000, free_bytes: 310_000_000_000 }],
      };
    case "top_processes":
      return [
        { name: "Cyberpunk2077.exe", memory_bytes: 3_140_000_000, instances: 1, exe_path: "C:\\Games\\Cyberpunk 2077\\Cyberpunk2077.exe", mem_share_pct: 18.5 },
        { name: "chrome.exe", memory_bytes: 2_140_000_000, instances: 12, exe_path: "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe", mem_share_pct: 12.6 },
        { name: "msedge.exe", memory_bytes: 1_510_000_000, instances: 6, exe_path: "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe", mem_share_pct: 8.9 },
        { name: "code.exe", memory_bytes: 980_000_000, instances: 4, exe_path: "C:\\Users\\you\\AppData\\Local\\Programs\\Microsoft VS Code\\Code.exe", mem_share_pct: 5.8 },
        { name: "discord.exe", memory_bytes: 640_000_000, instances: 3, exe_path: "C:\\Users\\you\\AppData\\Local\\Discord\\Discord.exe", mem_share_pct: 3.8 },
        { name: "explorer.exe", memory_bytes: 310_000_000, instances: 1, exe_path: "C:\\Windows\\explorer.exe", mem_share_pct: 1.8 },
        { name: "steam.exe", memory_bytes: 290_000_000, instances: 2, exe_path: "C:\\Program Files (x86)\\Steam\\steam.exe", mem_share_pct: 1.7 },
        { name: "spotify.exe", memory_bytes: 180_000_000, instances: 2, exe_path: "C:\\Users\\you\\AppData\\Roaming\\Spotify\\Spotify.exe", mem_share_pct: 1.1 },
      ];
    case "scan_junk":
      return { cancelled: false, items: [
        { id: "user_temp", label: "Temporary files", description: "Leftovers from apps and installers in your user temp folder", size_bytes: 1_930_000_000, file_count: 4812 },
        { id: "windows_temp", label: "Windows temp", description: "System temp files that are safe to remove", size_bytes: 240_000_000, file_count: 310 },
        { id: "update_cache", label: "Windows Update leftovers", description: "Old downloaded update packages", size_bytes: 780_000_000, file_count: 96 },
        { id: "browser_cache", label: "Browser caches", description: "Cached pages and images from Chrome, Edge and Firefox", size_bytes: 1_120_000_000, file_count: 9200 },
        { id: "shader_cache", label: "Shader & DirectX cache", description: "Compiled GPU/DirectX shader caches that rebuild themselves as needed", size_bytes: 90_000_000, file_count: 88 },
        { id: "thumbnails", label: "Thumbnail cache", description: "Cached image previews for File Explorer", size_bytes: 30_000_000, file_count: 12 },
        { id: "delivery_optimization", label: "Delivery Optimization cache", description: "Update files Windows keeps to share with other PCs on your network", size_bytes: 410_000_000, file_count: 64, recent_bytes: 12_000_000, recent_count: 3 },
        { id: "error_reports", label: "Windows Error Reporting", description: "Crash reports Windows queued or archived after apps failed", size_bytes: 18_000_000, file_count: 41 },
        { id: "windows_logs", label: "Old Windows logs", description: "Setup and servicing log files older than an hour (may need admin)", size_bytes: 96_000_000, file_count: 210 },
        { id: "recycle_bin", label: "Recycle Bin", description: "Everything currently in the Recycle Bin. Emptying it is permanent.", size_bytes: 640_000_000, file_count: 128 },
        { id: "crash_dumps", label: "Crash dumps & memory dumps", description: "Dumps collected when apps or Windows crashed", size_bytes: 0, file_count: 0, error: "Folder not found on this PC — nothing to scan." },
      ].map((i) => ({ recent_bytes: 0, recent_count: 0, unreadable: 0, truncated: false, error: null, ...i })) };
    case "clean_junk": {
      const ids = args.ids || [];
      for (let i = 0; i < ids.length; i++) await sleep(350);
      const chosen = (state.junk || []).filter((i) => ids.includes(i.id));
      const total = chosen.reduce((a, b) => a + b.size_bytes, 0);
      return {
        freed_bytes: total, removed_files: chosen.reduce((a, b) => a + b.file_count, 0), skipped: 2, cancelled: false,
        categories: chosen.map((i) => ({ id: i.id, freed_bytes: i.size_bytes, removed_files: i.file_count, skipped: 0, error: null })),
      };
    }
    case "boost_memory":
      return { trimmed_processes: 9, freed_bytes: 742_000_000, message: "Trimmed 9 processes" };
    case "list_startup":
      return [
        { location: "HKCU", name: "OneDrive", command: 'C:\\Users\\you\\AppData\\OneDrive.exe /background', enabled: true },
        { location: "HKCU", name: "Discord", command: 'C:\\Users\\you\\AppData\\Discord.exe', enabled: false },
        { location: "Startup folder", name: "Steam.lnk", command: 'C:\\Users\\you\\AppData\\Roaming\\Microsoft\\Windows\\Start Menu\\Programs\\Startup\\Steam.lnk', enabled: true },
        { location: "HKLM", name: "SecurityHealth", command: 'C:\\Windows\\System32\\SecurityHealthSystray.exe', enabled: true },
      ];
    case "remove_startup_item":
    case "set_startup_enabled":
    case "cancel_scan":
      return null;
    case "create_restore_point":
      return "Preview only — the real app creates a Windows restore point here.";
    case "flush_dns":
      return "Preview only — the real app flushes the DNS cache here.";
    case "empty_recycle_bin":
      return { freedBytes: 640_000_000, removedFiles: 128 };
    case "open_storage_settings":
      return "Preview only — the real app opens Windows Storage settings here.";
    case "open_download_page":
      return "Preview only — the real app opens the GitHub releases page here.";
    case "save_report":
      return "Preview only — no file was saved.";
    case "check_for_updates":
      return {
        current_version: APP_VERSION,
        available: false,
        version: null,
        notes: "Clear live system status, platform-aware controls, and a refreshed dashboard.",
        download_size: 0,
        message: "You're on the latest version (preview data).",
        installable: false, source: "github",
        download_url: "https://github.com/Makerxm800/Optimakerpro/releases/latest",
      };
    case "get_tweak_catalog":
      return demoCatalog;
    case "get_tweak_states":
      return demoCatalog.map((d) => ({ id: d.id, active: !!demoTweakStates[d.id], error: null }));
    case "set_tweaks": {
      const ids = args.ids || [];
      const enabled = !!args.enabled;
      for (const id of ids) demoTweakStates[id] = enabled;
      // Mirror the backend: only the requested ids come back, and the mock
      // NEVER fires UI notifications (the real command doesn't either).
      return ids.map((id) => ({ id, active: !!demoTweakStates[id], error: null }));
    }
    case "set_game_mode": {
      const presets = {
        balanced: ["windows_game_mode", "game_dvr_off", "fso_global_off"],
        performance: ["windows_game_mode", "game_dvr_off", "fso_global_off", "ultimate_performance", "startup_delay_off", "background_apps_off", "visual_effects_performance"],
      };
      if (args.mode === "custom") {
        // Custom touches nothing (mirrors the backend no-op).
        return demoCatalog.map((d) => ({ id: d.id, active: !!demoTweakStates[d.id], error: null }));
      }
      const ids = presets[args.mode];
      if (!ids) throw new Error(`Unknown mode: ${args.mode}`);
      // A preset only turns its own tweaks on (mirrors the backend) and
      // returns the full state so every card can sync.
      for (const id of ids) demoTweakStates[id] = true;
      return demoCatalog.map((d) => ({ id: d.id, active: !!demoTweakStates[d.id], error: null }));
    }
    case "get_core_topology":
      return { cores: 8, logical: 16, e_cores: 0, smt: true };
    case "list_games":
      return demoGames;
    case "add_game_from_path": {
      const name = demoAddPool.pop() || "New Game";
      const g = { id: `manual-${Date.now()}`, name, exe_name: `${name.replace(/[^a-z]/gi, "")}.exe`, source: "Manual", running: false, tweaks: { disable_cpu0: false, disable_ecores: false, disable_smt: false, fso_off: false } };
      demoGames.push(g);
      return g;
    }
    case "remove_game": {
      demoGames = demoGames.filter((g) => g.id !== args.id);
      return null;
    }
    case "set_game_tweak": {
      const g = demoGames.find((x) => x.id === args.gameId);
      if (g && g.tweaks[args.tweak] !== undefined) g.tweaks[args.tweak] = !!args.enabled;
      return g ? g.tweaks : null;
    }
    case "boost_game":
      return "Game pinned to the selected cores (preview data)";
    case "get_optimize_state":
      return { ...demoOptimizeState };
    case "apply_optimization": {
      const ids = (args.ids || []).filter((id) => demoCatalog.some((d) => d.id === id));
      if (!ids.length) throw new Error("Nothing selected to optimize");
      if (demoOptimizeState.applied && ids.every((id) => demoOptimizeState.tweak_ids.includes(id))) {
        throw new Error("Optimization is already on — press Reset first if you want to redo it");
      }
      if (!demoOptimizeSnapshot) demoOptimizeSnapshot = { ...demoTweakStates };
      for (const id of ids) demoTweakStates[id] = true;
      demoOptimizeState = {
        applied: true,
        applied_at: Math.floor(Date.now() / 1000),
        tweak_ids: Array.from(new Set([...demoOptimizeState.tweak_ids, ...ids])),
      };
      return {
        state: { ...demoOptimizeState },
        results: ids.map((id) => ({ id, active: true, error: null })),
      };
    }
    case "reset_optimization": {
      if (!demoOptimizeState.applied) throw new Error("Optimization is not on — nothing to reset");
      const restored = demoOptimizeState.tweak_ids.length;
      if (demoOptimizeSnapshot) demoTweakStates = { ...demoOptimizeSnapshot };
      demoOptimizeSnapshot = null;
      demoOptimizeState = { applied: false, applied_at: 0, tweak_ids: [] };
      return { state: { ...demoOptimizeState }, restored, failures: [] };
    }
    default:
      return null;
  }
}

/* ============================================================
   Navigation
   ============================================================ */

const PAGE_TITLES = {
  dashboard: "Dashboard",
  cleanup: "Cleanup",
  performance: "Performance",
  game: "Game Mode",
  settings: "Settings",
};

function setPage(page) {
  state.page = page;
  $$(".nav-item").forEach((b) => b.classList.toggle("active", b.dataset.page === page));
  $$(".page").forEach((p) => p.classList.toggle("active", p.id === `page-${page}`));
  $("#pageTitle").textContent = PAGE_TITLES[page] || "Optimakerpro";
  // Each page starts at its top — keeping the previous page's scroll
  // offset could land the user on blank space below a shorter page.
  const content = document.querySelector(".content");
  if (content) content.scrollTop = 0;
  if (page === "performance") {
    renderPerformanceStats(); // from the last snapshot, no waiting for a poll
    refreshPerformancePage();
  }
  if (page === "game" && state.platform.id === "windows") refreshGameData();
}

/* ============================================================
   Settings overlay (centered modal with sidebar navigation)
   ============================================================ */

function openSettings() {
  const overlay = $("#settingsOverlay");
  if (!overlay) return;
  state.settingsOpen = true;
  overlay.classList.remove("hidden", "closing");
  void overlay.offsetWidth;
  const search = $("#settingsSearch");
  if (search) setTimeout(() => search.focus(), 80);
}

function closeSettings() {
  const overlay = $("#settingsOverlay");
  if (!overlay) return;
  state.settingsOpen = false;
  closeWithAnimation(overlay);
  const search = $("#settingsSearch");
  if (search) search.value = "";
  applySettingsSearch("");
}

/* Search filters rows across every section; clearing returns to the
   currently selected section. */
function applySettingsSearch(query) {
  const q = (query || "").trim().toLowerCase();
  const active = state.settingsSection || "general";
  $$("#settingsContent .settings-pane").forEach((pane) => {
    const rows = Array.from(pane.querySelectorAll(".setting-row, .muted, .mini-progress, .settings-actions, .update-note, .about-body, .platform-support-list"));
    if (!q) {
      pane.classList.toggle("hidden", pane.dataset.pane !== active);
      rows.forEach((r) => r.classList.remove("hidden"));
      return;
    }
    let visible = 0;
    rows.forEach((row) => {
      const match = row.textContent.toLowerCase().includes(q);
      row.classList.toggle("hidden", !match);
      if (match) visible++;
    });
    pane.classList.toggle("hidden", visible === 0);
  });
}

/* ============================================================
   Settings
   ============================================================ */

async function loadSettings() {
  try {
    // Bounded: a hung settings read must never leave toggles dead.
    state.settings = await withTimeout(invoke("load_settings"), 6000);
    if (!state.settings || typeof state.settings !== "object") throw new Error("bad settings");
  } catch {
    state.settings = { ...demoSettings };
  }
  try { syncSettingUI(); } catch (e) { console.error("syncSettingUI failed", e); }
}

let savedIndicatorTimer = null;
function showSaved(text, kind = "") {
  const el = $("#savedIndicator");
  if (!el) return;
  el.textContent = text;
  el.className = `saved-indicator show ${kind}`;
  clearTimeout(savedIndicatorTimer);
  if (text) {
    savedIndicatorTimer = setTimeout(() => el.classList.remove("show"), 2200);
  }
}

function persistSettings() {
  const payload = { newSettings: state.settings };
  showSaved("Saving…");
  return invoke("save_settings", payload)
    .then((saved) => {
      if (saved && typeof saved === "object") state.settings = { ...state.settings, ...saved };
      showSaved("Saved ✓", "good");
      return true;
    })
    .catch((e) => {
      showSaved("Couldn't save", "err");
      toast("Couldn't save settings", { body: String(e), kind: "err" });
      return false;
    });
}

/* Theme: light / dark / device (device follows the OS live). */
function applyTheme() {
  const setting = state.settings?.theme || "device";
  const prefersDark =
    typeof window !== "undefined" && window.matchMedia
      ? window.matchMedia("(prefers-color-scheme: dark)").matches
      : true;
  const resolved = window.OPMLogic
    ? window.OPMLogic.resolveTheme(setting, prefersDark)
    : setting === "light"
      ? "light"
      : "dark";
  document.documentElement.dataset.theme = resolved;
  document.body.classList.toggle("theme-light", resolved === "light");
  $$("#themeTabs .theme-tab").forEach((t) =>
    t.classList.toggle("active", t.dataset.theme === setting)
  );
  const textSize = state.settings?.textSize || "normal";
  document.documentElement.dataset.textSize = textSize;
  const sel = $("#textSize");
  if (sel) sel.value = textSize;
}

/* Every switch gets a visible On/Off word — state must never be
   guessable only from a dim track in dark mode. */
function ensureSwitchLabel(sw, on) {
  let label = sw.nextElementSibling;
  if (!label || !label.classList.contains("switch-state")) {
    label = document.createElement("span");
    label.className = "switch-state";
    sw.after(label);
  }
  label.textContent = on ? "On" : "Off";
}

function syncSettingUI() {
  const s = state.settings;
  $$(".switch[data-setting]").forEach((sw) => {
    const windowsOnly = ["autoMemoryBoost", "launchOnStartup"].includes(sw.dataset.setting);
    // Disabled until settings actually load — toggling early used to crash.
    sw.disabled = !s || (windowsOnly && state.platform.id !== "windows");
    if (!s) return;
    const on = !!s[sw.dataset.setting] && !sw.disabled;
    sw.setAttribute("aria-checked", String(on));
    ensureSwitchLabel(sw, on);
  });
  if (!s) return;
  $("#silentChip").classList.toggle("on", !!s.silentMode);
  syncModePills();
  $("#cleanupInterval").value = String(s.cleanupIntervalHours);
  document.body.classList.toggle("no-anim", !!s.reduceAnimations);
  state.tweakView = s.tweakView || "recommended";
  state.tweakSort = s.tweakSort || "recommended";
  state.gameCat = s.tweakCategory || "all";
  $$("#viewTabs .view-tab").forEach((t) =>
    t.classList.toggle("active", t.dataset.view === state.tweakView)
  );
  $$("#catTabs .cat-tab").forEach((t) =>
    t.classList.toggle("active", t.dataset.cat === state.gameCat)
  );
  const sortSel = $("#tweakSort");
  if (sortSel) sortSel.value = state.tweakSort;
  const restoreCheck = $("#restorePointCheck");
  if (restoreCheck) restoreCheck.checked = !!s.restorePointFirst;
  applyTheme();
}

async function toggleSetting(key) {
  if (!state.settings || state.busySettings.has(key)) return;
  state.busySettings.add(key);
  try {
    await toggleSettingInner(key);
  } finally {
    state.busySettings.delete(key);
  }
}

async function toggleSettingInner(key) {
  if (!state.settings) return;
  if ((key === "autoMemoryBoost" || key === "launchOnStartup") && state.platform.id !== "windows") return;
  state.settings[key] = !state.settings[key];
  syncSettingUI();
  const saved = await persistSettings();
  if (!saved) {
    // Honest UI: if the save failed, the toggle goes back — no fake success.
    state.settings[key] = !state.settings[key];
    syncSettingUI();
    return;
  }
  const names = {
    autoMemoryBoost: "Auto Memory Boost",
    autoCleanup: "Auto Cleanup",
    silentMode: "Silent / Game Mode",
    launchOnStartup: "Launch on startup",
    reduceAnimations: "Reduce animations",
    confirmBeforeClean: "Ask before cleaning",
    restorePointFirst: "Restore point before Optimize",
  };
  toast(`${names[key] || key} ${state.settings[key] ? "enabled" : "disabled"}`, {
    kind: state.settings[key] ? "good" : "",
    body: key === "silentMode" && state.settings[key] ? "Background activity, stats polling and notifications are paused." : "",
  });
}

/* ============================================================
   Dashboard
   ============================================================ */

const RING_CIRCUMFERENCE = 527.79;

function computeScore(snap) {
  const result = window.OPMLogic.computeHealthScore(snap, state.junk);
  return result ? result.score : null;
}

let lastScore = 50;

function renderStats() {
  const snap = state.snapshot;
  if (!snap) return;
  const memPct = snap.mem_total_bytes ? (snap.mem_used_bytes / snap.mem_total_bytes) * 100 : 0;

  $("#statMem").textContent = `${Math.round(memPct)}%`;
  $("#statMemSub").textContent = `${fmtGB(snap.mem_used_bytes)} of ${fmtGB(snap.mem_total_bytes)} used`;
  $("#statCpu").textContent = `${Math.round(snap.cpu_usage)}%`;
  $("#statCpuSub").textContent = `${snap.cpu_name} · ${snap.cpu_cores} cores`;

  const mainDisk = (snap.disks || []).slice().sort((a, b) => b.total_bytes - a.total_bytes)[0];
  if (!mainDisk) {
    $("#statDisk").textContent = "—";
    $("#statDiskSub").textContent = "Disk info unavailable right now";
  }
  if (mainDisk) {
    const freePct = Math.round((mainDisk.free_bytes / mainDisk.total_bytes) * 100);
    $("#statDisk").textContent = `${freePct}% free`;
    $("#statDiskSub").textContent = `${fmtGB(mainDisk.free_bytes)} free of ${fmtGB(mainDisk.total_bytes)} on ${mainDisk.mount}`;
  }

  const score = computeScore(snap);
  if (score !== null) {
    const arc = $("#scoreArc");
    arc.style.strokeDashoffset = String(RING_CIRCUMFERENCE * (1 - score / 100));
    animateNumber($("#scoreValue"), lastScore, score, 700);
    lastScore = score;
    const headline =
      score >= 85 ? "Excellent" :
      score >= 70 ? "All good" :
      score >= 50 ? "Fair — a cleanup would help" :
      "Needs attention";
    $("#scoreHeadline").textContent = headline;
    const scored = window.OPMLogic.computeHealthScore(snap, state.junk);
    $("#scoreSub").textContent =
      `${snap.os_name} ${snap.os_version} · running for ${Math.floor(snap.uptime_secs / 3600)}h · score from ${scored.factors.join(", ")}`;
  }
}

function withTimeout(promise, ms) {
  return Promise.race([
    Promise.resolve(promise),
    new Promise((_, reject) => setTimeout(() => reject(new Error("timeout")), ms)),
  ]);
}

async function pollStats() {
  if (state.statsPolling) return;
  if (state.settings?.silentMode && state.snapshot) {
    // Silent mode really pauses background work, including this poll.
    clearTimeout(state.statsTimer);
    state.statsTimer = setTimeout(pollStats, 30000);
    return;
  }
  state.statsPolling = true;
  if (!state.snapshot) {
    setStatsStatus("Connecting to the system monitor…", false, "checking");
  }
  try {
    const snapshot = await withTimeout(invoke("get_system_info"), 6000);
    // Partial snapshots are fine: real memory + cores are enough to
    // render. Disks may be empty and process_count may be 0 when those
    // slower probes timed out in the backend — shown honestly as —.
    if (!snapshot || !Number.isFinite(snapshot.mem_total_bytes) || snapshot.mem_total_bytes <= 0 ||
        !Number.isFinite(snapshot.cpu_cores) || snapshot.cpu_cores <= 0) {
      throw new Error("The system monitor returned incomplete data.");
    }
    if (!Array.isArray(snapshot.disks)) snapshot.disks = [];
    if (!Number.isFinite(snapshot.process_count)) snapshot.process_count = 0;
    state.snapshot = snapshot;
    state.statsUpdatedAt = Date.now();
    renderStats();
    if (state.page === "performance") {
      renderPerformanceStats();
    }
    const clock = new Date(state.statsUpdatedAt).toLocaleTimeString([], { hour: "numeric", minute: "2-digit" });
    setStatsStatus(`${isTauri ? "Live system data" : "Preview data"} · Updated ${clock}`, false, isTauri ? "ready" : "preview");
  } catch (error) {
    const detail = String(error?.message || error || "Unknown system monitor error").trim();
    setStatsStatus(state.snapshot ? `Refresh failed. Showing the last successful reading. ${detail}` : `Could not load system information. ${detail}`, true, "error");
    if (!state.snapshot) {
      $("#scoreHeadline").textContent = "System stats are unavailable";
      $("#scoreSub").textContent = "Check that the app has permission to read system information, then try again.";
    }
  } finally {
    state.statsPolling = false;
    clearTimeout(state.statsTimer);
    state.statsTimer = setTimeout(pollStats, state.snapshot ? 12000 : 5000);
  }
}

function setStatsStatus(message, error = false, phase) {
  state.systemCheck = phase || (error ? "error" : state.snapshot ? "ready" : "checking");
  const status = $("#statsStatus");
  if (status) {
    status.textContent = message;
    status.classList.toggle("error", error);
  }
  const retry = $("#retryStatsBtn");
  if (retry) retry.classList.toggle("hidden", !error);
  const pill = $("#platformPill");
  const label = $("#platformLabel");
  if (pill) {
    pill.classList.remove("is-checking", "is-error", "is-ready", "is-preview");
    pill.classList.add(`is-${state.systemCheck}`);
    pill.title = state.systemCheck === "ready" ? "System check complete" :
      state.systemCheck === "error" ? "System check failed" :
      state.systemCheck === "preview" ? "Preview data; no system check was run" : "Checking system information";
  }
  if (label) {
    label.textContent = state.systemCheck === "checking" ? "Checking system" :
      state.systemCheck === "error" ? "System check failed" :
      state.systemCheck === "preview" ? "Preview data" :
      `${state.platform.label}${state.platform.arch ? ` · ${state.platform.arch}` : ""}`;
  }
}

function renderPerformanceStats() {
  const snap = state.snapshot;
  if (!snap) return;
  const memoryPct = Math.round((snap.mem_used_bytes / Math.max(1, snap.mem_total_bytes)) * 100);
  $("#memPercent").textContent = `${memoryPct}%`;
  $("#memBar").style.width = `${memoryPct}%`;
  $("#memDetail").textContent = `${fmtGB(snap.mem_used_bytes)} used · ${fmtGB(Math.max(0, snap.mem_total_bytes - snap.mem_used_bytes))} available`;
  $("#cpuPercent").textContent = `${Math.round(snap.cpu_usage)}%`;
  $("#cpuBar").style.width = `${snap.cpu_usage}%`;
  $("#cpuDetail").textContent = snap.cpu_name;
  $("#cpuCores").textContent = snap.cpu_cores;
  $("#procCount").textContent = snap.process_count > 0 ? snap.process_count : "—";
  $("#uptimeVal").textContent = `${Math.floor(snap.uptime_secs / 3600)}h`;
}

function pushActivity({ icon = "good", title, sub }) {
  state.activity.unshift({ icon, title, sub: sub || timeAgo(Date.now()), at: Date.now() });
  state.activity = state.activity.slice(0, 8);
  renderActivity();
}

function renderActivity() {
  const list = $("#activityList");
  const items = [];
  state.history.cleans.slice(0, 6).forEach((c) =>
    items.push({ icon: "good", title: `Freed ${fmtBytes(c.freed)}`, sub: `Junk cleanup · ${timeAgo(c.at)}`, at: c.at })
  );
  state.history.boosts.slice(0, 6).forEach((b) =>
    items.push({ icon: "warn", title: `Freed ${fmtBytes(b.freed)} of memory`, sub: `Memory boost · ${timeAgo(b.at)}`, at: b.at })
  );
  state.activity.forEach((a) => items.push(a));
  items.sort((a, b) => b.at - a.at);
  const top = items.slice(0, 8);
  if (!top.length) {
    list.innerHTML = `<li class="activity-empty">Nothing yet — cleanups, boosts and game sessions will show up here.</li>`;
    return;
  }
  list.innerHTML = top
    .map(
      (i) => `
    <li>
      <span class="act-icon ${i.icon}">
        <svg viewBox="0 0 24 24"><polyline points="20 6 9 17 4 12"/></svg>
      </span>
      <div class="act-body"><strong>${esc(i.title)}</strong><span>${esc(i.sub)}</span></div>
    </li>`
    )
    .join("");
}

/* ============================================================
   Scan-first flow + one Optimize/Reset toggle
   ============================================================ */

function selectedOptIds() {
  return $$("#optList input[type=checkbox]:checked").map((cb) => cb.dataset.id);
}

function renderOptimizeToggle() {
  const btn = $("#optimizeToggleBtn");
  const label = $("#optimizeToggleLabel");
  const hint = $("#flowHint");
  if (!btn) return;
  const applied = !!state.optimize.applied;
  btn.classList.toggle("is-on", applied);
  btn.setAttribute("aria-pressed", String(applied));
  label.textContent = applied ? "Reset optimization" : "Optimize";
  if (state.platform.id !== "windows") {
    btn.disabled = true;
    hint.textContent =
      "System optimizations are Windows-only. Junk cleanup and live monitoring work here — use Cleanup for a permanent sweep.";
    return;
  }
  if (applied) {
    btn.disabled = false;
    const when = state.optimize.applied_at
      ? ` since ${new Date(state.optimize.applied_at * 1000).toLocaleString([], { month: "short", day: "numeric", hour: "numeric", minute: "2-digit" })}`
      : "";
    hint.innerHTML = `<strong>Optimization is ON</strong>${esc(when)} — ${state.optimize.tweak_ids.length} optimizations applied. Press Reset to restore your original settings exactly.`;
    return;
  }
  const ready = !!state.scannedAt && selectedOptIds().length > 0;
  btn.disabled = !ready;
  hint.textContent = !state.scannedAt
    ? "Scan first — nothing runs until you ask. Then one press applies the optimizations; press again to reset everything back."
    : selectedOptIds().length
      ? `${selectedOptIds().length} optimizations selected below. One press applies them once; your originals are saved for Reset.`
      : "Scan complete. Tick the optimizations you want below — your ticks are saved. Nothing is on until you press Optimize.";
}

function renderFindings() {
  const card = $("#findingsCard");
  if (!card || !state.scannedAt) return;
  card.classList.remove("hidden");
  $("#findingsWhen").textContent = state.optimize.applied
    ? `Scanned ${timeAgo(state.scannedAt)} · optimization is on`
    : `Scanned ${timeAgo(state.scannedAt)} · nothing was changed yet`;
  const junk = state.junk || [];
  const totals = window.OPMLogic.junkTotals(junk);
  $("#findingsJunk").textContent = totals.size ? `${fmtBytes(totals.size)} junk` : "No junk";
  const recentNote = totals.recentFiles
    ? ` Another ${fmtBytes(totals.recentSize)} in ${totals.recentFiles} files is younger than an hour and was left alone.`
    : "";
  const failedNote = totals.failed
    ? ` ${totals.failed} categor${totals.failed === 1 ? "y" : "ies"} could not be scanned (see Cleanup for the reason).`
    : "";
  $("#findingsJunkText").textContent =
    (totals.size
      ? `${fmtBytes(totals.size)} in ${totals.files} files across ${totals.withJunk} categories. Deleting junk is permanent and separate — review it in Cleanup.`
      : "No junk old enough to delete was found. Deleting junk is permanent and separate from Optimize.") +
    recentNote + failedNote;
  const errBox = $("#scanErrors");
  if (errBox) {
    if (state.scanErrors && state.scanErrors.length) {
      errBox.classList.remove("hidden");
      errBox.innerHTML = `<strong>Part of the scan failed:</strong> ${state.scanErrors.map((e) => esc(e.error)).join(" ")}`;
    } else {
      errBox.classList.add("hidden");
      errBox.innerHTML = "";
    }
  }
  const restoreRow = $("#restoreRow");
  if (restoreRow) {
    restoreRow.classList.toggle(
      "hidden",
      state.platform.id !== "windows" || state.optimize.applied
    );
  }

  const list = $("#optList");
  const title = $("#findingsOptTitle");
  if (state.platform.id !== "windows") {
    title.textContent = "Optimizations";
    list.innerHTML = `<li class="list-empty">Windows system optimizations aren't available on this platform.</li>`;
    renderOptimizeToggle();
    return;
  }
  if (state.optimize.applied) {
    title.textContent = "Optimization is ON";
    const appliedDefs = state.catalog.filter((d) => state.optimize.tweak_ids.includes(d.id));
    list.innerHTML = appliedDefs
      .map(
        (d) => `
      <li class="opt-row is-active">
        <span class="opt-check-on">✓</span>
        <span class="opt-text"><strong>${esc(d.title)}</strong><span>${esc(categoryLabel(d.category))}</span></span>
        <span class="badge ${d.badge}">${d.badge === "safe" ? "Safe" : "Advanced"}</span>
      </li>`
      )
      .join("");
    renderOptimizeToggle();
    return;
  }
  const pending = window.OPMLogic.sortTweaks(
    state.catalog.filter((d) => !state.tweakStates[d.id]?.active),
    { view: "all", sort: "recommended", category: "all" }
  );
  const savedSelection = new Set(state.settings?.selectedTweaks || []);
  const already = state.catalog.length - pending.length;
  title.textContent = pending.length
    ? `Optimizations ready to apply${already ? ` · ${already} already active` : ""}`
    : "All optimizations already active";
  if (!pending.length) {
    list.innerHTML = `<li class="list-empty">Every optimization in the catalog is already on. Nothing to apply.</li>`;
  } else {
    list.innerHTML = pending
      .map(
        (d) => `
      <li>
        <label class="opt-row">
          <input type="checkbox" data-id="${esc(d.id)}" ${savedSelection.has(d.id) ? "checked" : ""} aria-label="Include ${esc(d.title)}" />
          <span class="opt-text"><strong>${esc(d.title)}</strong><span>${esc(categoryLabel(d.category))}${d.needs_admin ? " · admin" : ""}${d.needs_restart ? " · restart" : ""}</span></span>
          <span class="badge ${d.badge}">${d.badge === "safe" ? "Safe" : "Advanced"}</span>
        </label>
      </li>`
      )
      .join("");
    list.querySelectorAll('input[type="checkbox"]').forEach((cb) =>
      cb.addEventListener("change", () => {
        // Every tick is saved and restored exactly after restart.
        // Fresh install: nothing ticked until the user chooses.
        if (state.settings) {
          state.settings.selectedTweaks = selectedOptIds();
          persistSettings();
        }
        renderOptimizeToggle();
      })
    );
  }
  renderOptimizeToggle();
}

/* One scan, shared by Dashboard and Cleanup. Junk, tweak catalog and
   tweak states are independent parts: each can fail or be cancelled
   without taking the others down. Previously all three shared one
   try block, so a slow/failing tweak-state read marked the whole
   scan "failed", Optimize never enabled, and junk results vanished. */
async function runScan() {
  if (state.scanning) return;
  state.scanning = true;
  state.scanErrors = [];
  state.scanCancelled = false;
  const dashBtn = $("#scanDashBtn");
  const cleanScanBtn = $("#scanBtn");
  const cancelBtn = $("#cancelScanBtn");
  const wrap = $("#optimizeProgress");
  const bar = $("#optimizeBar");
  const label = $("#optimizeStatus");
  const scanWrap = $("#scanProgress");
  const scanBar = $("#scanBar");
  const scanLabel = $("#scanStatus");
  dashBtn?.classList.add("busy");
  cleanScanBtn?.classList.add("busy");
  cancelBtn?.classList.remove("hidden");
  wrap.classList.remove("hidden");
  scanWrap.classList.remove("hidden");
  bar.classList.add("indeterminate");
  scanBar.classList.add("indeterminate");
  bar.style.width = "0%";
  scanBar.style.width = "0%";
  label.textContent = "Scanning…";
  scanLabel.textContent = "Scanning temp folders and caches…";
  $("#cleanSummary").classList.add("hidden");

  const parts = {
    junk: { ok: false },
    catalog: { ok: state.platform.id !== "windows" || state.catalogLoaded },
    states: { ok: state.platform.id !== "windows" },
  };

  // Part 1: junk categories (streamed per category via scan-category).
  try {
    const result = await invoke("scan_junk");
    const items = Array.isArray(result) ? result : result.items || [];
    state.junk = items;
    state.scanCancelled = !!(result && result.cancelled);
    parts.junk = { ok: true };
    renderCleanList();
    const totals = window.OPMLogic.junkTotals(items);
    $("#statJunk").textContent = fmtBytes(totals.size);
    $("#statJunkSub").textContent =
      `${totals.files} files found` +
      (totals.recentFiles ? ` · ${fmtBytes(totals.recentSize)} too recent` : "");
  } catch (e) {
    parts.junk = { ok: false, error: String(e) };
  }

  // Part 2: optimization catalog + current states (Windows only),
  // each with its own timeout so a hung registry/powercfg read can
  // never stall the whole scan.
  if (state.platform.id === "windows") {
    label.textContent = "Checking current optimization states…";
    if (!state.catalogLoaded) {
      try {
        state.catalog = await withTimeout(invoke("get_tweak_catalog"), 15000);
        state.catalogLoaded = true;
        parts.catalog = { ok: true };
      } catch (e) {
        parts.catalog = { ok: false, error: String(e?.message || e) };
      }
    }
    try {
      const states = await withTimeout(invoke("get_tweak_states"), 20000);
      state.tweakStates = Object.fromEntries(states.map((x) => [x.id, x]));
      parts.states = { ok: true };
    } catch (e) {
      parts.states = {
        ok: false,
        error: `Could not read current optimization states (${String(e?.message || e)}). Junk results above are still valid — try Scan again.`,
      };
    }
  }

  const summary = window.OPMLogic.summarizeScanParts(parts);
  state.scanErrors = summary.errors;
  if (summary.anyOk) {
    state.scannedAt = Date.now();
  }

  const totals = window.OPMLogic.junkTotals(state.junk || []);
  if (!summary.anyOk) {
    toast("Scan failed", {
      body: summary.errors.map((e) => e.error).join(" "),
      kind: "err",
    });
    label.textContent = "Scan failed — see the error below";
    scanLabel.textContent = "Scan failed";
  } else if (state.scanCancelled) {
    label.textContent = `Scan cancelled — partial results: ${fmtBytes(totals.size)} junk found so far`;
    scanLabel.textContent = label.textContent;
    toast("Scan cancelled", { body: "Partial results are shown; nothing was changed." });
  } else if (summary.partial) {
    label.textContent = `Scan finished with problems — found ${fmtBytes(totals.size)} of junk`;
    scanLabel.textContent = label.textContent;
    toast("Scan finished with problems", {
      kind: "err",
      body: summary.errors.map((e) => e.error).join(" "),
    });
  } else {
    label.textContent = `Scan complete — found ${fmtBytes(totals.size)} of junk`;
    scanLabel.textContent = `Found ${fmtBytes(totals.size)} of junk`;
  }

  renderFindings();
  renderStats();
  renderOptimizeToggle();

  state.scanning = false;
  dashBtn?.classList.remove("busy");
  cleanScanBtn?.classList.remove("busy");
  cancelBtn?.classList.add("hidden");
  bar.classList.remove("indeterminate");
  scanBar.classList.remove("indeterminate");
  bar.style.width = "100%";
  scanBar.style.width = "100%";
  setTimeout(() => {
    wrap.classList.add("hidden");
    scanWrap.classList.add("hidden");
    bar.style.width = "0%";
    scanBar.style.width = "0%";
  }, 900);
}

async function cancelScan() {
  try {
    await invoke("cancel_scan");
  } catch {
    /* the scan result itself will report partial data */
  }
  const label = $("#optimizeStatus");
  if (label) label.textContent = "Cancelling…";
  const scanLabel = $("#scanStatus");
  if (scanLabel) scanLabel.textContent = "Cancelling…";
}

async function toggleOptimize() {
  const btn = $("#optimizeToggleBtn");
  const wrap = $("#optimizeProgress");
  const bar = $("#optimizeBar");
  const label = $("#optimizeStatus");
  btn.classList.add("busy");
  wrap.classList.remove("hidden");
  bar.classList.add("indeterminate");
  try {
    if (state.optimize.applied) {
      label.textContent = "Resetting to your original settings…";
      const res = await invoke("reset_optimization");
      state.optimize = res.state;
      if (res.failures && res.failures.length) {
        toast("Reset partly failed", {
          kind: "err",
          body: `${res.restored} values restored. Still applied: ${res.failures.join("; ")}`,
        });
      } else {
        toast("Optimization reset", {
          kind: "good",
          body: `${res.restored} original values restored and verified.`,
        });
        pushActivity({ icon: "good", title: "Optimization reset", sub: "Original settings restored" });
      }
    } else {
      const ids = selectedOptIds();
      if (!ids.length) return;
      // Offered restore point: real attempt, honest failure, and the
      // user decides whether to continue without one.
      if ((state.settings?.restorePointFirst || $("#restorePointCheck")?.checked) && state.platform.id === "windows") {
        label.textContent = "Creating a system restore point — Windows will ask for permission…";
        try {
          const msg = await invoke("create_restore_point");
          toast("Restore point", { kind: "good", body: String(msg) });
        } catch (e) {
          const proceed = await confirmDialog(
            "Restore point not created",
            `${String(e)} Continue applying optimizations without one? Your original settings are still saved for Reset.`,
            "Continue without"
          );
          if (!proceed) {
            label.textContent = "Optimize cancelled — nothing was changed.";
            return;
          }
        }
      }
      const needsAdmin = ids.some((id) => state.catalog.find((d) => d.id === id)?.needs_admin);
      label.textContent = needsAdmin
        ? "Applying optimizations — Windows will ask for permission once…"
        : "Applying optimizations…";
      const res = await invoke("apply_optimization", { ids });
      state.optimize = res.state;
      res.results.forEach((r) => {
        state.tweakStates[r.id] = r;
      });
      summarizeTweakResults(res.results, true);
      const okCount = res.results.filter((r) => !r.error).length;
      if (okCount > 0) {
        pushActivity({
          icon: "good",
          title: "Optimization applied",
          sub: `${okCount} optimizations on · Reset anytime`,
        });
      } else {
        label.textContent = "Nothing applied — every optimization failed (see the error).";
      }
    }
    if (state.platform.id === "windows") {
      // A refresh failure must not turn a successful apply/reset into
      // a reported failure.
      try {
        const states = await withTimeout(invoke("get_tweak_states"), 20000);
        state.tweakStates = Object.fromEntries(states.map((x) => [x.id, x]));
        if (state.catalogLoaded) renderTweaks();
      } catch {
        /* keep last known states */
      }
    }
    renderFindings();
    renderOptimizeToggle();
  } catch (e) {
    toast(state.optimize.applied ? "Reset failed" : "Couldn't apply optimization", {
      body: String(e),
      kind: "err",
    });
  } finally {
    btn.classList.remove("busy");
    bar.classList.remove("indeterminate");
    setTimeout(() => {
      wrap.classList.add("hidden");
      bar.style.width = "0%";
    }, 650);
  }
}

async function loadOptimizeState() {
  try {
    state.optimize = await withTimeout(invoke("get_optimize_state"), 6000);
    if (!state.optimize || typeof state.optimize !== "object") throw new Error("bad state");
  } catch {
    state.optimize = { applied: false, tweak_ids: [], applied_at: 0 };
  }
  try { renderOptimizeToggle(); } catch (e) { console.error("renderOptimizeToggle failed", e); }
}

/* ============================================================
   Cleanup page
   ============================================================ */

function cleanRowNote(item) {
  const notes = [];
  if (item.recent_count) {
    notes.push(
      `${fmtBytes(item.recent_bytes)} in ${item.recent_count} files too recent (<1h) — left alone`
    );
  }
  if (item.unreadable) notes.push(`${item.unreadable} files/folders unreadable (locked or no permission)`);
  if (item.id === "recycle_bin" && item.size_bytes > 0) {
    notes.push("Emptying the Recycle Bin is permanent");
  }
  return notes;
}

function renderCleanList() {
  const list = $("#cleanList");
  const items = state.junk || [];
  if (!items.length) {
    list.innerHTML = `<li class="list-empty">Run a scan to see what can be cleaned.</li>`;
    return;
  }
  list.innerHTML = items
    .map((item) => {
      const cleanable = item.size_bytes > 0;
      const notes = cleanRowNote(item);
      return `
    <li class="clean-row ${cleanable ? "" : "is-unavailable"}" data-id="${esc(item.id)}">
      <input type="checkbox" ${cleanable ? "checked" : "disabled"} data-id="${esc(item.id)}" aria-label="Select ${esc(item.label)}" />
      <div class="clean-info"><strong>${esc(item.label)}</strong><span>${esc(item.description)}</span>
        ${notes.map((n) => `<span class="clean-note">${esc(n)}</span>`).join("")}
        ${item.error ? `<span class="clean-note err">${esc(item.error)}</span>` : ""}
      </div>
      <span class="clean-size">${fmtBytes(item.size_bytes)}${item.file_count ? `<span class="clean-note">${item.file_count} files</span>` : ""}</span>
      <span class="clean-state"></span>
    </li>`;
    })
    .join("");
  list.querySelectorAll('input[type="checkbox"]').forEach((cb) => {
    cb.addEventListener("change", updateCleanSelection);
  });
  // Whole row toggles its checkbox.
  list.querySelectorAll(".clean-row").forEach((row) => {
    row.addEventListener("click", (e) => {
      if (e.target.tagName === "INPUT") return;
      const cb = row.querySelector('input[type="checkbox"]');
      if (cb && !cb.disabled) {
        cb.checked = !cb.checked;
        updateCleanSelection();
      }
    });
  });
  updateCleanSelection();
  $("#itemsCard").classList.remove("hidden");
}

function selectedIds() {
  return $$("#cleanList input[type=checkbox]:checked").map((cb) => cb.dataset.id);
}

function updateCleanSelection() {
  const items = state.junk || [];
  const ids = selectedIds();
  const total = items.filter((i) => ids.includes(i.id)).reduce((a, b) => a + b.size_bytes, 0);
  $("#cleanBtn").disabled = ids.length === 0 || state.cleaning;
  $("#junkTotal").textContent = `${ids.length} selected · ${fmtBytes(total)}`;
  const cleanable = items.filter((i) => i.size_bytes > 0).length;
  $("#checkAll").checked = cleanable > 0 && ids.length === cleanable;
}

async function scanJunk() {
  await runScan();
}

async function cleanSelected() {
  const btn = $("#cleanBtn");
  const ids = selectedIds();
  if (!ids.length || state.cleaning) return;
  if (state.settings?.confirmBeforeClean && !ids.includes("recycle_bin")) {
    const total = (state.junk || [])
      .filter((i) => ids.includes(i.id))
      .reduce((a, b) => a + b.size_bytes, 0);
    const ok = await confirmDialog(
      "Clean selected junk?",
      `This permanently deletes ${fmtBytes(total)} across ${ids.length} categories. It cannot be undone.`,
      "Clean now"
    );
    if (!ok) return;
  }
  if (ids.includes("recycle_bin")) {
    const bin = (state.junk || []).find((i) => i.id === "recycle_bin");
    const ok = await confirmDialog(
      "Empty the Recycle Bin?",
      `This permanently deletes ${bin ? `${fmtBytes(bin.size_bytes)} in ${bin.file_count} items` : "everything in the Recycle Bin"}. It cannot be undone.`,
      "Empty Recycle Bin"
    );
    if (!ok) return;
  }
  state.cleaning = true;
  btn.classList.add("busy");
  $("#cancelCleanBtn")?.classList.remove("hidden");
  const rows = new Map($$("#cleanList .clean-row").map((r) => [r.dataset.id, r]));
  ids.forEach((id) => {
    const row = rows.get(id);
    if (row) row.querySelector(".clean-state").innerHTML = `<span class="spinner"></span>`;
  });
  try {
    const res = await invoke("clean_junk", { ids });
    const byId = Object.fromEntries((res.categories || []).map((c) => [c.id, c]));
    ids.forEach((id) => {
      const row = rows.get(id);
      if (!row) return;
      const cat = byId[id];
      if (cat && cat.error && cat.removed_files === 0) {
        row.querySelector(".clean-state").textContent = "!";
        row.querySelector(".clean-state").title = cat.error;
      } else {
        row.classList.add("done");
        row.querySelector(".clean-state").textContent = "✓";
      }
    });
    if (res.freed_bytes > 0) {
      state.history.cleans.unshift({ at: Date.now(), freed: res.freed_bytes });
      state.history.cleans = state.history.cleans.slice(0, 20);
      saveJSON("opm-history", state.history);
      renderActivity();
      renderHistory();
    }
    const failures = (res.categories || []).filter((c) => c.error);
    const summary = $("#cleanSummary");
    summary.textContent =
      `Freed ${fmtBytes(res.freed_bytes)} — ${res.removed_files} files removed` +
      (res.skipped ? `, ${res.skipped} locked files skipped` : "") +
      (res.cancelled ? ". Cleaning was cancelled — some files remain" : "") +
      (failures.length
        ? `. Problems: ${failures.map((c) => `${c.id}: ${c.error}`).join(" ")}`
        : ".");
    summary.classList.remove("hidden");
    if (res.freed_bytes > 0) {
      toast(`Freed ${fmtBytes(res.freed_bytes)}`, {
        kind: failures.length ? "" : "good",
        body: `${res.removed_files} files removed.${failures.length ? " Some categories had problems — see Cleanup." : ""}`,
      });
    } else {
      toast("Nothing was removed", {
        kind: "err",
        body: failures.length ? failures[0].error : "The selected files may be locked or need administrator rights.",
      });
    }
    setTimeout(() => scanJunk(), 1200);
  } catch (e) {
    toast("Cleanup failed", { body: String(e), kind: "err" });
  } finally {
    state.cleaning = false;
    btn.classList.remove("busy");
    $("#cancelCleanBtn")?.classList.add("hidden");
    updateCleanSelection();
  }
}

function renderHistory() {
  const list = $("#historyList");
  const items = [
    ...state.history.cleans.map((c) => ({ ...c, kind: "Junk cleanup" })),
    ...state.history.boosts.map((b) => ({ ...b, kind: "Memory boost" })),
  ]
    .sort((a, b) => b.at - a.at)
    .slice(0, 8);
  if (!items.length) {
    list.innerHTML = `<li class="list-empty">No cleanups or boosts yet.</li>`;
    return;
  }
  list.innerHTML = items
    .map(
      (c) => `
    <li>
      <span class="h-when">${esc(c.kind)} · ${esc(timeAgo(c.at))}</span>
      <span class="h-amt">${esc(fmtBytes(c.freed))} freed</span>
    </li>`
    )
    .join("");
}

/* ============================================================
   Performance page
   ============================================================ */

async function refreshPerformancePage() {
  try {
    const procs = await invoke("top_processes", { limit: 8 });
    const list = $("#procList");
    const max = Math.max(...procs.map((p) => p.memory_bytes), 1);
    list.innerHTML = procs
      .map((p, i) => {
        const details = [
          p.instances > 1 ? `${p.instances} processes` : "1 process",
          p.mem_share_pct ? `${p.mem_share_pct.toFixed(1)}% of RAM` : "",
        ]
          .filter(Boolean)
          .join(" · ");
        return `
      <li>
        <span class="proc-rank">${i + 1}</span>
        <span class="proc-icon" data-icon-path="${esc(p.exe_path || "")}" title="${esc(p.exe_path || p.name)}">${esc(p.name.charAt(0).toUpperCase())}</span>
        <span class="proc-main">
          <span class="proc-name" title="${esc(p.exe_path || p.name)}">${esc(p.name)}</span>
          <span class="proc-sub">${esc(details)}${p.exe_path ? ` · ${esc(p.exe_path)}` : ""}</span>
        </span>
        <span class="proc-bar"><span class="bar" style="width:90px"><i style="width:${Math.max(4, (p.memory_bytes / max) * 100)}%"></i></span></span>
        <span class="proc-mem">${esc(fmtBytes(p.memory_bytes))}</span>
      </li>`;
      })
      .join("");
    loadIcons(procs.map((p) => p.exe_path));
  } catch (e) {
    $("#procList").innerHTML = `<li class="list-empty">Could not read processes: ${esc(String(e))}</li>`;
  }
  if (state.platform.id !== "windows") {
    $("#startupList").innerHTML = `<li class="list-empty">Startup app controls are available on Windows.</li>`;
    return;
  }
  try {
    const items = await invoke("list_startup");
    renderStartup(items);
  } catch (e) {
    $("#startupList").innerHTML = `<li class="list-empty">Could not read startup apps: ${esc(String(e))}</li>`;
  }
}

function renderStartup(items) {
  const list = $("#startupList");
  if (!items.length) {
    list.innerHTML = `<li class="list-empty">No startup entries found.</li>`;
    return;
  }
  list.innerHTML = items
    .map(
      (item, i) => `
    <li data-i="${i}" class="${item.enabled ? "" : "startup-off"}">
      <span class="loc-badge">${esc(item.location)}</span>
      <div class="startup-name"><strong>${esc(item.name)}</strong><span>${esc(item.command)}</span></div>
      <span class="startup-actions">
        <span class="switch-wrap">
          <button class="switch" role="switch" aria-checked="${!!item.enabled}" data-toggle="${esc(item.name)}" data-loc="${esc(item.location)}" aria-label="Enable ${esc(item.name)} at startup"><span class="knob"></span></button>
          <span class="switch-state">${item.enabled ? "On" : "Off"}</span>
        </span>
        <button class="btn btn-sm btn-ghost btn-ghost-danger" data-remove="${esc(item.name)}" data-loc="${esc(item.location)}">Remove</button>
      </span>
    </li>`
    )
    .join("");
  list.querySelectorAll("[data-toggle]").forEach((sw) => {
    sw.addEventListener("click", async () => {
      const name = sw.dataset.toggle;
      const location = sw.dataset.loc;
      const enabling = sw.getAttribute("aria-checked") !== "true";
      sw.disabled = true;
      try {
        await invoke("set_startup_enabled", { location, name, enabled: enabling });
        toast(`${name} ${enabling ? "will launch" : "won't launch"} at sign-in`, { kind: "good" });
        if (name === "Optimakerpro" && state.settings) {
          state.settings.launchOnStartup = enabling;
          syncSettingUI();
        }
        refreshPerformancePage();
      } catch (e) {
        sw.disabled = false;
        toast("Couldn't change startup item", { body: String(e), kind: "err" });
      }
    });
  });
  list.querySelectorAll("[data-remove]").forEach((btn) => {
    btn.addEventListener("click", async () => {
      const name = btn.dataset.remove;
      const location = btn.dataset.loc;
      if (!(await confirmDialog("Remove from startup?", `"${name}" will no longer launch when you sign in. This deletes the entry — use the toggle instead if you might want it back.`))) return;
      try {
        await invoke("remove_startup_item", { location, name });
        if (name === "Optimakerpro" && state.settings) {
          state.settings.launchOnStartup = false;
          syncSettingUI();
        }
        toast(`${name} removed from startup`, { kind: "good" });
        refreshPerformancePage();
      } catch (e) {
        toast("Couldn't remove startup item", { body: String(e), kind: "err" });
      }
    });
  });
}

async function boostMemory() {
  if (state.platform.id !== "windows") return;
  const btn = $("#boostBtn");
  const wrap = $("#boostProgress");
  const bar = $("#boostBar");
  btn.classList.add("busy");
  wrap.classList.remove("hidden");
  bar.classList.add("indeterminate");
  try {
    const res = await invoke("boost_memory");
    state.history.boosts.unshift({ at: Date.now(), freed: res.freed_bytes });
    state.history.boosts = state.history.boosts.slice(0, 20);
    saveJSON("opm-history", state.history);
    renderActivity();
    renderHistory();
    $("#boostResult").textContent = res.freed_bytes
      ? `Returned ${fmtBytes(res.freed_bytes)} of working-set memory from ${res.trimmed_processes} background processes.`
      : res.message;
    toast(`Memory returned: ${fmtBytes(res.freed_bytes)}`, { kind: "good", body: res.message });
    pollStats();
  } catch (e) {
    toast("Boost failed", { body: String(e), kind: "err" });
  } finally {
    btn.classList.remove("busy");
    bar.classList.remove("indeterminate");
    setTimeout(() => wrap.classList.add("hidden"), 500);
  }
}

/* ============================================================
   Game Mode
   ============================================================ */

async function refreshGameData(forceRefresh = false) {
  if (state.platform.id !== "windows") return;
  // Each part loads independently: a game-detection failure must not
  // blank the tweak cards, and vice versa.
  const jobs = [
    ["games", invoke("list_games", { forceRefresh })],
    ["tweak states", withTimeout(invoke("get_tweak_states"), 20000)],
  ];
  if (!state.catalogLoaded) jobs.push(["catalog", invoke("get_tweak_catalog")]);
  if (!state.topology) jobs.push(["topology", invoke("get_core_topology")]);
  const results = await Promise.allSettled(jobs.map(([, p]) => p));
  const failures = [];
  results.forEach((r, i) => {
    const name = jobs[i][0];
    if (r.status === "rejected") {
      failures.push(`${name}: ${String(r.reason?.message || r.reason)}`);
      return;
    }
    if (name === "games") state.games = r.value;
    if (name === "tweak states") {
      state.tweakStates = Object.fromEntries(r.value.map((x) => [x.id, x]));
    }
    if (name === "catalog") {
      state.catalog = r.value;
      state.catalogLoaded = true;
    }
    if (name === "topology") state.topology = r.value;
  });
  renderGames();
  renderTweaks();
  updateGameBanner();
  if (failures.length) {
    toast("Some Game Mode data couldn't load", { body: failures.join(" "), kind: "err" });
  }
}

function categoryLabel(cat) {
  return {
    fps: "FPS & Latency",
    network: "Network & Ping",
    qol: "Quality of Life",
    privacy: "Privacy & Security",
  }[cat] || cat;
}

/* Real exe icons, batched: one get_icons call per render for the
   paths not already cached. Letter tile stays when extraction fails
   (preview mode / non-Windows) — never a fake logo. */
async function loadIcons(paths) {
  const wanted = [...new Set((paths || []).filter(Boolean))].filter(
    (path) => !(path in state.iconCache)
  );
  if (wanted.length) {
    try {
      const icons = await withTimeout(invoke("get_icons", { paths: wanted }), 15000);
      for (const path of wanted) state.iconCache[path] = icons?.[path] || null;
    } catch {
      for (const path of wanted) state.iconCache[path] = null;
    }
  }
  document.querySelectorAll("[data-icon-path]").forEach((el) => {
    const uri = state.iconCache[el.dataset.iconPath];
    if (uri && !el.querySelector("img")) {
      el.classList.add("has-icon");
      el.innerHTML = `<img src="${uri}" alt="" draggable="false" />`;
    }
  });
}

function renderGames() {
  const row = $("#gamesRow");
  const cards = state.games
    .map((g) => {
      const hue = hueFromString(g.name);
      return `
      <div class="card game-card ${g.running ? "running" : ""}" data-id="${esc(g.id)}">
        <div class="game-avatar" style="--h:${hue}" data-icon-path="${esc(g.exe_path || "")}" title="${esc(g.exe_path || g.exe_name || "")}">${esc(g.name.charAt(0).toUpperCase())}</div>
        <div class="game-meta">
          <strong title="${esc(g.name)}">${esc(g.name)}</strong>
          <span class="game-src">${esc(g.source)}${g.running ? ' <span class="running-dot"></span>' : ""}</span>
        </div>
        <div class="game-card-actions">
          <button class="btn btn-sm" data-tweaks="${esc(g.id)}">Tweaks</button>
          <button class="icon-btn-x" data-remove="${esc(g.id)}" title="Remove from list">✕</button>
        </div>
      </div>`;
    })
    .join("");
  row.innerHTML =
    cards +
    `<button class="card add-game-card" id="addGameCard"><span class="plus">+</span>Add game</button>`;
  row.querySelectorAll("[data-tweaks]").forEach((btn) => {
    btn.addEventListener("click", () => openGameTweaks(btn.dataset.tweaks));
  });
  row.querySelectorAll("[data-remove]").forEach((btn) => {
    btn.addEventListener("click", async () => {
      const id = btn.dataset.remove;
      const game = state.games.find((g) => g.id === id);
      if (!(await confirmDialog("Remove from My Games?", `"${game ? game.name : "This game"}" and its per-game tweaks will be removed from the list. You can add it again later.`))) return;
      try {
        await invoke("remove_game", { id });
        await refreshGameData();
        showSaved("Saved ✓", "good");
        toast("Removed from My Games", { kind: "good" });
      } catch (e) {
        toast("Couldn't remove", { body: String(e), kind: "err" });
      }
    });
  });
  $("#addGameCard").addEventListener("click", addGame);
  loadIcons(state.games.map((g) => g.exe_path));
}

async function addGame() {
  if (isTauri && T.dialog && T.dialog.open) {
    try {
      const path = await T.dialog.open({
        multiple: false,
        title: "Pick the game's .exe file",
        filters: [{ name: "Game executable", extensions: ["exe"] }],
      });
      if (!path) return;
      await invoke("add_game_from_path", { path });
      await refreshGameData();
      showSaved("Saved ✓", "good");
      toast("Game added", { kind: "good" });
    } catch (e) {
      toast("Couldn't add game", { body: String(e), kind: "err" });
    }
  } else if (isTauri) {
    // Real app but the file picker plugin is unavailable: say so.
    // (This used to silently add a fake demo game.)
    toast("File picker unavailable", {
      kind: "err",
      body: "Optimakerpro couldn't open the file picker on this system, so no game was added.",
    });
  } else {
    await invoke("add_game_from_path", { path: "demo" });
    await refreshGameData();
    toast("Game added (preview data)", { kind: "good" });
  }
}

function renderTweaks() {
  const grid = $("#tweaksGrid");
  const items = window.OPMLogic.sortTweaks(state.catalog, {
    view: state.tweakView,
    sort: state.tweakSort,
    category: state.gameCat,
  });
  const title = $("#tweaksTitle");
  if (title) {
    title.textContent =
      state.tweakView === "all" ? "All optimizations" : "Recommended optimizations";
  }
  const count = $("#tweaksCount");
  if (count) {
    const active = state.catalog.filter((d) => state.tweakStates[d.id]?.active).length;
    count.textContent = `${items.length} shown · ${active} of ${state.catalog.length} active`;
  }
  if (!items.length) {
    grid.innerHTML = `<div class="card tweak-card"><p class="muted">No optimizations in this list/category.</p></div>`;
    return;
  }
  grid.innerHTML = items
    .map((d) => {
      const st = state.tweakStates[d.id] || { active: false };
      const chips = [
        `<span class="chip-cat">${esc(categoryLabel(d.category))}</span>`,
        `<span class="badge ${d.badge}">${d.badge === "safe" ? "Safe" : "Advanced"}</span>`,
        d.needs_admin ? `<span class="badge admin">Admin</span>` : "",
        d.added >= 2 ? `<span class="badge new">New</span>` : "",
        `<span class="impact" title="Expected impact">${"●".repeat(d.impact || 0)}${"○".repeat(5 - (d.impact || 0))}</span>`,
        st.active && d.needs_restart ? `<span class="badge restart">Restart needed</span>` : "",
      ].join("");
      return `
      <div class="card tweak-card ${st.active ? "active" : ""}">
        <div class="tweak-chips">${chips}</div>
        <strong class="tweak-title">${esc(d.title)}</strong>
        <p class="tweak-desc">${esc(d.description)}</p>
        <div class="tweak-foot">
          <button class="icon-info" data-info="${esc(d.id)}" title="What this changes" aria-label="Details about ${esc(d.title)}">i</button>
          <span class="activate-label ${st.active ? "on" : ""}" data-activate="${esc(d.id)}">
            <span>${st.active ? "Active" : "Activate"}</span>
            <button class="switch" data-tweak="${esc(d.id)}" aria-checked="${st.active}" aria-label="Toggle ${esc(d.title)}"><span class="knob"></span></button>
          </span>
        </div>
      </div>`;
    })
    .join("");

  grid.querySelectorAll("[data-tweak]").forEach((sw) => {
    sw.addEventListener("click", (e) => {
      e.stopPropagation();
      toggleTweak(sw.dataset.tweak);
    });
  });
  grid.querySelectorAll("[data-activate]").forEach((label) => {
    label.style.cursor = "pointer";
    label.addEventListener("click", () => toggleTweak(label.dataset.activate));
  });
  grid.querySelectorAll("[data-info]").forEach((btn) => {
    btn.addEventListener("click", () => showTweakInfo(btn.dataset.info));
  });
}

async function toggleTweak(id) {
  const def = state.catalog.find((d) => d.id === id);
  if (!def || state.busyTweaks.has(id)) return;
  state.busyTweaks.add(id);
  try {
    await toggleTweakInner(id, def);
  } finally {
    state.busyTweaks.delete(id);
  }
}

async function toggleTweakInner(id, def) {
  const current = state.tweakStates[id]?.active || false;
  const enabling = !current;

  if (enabling && def.needs_admin) {
    toast("Windows will ask for permission", {
      kind: "",
      body: "Click Yes on the UAC prompt to apply this optimization.",
    });
  }

  const switchEl = $(`[data-tweak="${CSS.escape(id)}"]`);
  if (switchEl) switchEl.classList.add("tweak-switch-busy");
  try {
    const states = await invoke("set_tweaks", { ids: [id], enabled: enabling });
    states.forEach((s) => {
      state.tweakStates[s.id] = s;
    });
    summarizeTweakResults(states, enabling, def.title);
    showSaved("Saved ✓", "good");
    renderTweaks();
  } catch (e) {
    toast("Couldn't apply", { body: String(e), kind: "err" });
  } finally {
    if (switchEl) switchEl.classList.remove("tweak-switch-busy");
  }
}

function showTweakInfo(id) {
  const def = state.catalog.find((d) => d.id === id);
  if (!def) return;
  const st = state.tweakStates[id] || { active: false };
  openModal(`
    <h2>${esc(def.title)}
      <span class="badge ${def.badge}">${def.badge === "safe" ? "Safe" : "Advanced"}</span>
      ${st.active ? `<span class="badge safe">Active</span>` : ""}
    </h2>
    <p class="modal-sub muted">${esc(def.description)}</p>
    <p class="modal-detail">${esc(def.detail)}</p>
    ${def.needs_restart ? `<p class="modal-detail"><strong>Restart:</strong> a PC restart is needed for this to fully apply.</p>` : ""}
    ${def.needs_admin ? `<p class="modal-detail"><strong>Administrator:</strong> Windows will show a UAC prompt.</p>` : ""}
    <div class="modal-keys">${def.keys.map((k) => esc(k)).join("<br>")}</div>
    <div class="modal-actions">
      <button class="btn" id="infoClose">Close</button>
    </div>
  `);
  $("#infoClose").addEventListener("click", closeModal);
}

/* Game-specific tweaks modal */
function openGameTweaks(gameId) {
  const game = state.games.find((g) => g.id === gameId);
  if (!game) return;
  const topo = state.topology || { e_cores: 0, smt: false };
  const t = game.tweaks || {};
  const pending = { ...t };

  const rows = [];
  const rowTpl = (key, iconSvg, title, badge, desc, note) => `
    <div class="gt-row">
      <span class="gt-icon">${iconSvg}</span>
      <div class="gt-body">
        <div class="gt-title">${esc(title)} <span class="badge ${badge}">${badge === "safe" ? "Safe" : "Advanced"}</span></div>
        <p>${esc(desc)}</p>
        ${note ? `<div class="gt-note">${esc(note)}</div>` : ""}
      </div>
      <button class="switch" data-gt="${key}" aria-checked="${!!pending[key]}" aria-label="Toggle ${esc(title)}"><span class="knob"></span></button>
    </div>`;

  rows.push(
    rowTpl(
      "disable_cpu0",
      `<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="10"/><path d="M12 2a10 10 0 0 1 10 10h-10z"/></svg>`,
      "Disable CPU 0",
      "safe",
      "Keeps the game off Windows' busiest core so it runs smoother.",
      ""
    )
  );

  rows.push(
    rowTpl(
      "disable_ecores",
      `<svg viewBox="0 0 24 24"><rect x="4" y="4" width="16" height="16" rx="2"/><path d="M4 12h16"/><path d="M12 4v16"/></svg>`,
      "Disable E-Cores",
      "safe",
      "Runs the game only on your strongest performance cores for better consistency.",
      topo.e_cores === 0 ? (state.topology ? "No efficiency cores detected on this CPU." : "") : ""
    )
  );

  rows.push(
    rowTpl(
      "disable_smt",
      `<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="10"/><path d="M12 8v8"/><path d="M8 12h8"/></svg>`,
      "Disable SMT/Hyperthreading",
      "advanced",
      "Restricts the game to physical cores only for more predictable frame times.",
      topo.smt ? "" : "Hyperthreading not detected — nothing to disable."
    )
  );

  rows.push(
    rowTpl(
      "fso_off",
      `<svg viewBox="0 0 24 24"><rect x="2" y="3" width="20" height="14" rx="2"/><path d="M8 21h8"/><path d="M12 17v4"/></svg>`,
      "Disable Fullscreen Optimizations",
      "safe",
      "Skips Windows' borderless-fullscreen wrapper for lower input latency.",
      "Applies the next time the game launches."
    )
  );

  const box = openModal(`
    <h2>${esc(game.name)} tweaks</h2>
    <p class="modal-sub muted">
      Core topology: ${topo.cores || "?"} cores · ${topo.logical || "?"} threads
      ${topo.e_cores ? ` · ${topo.e_cores} E-cores` : ""}
    </p>
    ${rows.join("")}
    <div class="modal-actions">
      <button class="btn" id="gtCancel">Cancel</button>
      <button class="btn btn-primary" id="gtActivate">Activate</button>
    </div>
  `);

  box.querySelectorAll("[data-gt]").forEach((sw) => {
    const key = sw.dataset.gt;
    if (key === "disable_ecores" && topo.e_cores === 0 && state.topology) {
      sw.disabled = true;
      sw.style.opacity = "0.35";
      sw.style.cursor = "not-allowed";
    }
    if (key === "disable_smt" && !topo.smt) {
      sw.disabled = true;
      sw.style.opacity = "0.35";
      sw.style.cursor = "not-allowed";
    }
    const flip = () => {
      if (sw.disabled) return;
      pending[key] = !pending[key];
      sw.setAttribute("aria-checked", String(pending[key]));
      ensureSwitchLabel(sw, pending[key]);
    };
    sw.addEventListener("click", (e) => {
      e.stopPropagation();
      flip();
    });
    sw.closest(".gt-row")?.addEventListener("click", flip);
    ensureSwitchLabel(sw, !!pending[key]);
  });

  $("#gtCancel").addEventListener("click", closeModal);
  $("#gtActivate").addEventListener("click", async () => {
    const btn = $("#gtActivate");
    btn.classList.add("busy");
    try {
      for (const [key, enabled] of Object.entries(pending)) {
        if (t[key] === enabled) continue;
        const updated = await invoke("set_game_tweak", { gameId: gameId, tweak: key, enabled: enabled });
        if (updated) game.tweaks = updated;
      }
      closeModal();
      await refreshGameData();
      showSaved("Saved ✓", "good");
      toast("Tweaks activated", {
        kind: "good",
        body: game.running
          ? `${game.name} is running — affinity applied instantly.`
          : `They'll apply automatically next time ${game.name} launches.`,
      });
    } catch (e) {
      toast("Couldn't apply all tweaks", { body: String(e), kind: "err" });
    } finally {
      btn.classList.remove("busy");
    }
  });
}

function updateGameBanner() {
  const pill = $("#gmPill");
  const pillText = $("#gmPillText");
  const statusText = $("#gmStatusText");
  const boostBtn = $("#boostGameBtn");
  const running = state.games.find((g) => g.running) || null;
  state.runningGame = running;

  if (running) {
    pill.classList.add("on");
    pillText.textContent = "GAME MODE ON";
    statusText.textContent = `${running.name} is running — your tweaks are active.`;
    boostBtn.classList.remove("hidden");
  } else {
    pill.classList.remove("on");
    pillText.textContent = "NO GAME RUNNING";
    statusText.textContent = "Detection is on — launch a game.";
    boostBtn.classList.add("hidden");
  }
}

function syncModePills() {
  const mode = state.settings?.gameMode || state.mode || "balanced";
  state.mode = mode;
  $$("#modePills .mode-pill").forEach((p) => p.classList.toggle("active", p.dataset.mode === mode));
}

async function switchMode(mode) {
  const pills = $$("#modePills .mode-pill");
  pills.forEach((p) => p.classList.toggle("active", p.dataset.mode === mode));
  const pill = $(`.mode-pill[data-mode="${mode}"]`);
  pill.classList.add("busy");
  try {
    const states = await invoke("set_game_mode", { mode: mode });
    states.forEach((s) => {
      state.tweakStates[s.id] = s;
    });
    const failed = states.filter((s) => s.error);
    if (failed.length) {
      toast("Not applied", { kind: "err", body: failed[0].error });
    }
    state.mode = mode;
    if (state.settings) {
      state.settings.gameMode = mode;
      await persistSettings();
    }
    renderTweaks();
    if (mode !== "custom") {
      const presetIds = {
        balanced: ["windows_game_mode", "game_dvr_off", "fso_global_off"],
        performance: ["windows_game_mode", "game_dvr_off", "fso_global_off", "ultimate_performance", "startup_delay_off", "background_apps_off", "visual_effects_performance"],
      }[mode] || [];
      const activeCount = states.filter((s) => presetIds.includes(s.id) && s.active).length;
      toast(`${mode.charAt(0).toUpperCase() + mode.slice(1)} mode`, {
        kind: "good",
        body: `${activeCount} preset optimizations active. Your other tweaks were left as they were.`,
      });
    } else {
      toast("Custom mode", { body: "Toggle the tweaks you want — nothing was changed for you." });
    }
  } catch (e) {
    toast("Couldn't switch mode", { body: String(e), kind: "err" });
    pills.forEach((p) => p.classList.toggle("active", p.dataset.mode === state.mode));
  } finally {
    pill.classList.remove("busy");
  }
}

async function boostGameNow() {
  const game = state.runningGame;
  if (!game) return;
  try {
    const msg = await invoke("boost_game", { gameId: game.id });
    toast("Game boosted", { kind: "good", body: msg });
  } catch (e) {
    // Fall back to a general memory trim.
    try {
      const res = await invoke("boost_memory");
      toast(`Freed ${fmtBytes(res.freed_bytes)}`, { kind: "good", body: "No core tweaks for this game — trimmed memory instead." });
    } catch (e2) {
      toast("Boost failed", { body: String(e), kind: "err" });
    }
  }
}

/* ============================================================
   Updates
   ============================================================ */

function setUpdateStatus(text, cls = "") {
  const el = $("#updateStatus");
  if (!el) return;
  el.textContent = text;
  el.className = `muted ${cls}`;
}

async function checkForUpdates(manual) {
  if (state.update.checking) return;
  state.update.checking = true;
  const btn = $("#checkUpdatesBtn");
  const note = $("#updateNote");
  btn.classList.add("busy");
  if (manual) {
    note.textContent = "";
    setUpdateStatus("Checking for updates…");
  }
  try {
    const info = await withTimeout(invoke("check_for_updates"), 20000);
    state.update = {
      available: info.available,
      version: info.version,
      checking: false,
      installable: !!info.installable,
      source: info.source || "none",
      downloadUrl: info.download_url || null,
    };
    const installBtn = $("#installUpdateBtn");
    if (info.available) {
      setUpdateStatus(`Version ${info.version} is available (you're on v${info.current_version}).`);
      note.textContent = info.message || "";
      note.className = "update-note muted";
      installBtn.textContent = info.installable ? "Download & install" : "Open download page";
      installBtn.classList.remove("hidden");
      // Announce even quiet background checks so the update is never missed.
      toast(`Update ${info.version} available`, {
        kind: "good",
        body: info.installable
          ? "Open Settings → About and click Download & install."
          : "Open Settings → About to get it from the download page.",
      });
    } else {
      setUpdateStatus(info.message || `You're on the latest version (v${info.current_version}).`);
      installBtn.classList.add("hidden");
    }
  } catch (e) {
    state.update.checking = false;
    // A quiet background check must not scribble errors into Settings.
    if (manual) {
      setUpdateStatus(`Update check failed (v${$("#versionPill").textContent.replace("v", "")}).`, "");
      note.textContent = String(e);
      note.className = "update-note muted err";
    }
  } finally {
    btn.classList.remove("busy");
  }
}

async function installUpdate() {
  // No signed feed for this release: the working path is the
  // download page, not a dead install button.
  if (state.update.available && !state.update.installable && isTauri) {
    try {
      const msg = await invoke("open_download_page");
      toast("Download page", { kind: "good", body: String(msg) });
    } catch (e) {
      toast("Couldn't open the download page", { body: String(e), kind: "err" });
    }
    return;
  }
  const note = $("#updateNote");
  const wrap = $("#updateProgressWrap");
  const bar = $("#updateBar");
  const label = $("#updateProgressLabel");
  $("#installUpdateBtn").classList.add("hidden");
  $("#checkUpdatesBtn").classList.add("busy");
  wrap.classList.remove("hidden");
  label.textContent = "Downloading update…";
  note.textContent = "";
  note.className = "update-note muted";

  if (!isTauri) {
    wrap.classList.add("hidden");
    $("#checkUpdatesBtn").classList.remove("busy");
    toast("Preview only", { body: "This is the browser preview; the real app downloads, installs and restarts itself." });
    return;
  }

  bar.classList.add("indeterminate");
  try {
    // Resolves only after download + install; the backend then restarts.
    await invoke("install_update");
    label.textContent = "Installed — restarting Optimakerpro…";
  } catch (e) {
    wrap.classList.add("hidden");
    bar.classList.remove("indeterminate");
    note.textContent = String(e);
    note.className = "update-note muted err";
    $("#checkUpdatesBtn").classList.remove("busy");
  }
}

function onUpdateProgress(payload) {
  const bar = $("#updateBar");
  const label = $("#updateProgressLabel");
  if (payload.total > 0) {
    bar.classList.remove("indeterminate");
    bar.style.transition = "width 0.3s ease";
    bar.style.width = `${Math.min(100, (payload.downloaded / payload.total) * 100)}%`;
    label.textContent = `Downloading… ${fmtBytes(payload.downloaded)} / ${fmtBytes(payload.total)}`;
  } else {
    label.textContent = `Downloading… ${fmtBytes(payload.downloaded)}`;
  }
}

/* ============================================================
   Tools + diagnostics report
   ============================================================ */

async function runTool(btnId, fn) {
  const btn = $(btnId);
  const result = $("#toolResult");
  btn?.classList.add("busy");
  if (result) result.textContent = "Working…";
  try {
    const msg = await fn();
    if (result) result.textContent = msg;
    toast("Done", { kind: "good", body: msg });
  } catch (e) {
    if (result) result.textContent = String(e);
    toast("Tool failed", { body: String(e), kind: "err" });
  } finally {
    btn?.classList.remove("busy");
  }
}

function currentReport() {
  const scored = state.snapshot
    ? window.OPMLogic.computeHealthScore(state.snapshot, state.junk)
    : null;
  return window.OPMLogic.buildReport({
    generatedAt: new Date().toISOString(),
    version: APP_VERSION,
    platform: `${state.platform.label}${state.platform.arch ? ` · ${state.platform.arch}` : ""}${isTauri ? "" : " (browser preview — demo data)"}`,
    snapshot: state.snapshot,
    score: scored,
    scannedAt: state.scannedAt,
    scanCancelled: state.scanCancelled,
    scanErrors: state.scanErrors,
    junk: state.junk || [],
    optimize: state.optimize,
    tweakStates: state.tweakStates,
    update: state.update,
  });
}

async function copyReport() {
  const text = currentReport();
  try {
    await navigator.clipboard.writeText(text);
    toast("Report copied", { kind: "good", body: "Paste it wherever you need to send it." });
  } catch {
    // Clipboard API can be unavailable in some webviews: show the
    // report so it can be selected and copied manually.
    const box = openModal(`
      <h2>Scan report</h2>
      <textarea id="reportText" rows="16" style="width:100%">${esc(text)}</textarea>
      <div class="modal-actions"><button class="btn" id="reportClose">Close</button></div>
    `);
    box.querySelector("#reportText").select();
    box.querySelector("#reportClose").addEventListener("click", closeModal);
  }
}

async function saveReport() {
  try {
    const path = await invoke("save_report", { text: currentReport() });
    toast("Report saved", { kind: "good", body: String(path) });
  } catch (e) {
    toast("Couldn't save report", { body: String(e), kind: "err" });
  }
}

/* ============================================================
   Wiring
   ============================================================ */

function wire() {
  // Navigation — Settings is not a tab/page: the circular gear button
  // opens it as a popup over the one main UI.
  $$(".nav-item").forEach((btn) => {
    btn.addEventListener("click", () => setPage(btn.dataset.page));
  });
  $("#settingsGearBtn")?.addEventListener("click", openSettings);

  // Settings overlay
  const overlay = $("#settingsOverlay");
  if (overlay) {
    overlay.addEventListener("click", (e) => {
      if (e.target === overlay) closeSettings();
    });
  }
  const closeBtn = $("#settingsCloseBtn");
  if (closeBtn) closeBtn.addEventListener("click", closeSettings);
  $$("#settingsNav .settings-nav-item").forEach((item) => {
    item.addEventListener("click", () => {
      $$("#settingsNav .settings-nav-item").forEach((i) => i.classList.toggle("active", i === item));
      state.settingsSection = item.dataset.section;
      applySettingsSearch(($("#settingsSearch") || {}).value || "");
    });
  });
  const search = $("#settingsSearch");
  if (search) {
    search.addEventListener("input", (e) => applySettingsSearch(e.target.value));
  }
  document.addEventListener("keydown", (e) => {
    if (e.key === "Escape" && state.settingsOpen) closeSettings();
  });

  // Settings toggles — switch, its On/Off label, and the whole row
  // are all the same target.
  $$(".switch[data-setting]").forEach((sw) => {
    sw.addEventListener("click", (e) => {
      e.stopPropagation();
      toggleSetting(sw.dataset.setting);
    });
    const row = sw.closest(".setting-row, .feature-tile");
    if (row) {
      row.addEventListener("click", (e) => {
        if (e.target.closest("button, select, input, a")) return;
        toggleSetting(sw.dataset.setting);
      });
    }
  });

  $("#cleanupInterval").addEventListener("change", async (e) => {
    if (!state.settings) return;
    const previous = state.settings.cleanupIntervalHours;
    state.settings.cleanupIntervalHours = parseInt(e.target.value, 10) || 12;
    const saved = await persistSettings();
    if (saved) {
      toast("Cleanup interval saved", { kind: "good" });
    } else {
      state.settings.cleanupIntervalHours = previous;
      e.target.value = String(previous);
    }
  });

  $("#silentChip").addEventListener("click", () => toggleSetting("silentMode"));

  // Dashboard
  $("#scanDashBtn").addEventListener("click", runScan);
  $("#optimizeToggleBtn").addEventListener("click", toggleOptimize);
  $("#findingsCleanupBtn").addEventListener("click", () => setPage("cleanup"));
  $("#gameTileBtn").addEventListener("click", () => setPage("game"));
  $("#retryStatsBtn").addEventListener("click", () => {
    $("#retryStatsBtn").classList.add("hidden");
    setStatsStatus("Reconnecting to the system monitor…", false, "checking");
    clearTimeout(state.statsTimer);
    pollStats();
  });

  // Cleanup
  $("#scanBtn").addEventListener("click", scanJunk);
  $("#cleanBtn").addEventListener("click", cleanSelected);
  $("#cancelScanBtn")?.addEventListener("click", cancelScan);
  $("#cancelCleanBtn")?.addEventListener("click", cancelScan);
  $("#copyReportBtn")?.addEventListener("click", copyReport);
  $("#saveReportBtn")?.addEventListener("click", saveReport);
  $("#toolRestoreBtn")?.addEventListener("click", () =>
    runTool("#toolRestoreBtn", async () => String(await invoke("create_restore_point")))
  );
  $("#toolFlushDnsBtn")?.addEventListener("click", () =>
    runTool("#toolFlushDnsBtn", async () => String(await invoke("flush_dns")))
  );
  $("#toolRecycleBtn")?.addEventListener("click", async () => {
    const ok = await confirmDialog(
      "Empty the Recycle Bin?",
      "This permanently deletes everything in the Recycle Bin. It cannot be undone.",
      "Empty Recycle Bin"
    );
    if (!ok) return;
    runTool("#toolRecycleBtn", async () => {
      const res = await invoke("empty_recycle_bin");
      return res.removedFiles
        ? `Recycle Bin emptied — freed ${fmtBytes(res.freedBytes)} (${res.removedFiles} items).`
        : "Recycle Bin was already empty.";
    });
  });
  $("#toolStorageBtn")?.addEventListener("click", () =>
    runTool("#toolStorageBtn", async () => String(await invoke("open_storage_settings")))
  );
  $("#checkAll").addEventListener("change", (e) => {
    $$("#cleanList input[type=checkbox]").forEach((cb) => (cb.checked = e.target.checked));
    updateCleanSelection();
  });

  // Performance
  $("#boostBtn").addEventListener("click", boostMemory);

  // Game Mode
  $$("#modePills .mode-pill").forEach((pill) => {
    pill.addEventListener("click", () => switchMode(pill.dataset.mode));
  });
  $("#editModeBtn").addEventListener("click", () => {
    $("#tweaksGrid").scrollIntoView({ behavior: "smooth", block: "start" });
  });
  $("#addGameBtn").addEventListener("click", addGame);
  $("#refreshGamesBtn").addEventListener("click", () => refreshGameData(true));
  $("#boostGameBtn").addEventListener("click", boostGameNow);
  $$("#catTabs .cat-tab").forEach((tab) => {
    tab.addEventListener("click", () => {
      state.gameCat = tab.dataset.cat;
      $$("#catTabs .cat-tab").forEach((t) => t.classList.toggle("active", t === tab));
      if (state.settings) {
        state.settings.tweakCategory = state.gameCat;
        persistSettings();
      }
      renderTweaks();
    });
  });
  $$("#viewTabs .view-tab").forEach((tab) => {
    tab.addEventListener("click", () => {
      state.tweakView = tab.dataset.view;
      $$("#viewTabs .view-tab").forEach((t) => t.classList.toggle("active", t === tab));
      if (state.settings) {
        state.settings.tweakView = state.tweakView;
        persistSettings();
      }
      renderTweaks();
    });
  });
  $("#tweakSort")?.addEventListener("change", (e) => {
    state.tweakSort = e.target.value;
    if (state.settings) {
      state.settings.tweakSort = state.tweakSort;
      persistSettings();
    }
    renderTweaks();
  });

  // Appearance: theme tabs + text size, saved like everything else.
  $$("#themeTabs .theme-tab").forEach((tab) => {
    tab.addEventListener("click", async () => {
      if (!state.settings) return;
      const previous = state.settings.theme;
      state.settings.theme = tab.dataset.theme;
      applyTheme();
      const saved = await persistSettings();
      if (!saved) {
        state.settings.theme = previous;
        applyTheme();
      }
    });
  });
  $("#textSize")?.addEventListener("change", async (e) => {
    if (!state.settings) return;
    const previous = state.settings.textSize;
    state.settings.textSize = e.target.value;
    applyTheme();
    const saved = await persistSettings();
    if (!saved) {
      state.settings.textSize = previous;
      applyTheme();
    }
  });
  // Device theme follows the OS live, no restart.
  if (window.matchMedia) {
    window
      .matchMedia("(prefers-color-scheme: dark)")
      .addEventListener?.("change", () => {
        if ((state.settings?.theme || "device") === "device") applyTheme();
      });
  }
  $("#restorePointCheck")?.addEventListener("change", (e) => {
    if (!state.settings) return;
    state.settings.restorePointFirst = e.target.checked;
    persistSettings();
    syncSettingUI();
  });

  // Settings
  $("#checkUpdatesBtn").addEventListener("click", () => checkForUpdates(true));
  $("#installUpdateBtn").addEventListener("click", installUpdate);

  if (isTauri && T.event && typeof T.event.listen === "function") {
    T.event.listen("clean-progress", (e) => {
      const { id } = e.payload || {};
      const row = $(`#cleanList .clean-row[data-id="${CSS.escape(id)}"]`);
      if (row) row.querySelector(".clean-state").innerHTML = `<span class="spinner"></span>`;
    }).catch(() => {});
    T.event.listen("auto-cleaned", (e) => {
      const { freedBytes, removedFiles } = e.payload || {};
      state.history.cleans.unshift({ at: Date.now(), freed: freedBytes });
      state.history.cleans = state.history.cleans.slice(0, 20);
      saveJSON("opm-history", state.history);
      renderActivity();
      toast(`Auto cleanup freed ${fmtBytes(freedBytes)}`, {
        kind: "good",
        body: `${removedFiles} files removed automatically.`,
      });
    }).catch(() => {});
    T.event.listen("auto-boost", (e) => {
      const { freedBytes } = e.payload || {};
      state.history.boosts.unshift({ at: Date.now(), freed: freedBytes });
      state.history.boosts = state.history.boosts.slice(0, 20);
      saveJSON("opm-history", state.history);
      renderActivity();
      toast(`Auto boost freed ${fmtBytes(freedBytes)}`, {
        kind: "good",
        body: "Memory usage was above 85% — working sets trimmed automatically.",
      });
    }).catch(() => {});
    T.event.listen("game-detected", (e) => {
      const p = e.payload || {};
      pushActivity({ icon: "warn", title: `${p.name || "A game"} launched`, sub: timeAgo(Date.now()) });
      if (state.page === "game") refreshGameData();
      else {
        updateGameBannerFromEvent(p.name);
      }
      toast(`${p.name || "Game"} detected`, {
        kind: "good",
        body: "Game Mode is active — your tweaks are applied.",
      });
    }).catch(() => {});
    T.event.listen("game-closed", (e) => {
      if (state.page === "game") refreshGameData();
      else updateGameBannerFromEvent(null);
    }).catch(() => {});
    T.event.listen("update-progress", (e) => onUpdateProgress(e.payload || {}));
    T.event.listen("scan-progress", (e) => {
      const { index, total, label: cat, files, sizeBytes } = e.payload || {};
      if (!total) return;
      const pct = Math.round((index / total) * 100);
      for (const [barId, labelId] of [["#optimizeBar", "#optimizeStatus"], ["#scanBar", "#scanStatus"]]) {
        const barEl = $(barId);
        const labelEl = $(labelId);
        if (barEl) {
          barEl.classList.remove("indeterminate");
          barEl.style.width = `${pct}%`;
        }
        if (labelEl && index < total) {
          labelEl.textContent =
            `Scanning ${cat}… (${index + 1}/${total})` +
            (files ? ` · ${files} files · ${fmtBytes(sizeBytes || 0)} so far` : "");
        }
      }
    }).catch(() => {});
    // Categories stream in as they finish — results appear live
    // instead of after the slowest folder.
    T.event.listen("scan-category", (e) => {
      const { item } = e.payload || {};
      if (!item || !state.scanning) return;
      const items = state.junk ? state.junk.slice() : [];
      const at = items.findIndex((i) => i.id === item.id);
      if (at >= 0) items[at] = item;
      else items.push(item);
      state.junk = items;
      renderCleanList();
      const totals = window.OPMLogic.junkTotals(items);
      $("#statJunk").textContent = fmtBytes(totals.size);
      $("#statJunkSub").textContent = `${totals.files} files found so far…`;
    }).catch(() => {});
    T.event.listen("update-installing", () => {
      $("#updateProgressLabel").textContent = "Downloaded — installing…";
    });
    T.event.listen("update-installed", () => {
      $("#updateProgressLabel").textContent = "Installed — restarting Optimakerpro…";
      toast("Update installed", { kind: "good", body: "The app will restart now." });
    });
    T.event.listen("update-failed", (e) => {
      $("#updateProgressWrap").classList.add("hidden");
      $("#checkUpdatesBtn").classList.remove("busy");
      const note = $("#updateNote");
      note.textContent = (e.payload && e.payload.message) || "Update failed.";
      note.className = "update-note muted err";
    }).catch(() => {});
  }
}

function updateGameBannerFromEvent(name) {
  const pill = $("#gmPill");
  const pillText = $("#gmPillText");
  if (name) {
    pill.classList.add("on");
    pillText.textContent = "GAME MODE ON";
    $("#gmStatusText").textContent = `${name} is running — your tweaks are active.`;
    $("#boostGameBtn").classList.remove("hidden");
  } else {
    pill.classList.remove("on");
    pillText.textContent = "NO GAME RUNNING";
    $("#gmStatusText").textContent = "Detection is on — launch a game.";
    $("#boostGameBtn").classList.add("hidden");
  }
}

/* ============================================================
   Init
   ============================================================ */

const FALLBACK_VERSION = APP_VERSION;

function platformName(id) {
  return ({ windows: "Windows", macos: "macOS", linux: "Linux" })[id] || "Desktop";
}

function architectureName(arch) {
  return ({ x86_64: "64-bit", aarch64: "ARM64", i686: "32-bit", x86: "32-bit" })[arch] || arch || "Architecture unknown";
}

function applyPlatformInfo(info = {}) {
  const detected = String(info.os || "").toLowerCase();
  const id = ({ win32: "windows", darwin: "macos" })[detected] || detected;
  const label = platformName(id);
  const arch = architectureName(info.arch);
  state.platform = { id, label, arch };

  const pill = $("#platformLabel");
  if (pill && state.systemCheck === "ready") pill.textContent = `${label} · ${arch}`;
  const summary = $("#platformSupportSummary");
  if (summary) summary.textContent = `${label} (${arch}) is supported. Features that need Windows are marked and disabled on this system.`;
  const support = $("#platformSupportList");
  if (support) {
    support.innerHTML = `
      <li><span class="support-check">✓</span><span><strong>Available here</strong><small>Live system information, process list, safe cleanup, preferences, and updates</small></span></li>
      <li class="${id === "windows" ? "" : "limited"}"><span class="support-check">${id === "windows" ? "✓" : "—"}</span><span><strong>Memory boost${id === "windows" ? "" : " · Windows only"}</strong><small>Trims reclaimable Windows working-set pages</small></span></li>
      <li class="${id === "windows" ? "" : "limited"}"><span class="support-check">${id === "windows" ? "✓" : "—"}</span><span><strong>Game tuning${id === "windows" ? "" : " · Windows only"}</strong><small>Per-game CPU affinity and Windows system tweaks</small></span></li>
      <li class="${id === "windows" ? "" : "limited"}"><span class="support-check">${id === "windows" ? "✓" : "—"}</span><span><strong>Startup apps${id === "windows" ? "" : " · Windows only"}</strong><small>View and manage Windows sign-in entries</small></span></li>`;
  }

  const windowsOnly = id !== "windows";
  const gameTools = $("#gameTools");
  const gameNotice = $("#gameUnsupported");
  if (gameTools) gameTools.classList.toggle("hidden", windowsOnly);
  if (gameNotice) {
    gameNotice.classList.toggle("hidden", !windowsOnly);
    gameNotice.textContent = windowsOnly
      ? `Game Mode and per-game system tuning are Windows features. On ${label}, you can still use live monitoring, cleanup, and the other cross-platform tools.`
      : "Game detection and Windows tuning are available on this system.";
  }

  const boostButton = $("#boostBtn");
  if (boostButton) boostButton.disabled = windowsOnly;
  const memorySummary = $("#memoryBoostSummary");
  if (memorySummary) memorySummary.textContent = windowsOnly
    ? "Windows only · Memory trimming is not available on this platform."
    : "Releases standby memory automatically when usage spikes";
  const memorySettingsRow = $("#settingsContent [data-setting='autoMemoryBoost']")?.closest(".setting-row");
  if (memorySettingsRow) {
    memorySettingsRow.classList.toggle("unavailable", windowsOnly);
    const detail = memorySettingsRow.querySelector(".setting-text span");
    if (detail && windowsOnly) detail.textContent = "Windows only · This system cannot trim Windows working sets.";
    else if (detail) detail.textContent = "Trims working sets when memory usage exceeds 85%";
  }
  const memoryTile = $(".feature-tile [data-setting='autoMemoryBoost']");
  if (memoryTile) memoryTile.closest(".feature-tile")?.classList.toggle("unavailable", windowsOnly);
  const startupSummary = $("#startupSettingSummary");
  if (startupSummary) startupSummary.textContent = windowsOnly
    ? `Windows only · This build does not change startup settings on ${label}.`
    : "Start Optimakerpro automatically when you sign in";
  const startupSettingsRow = $("#settingsContent [data-setting='launchOnStartup']")?.closest(".setting-row");
  if (startupSettingsRow) startupSettingsRow.classList.toggle("unavailable", windowsOnly);
  const memoryButton = $("#boostBtn");
  if (memoryButton) memoryButton.title = windowsOnly ? "Memory boost is available on Windows only" : "Trim reclaimable Windows working-set pages";
  const gameTileButton = $("#gameTileBtn");
  if (gameTileButton) gameTileButton.textContent = windowsOnly ? "Windows only" : "Open";
  if (windowsOnly) $("#startupList").innerHTML = `<li class="list-empty">Startup app controls are available on Windows.</li>`;
  if (state.settings) syncSettingUI();
  if (!windowsOnly && state.page === "game") refreshGameData();
}

function applyVersionLabel(version) {
  const pill = $("#versionPill");
  if (pill) pill.textContent = `v${version}`;
  const about = $("#aboutInfo");
  if (about) about.textContent = `Version ${version} · ${state.platform.id ? `${platformName(state.platform.id)} (${state.platform.arch})` : "Detecting platform…"}`;
  const foot = $("#settingsFootVersion");
  if (foot) foot.textContent = `v${version}`;
  const boot = $("#bootVersion");
  if (boot) boot.textContent = `Optimakerpro v${version}`;
  setUpdateStatus(`Current version: v${version}`);
}

async function init() {
  // Tell the boot guard the main script is alive, then paint status and
  // start stats polling FIRST — before anything that could throw. Every
  // step after that is individually guarded so one failure can never
  // leave the dashboard silently dead.
  window.__OPM_BOOTED = true;
  const step = (name, fn) => {
    try { fn(); } catch (e) { console.error(`${name} failed`, e); }
  };
  step("stats status", () =>
    setStatsStatus("Connecting to the system monitor…", false, "checking"));
  step("pollStats", () => pollStats());
  step("version label", () => applyVersionLabel(FALLBACK_VERSION));
  step("platform", () => {
    if (state.platform.id) applyPlatformInfo({ os: state.platform.id, arch: "" });
  });
  step("demo badge", () => {
    if (!isTauri) $("#demoBadge")?.classList.remove("hidden");
  });

  // Surface unexpected errors visibly — in the stats status area while
  // the dashboard has no data yet, not only as a toast.
  const surfaceError = (detail) => {
    const msg = String(detail || "Unknown error").slice(0, 140);
    if (!state.snapshot) {
      setStatsStatus(`Something glitched: ${msg} — tap Try again.`, true, "error");
      $("#scoreHeadline").textContent = "System stats are unavailable";
    }
    step("toast", () => toast("Something glitched", { kind: "err", body: msg }));
  };
  window.addEventListener("error", (e) => surfaceError(e.message || e));
  window.addEventListener("unhandledrejection", (e) => surfaceError(e.reason || e));

  step("wire", () => wire());
  step("activity", () => renderActivity());
  step("history", () => renderHistory());
  step("settings UI", () => syncSettingUI());
  loadSettings().catch((e) => console.error("settings failed", e));
  loadOptimizeState().catch((e) => console.error("optimize state failed", e));

  try {
    const info = await withTimeout(invoke("get_app_info"), 6000);
    if (info) {
      step("app info", () => {
        applyPlatformInfo(info);
        applyVersionLabel(info.version || FALLBACK_VERSION, info);
      });
    }
  } catch {
    /* keep the fallback version */
  }

  // Quiet update check well after launch, and never in silent mode.
  setTimeout(() => {
    if (!state.settings?.silentMode) {
      checkForUpdates(false).catch((e) => console.error("update check failed", e));
    }
  }, 30000);
}

init();
})();

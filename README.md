# Optimakerpro

A fast, lightweight PC optimizer built with **Tauri 2** (Rust + HTML/CSS/JS).
Small installer, tiny memory footprint, no background bloat. It opens
instantly and scans nothing until you ask.

<p align="center">
  <img src="docs/screenshots/hero.png" alt="Optimakerpro dashboard" width="620" />
</p>

## Scan first, then one toggle

1. **Scan PC** — junk categories and your current optimization states are
   checked with live progress. Nothing is changed yet.
2. **Review** — the dashboard lists exactly which optimizations are ready
   to apply (Safe ones pre-ticked, Advanced ones opt-in) and how much junk
   was found.
3. **Optimize** — one press applies the selected optimizations once. Your
   original settings (including values that didn't exist) are saved first.
4. **Reset** — the same button restores your original settings exactly and
   verifies each one. Press Optimize again any time to redo it.

Junk deletion stays separate in Cleanup and is clearly permanent — the
Optimize toggle never deletes files.

## Screenshots

| Dashboard | Scan results & Optimize |
| --- | --- |
| ![Dashboard](docs/screenshots/dashboard.png) | ![Scan results](docs/screenshots/scan-optimize.png) |

| Optimization ON — same button resets | Game Mode |
| --- | --- |
| ![Optimization on](docs/screenshots/optimize-on.png) | ![Game Mode](docs/screenshots/game-mode.png) |

| Cleanup | Performance |
| --- | --- |
| ![Cleanup](docs/screenshots/cleanup.png) | ![Performance](docs/screenshots/performance.png) |

| Settings | |
| --- | --- |
| ![Settings](docs/screenshots/settings.png) | |

## What it does

- **Junk cleanup** — scans user/system temp folders, Windows Update leftovers,
  browser caches, shader caches, thumbnail caches and crash dumps, then removes
  what you select. Only files older than an hour are touched; locked files are
  skipped automatically.
- **Memory boost (Windows only)** — trims the working sets of memory-hungry
  processes to push reclaimable pages back to the system. This control is
  disabled on macOS and Linux because this implementation uses Windows APIs.
- **Game Mode** — detects installed games (Steam, Epic, Riot or any .exe you
  add), applies per-game tweaks the moment a game launches, and offers real
  Windows optimizations organized by category:
  - *Game-specific:* Disable CPU 0, Disable E-Cores, Disable SMT/Hyperthreading
    (applied live via `SetProcessAffinityMask`), Disable Fullscreen
    Optimizations (per-game compatibility flag).
  - *FPS & Latency:* Windows Game Mode, Game DVR off, High performance power
    plan, mouse acceleration off, hardware-accelerated GPU scheduling.
  - *Network & Ping:* network throttling off, system responsiveness, Games task
    priority, Nagle's algorithm off.
  - *Quality of Life:* window animations off, startup delay removed,
    background apps disabled.
  - *Privacy & Security:* advertising ID, typing personalisation, tailored
    experiences, diagnostic data policy.
  - Modes: **Balanced**, **Performance**, **Custom** (remembered between
    launches). A preset only turns its own tweaks on — it never switches
    off optimizations you enabled yourself. Tweak cards show Safe/Advanced
    badges and restart requirements; admin tweaks ask once through a single
    UAC prompt and are verified after applying.
- **Auto Cleanup** (opt-in, off by default) — runs the safe user-level
  sweep on your schedule (2/6/12/24 h).
- **Auto Memory Boost** (opt-in, off by default) — kicks in by itself when
  memory usage passes 85%. Running games and Windows system processes are
  never trimmed.
- **Silent Mode** — pauses background activity, stats polling and
  notifications.
- **Fast, clean launch** — no process scans, game detection or junk scans
  at startup. Game detection starts when you open Game Mode; heavy work
  runs off the UI thread with honest progress.
- **Startup apps** — view and remove registry startup entries.
- **In-app updates** — the app checks GitHub releases and installs signed
  updates in one click.

Everything runs locally. No accounts, no telemetry, no paid unlocks.

## Platforms

| Platform | Available build |
|----------|-----------------|
| Windows 10/11 x64 | NSIS installer |
| Windows 10/11 x86 (32-bit) | NSIS installer |
| macOS (Apple Silicon) | DMG |
| Linux x64 | deb and AppImage |

Live system information, process lists, safe cleanup, preferences, and app
updates are cross-platform. Game detection/tuning, memory working-set trimming,
Windows startup-app management, and Windows registry/power-plan tweaks are
Windows-only. Unsupported controls are labeled and disabled on macOS and Linux.

## Build from source

Requirements: **Node.js 18+**, **Rust stable** (1.77.2+), and on Windows the
**MSVC Build Tools**.

```bash
npm install

npm run dev          # run the app in dev mode
npm run tauri build  # installer for your host architecture

# Windows installers:
npm run build:x64    # 64-bit NSIS installer
npm run build:x86    # 32-bit NSIS installer
```

The frontend is plain HTML/CSS/JS in [`ui/`](ui) — no bundler, no framework.
The backend lives in [`src-tauri/src/`](src-tauri/src).

## Releases & auto-updates

Releases are built by GitHub Actions (`.github/workflows/release.yml`) on tag
pushes (`optimakerpro-v1.1.0`, ...) or manual dispatch. A `Release v…` commit
on `main` creates the version tag, and the tag push runs the single release
build. One release contains:

- `Optimakerpro_<version>_x64-setup.exe` (64-bit)
- `Optimakerpro_<version>_x86-setup.exe` (32-bit)
- macOS DMG, Linux deb/AppImage
- `latest.json` — the update manifest (both Windows entries merged, signatures
  from the build)

The app points at
`https://github.com/Makerxm800/Optimakerpro/releases/latest/download/latest.json`.

Update artifacts are signed with minisign. Store these two repository secrets:

| Secret | Value |
|--------|-------|
| `TAURI_SIGNING_PRIVATE_KEY` | The private signing key (minisign format) |
| `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` | Leave empty (the project key has no password) |

The public key is baked into `src-tauri/tauri.conf.json`. Regenerate a keypair
with:

```bash
npx tauri signer generate -w ~/.tauri/optimakerpro.key --password ""
```

## Repo layout

```
ui/                  frontend (index.html, style.css, main.js, logo.png)
docs/screenshots/    product screenshots used in this README
src-tauri/
  src/               Rust backend (commands, cleaner, guard, updater glue)
  capabilities/      Tauri permission set
  icons/             generated icon set (from appicon-src.png)
scripts/             release helper (merges 32-bit entry into latest.json)
.github/workflows/   checks.yml (cargo check) + release.yml (installer builds)
```

## License

MIT — see [LICENSE](LICENSE).

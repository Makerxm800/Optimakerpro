/* Optimakerpro pure logic — no DOM, no Tauri.
   Loaded before main.js in the app; also unit-tested directly with
   `node --test tests/` so scan/score/report behavior is verified
   without a running window. */
(function (global) {
  "use strict";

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

  /* Health score from real measurements only: CPU load, memory load,
     free disk space, and junk found by the last scan. Before any scan
     the junk term is unknown and contributes nothing (the UI says so).
     Returns { score, factors } so the UI can show its working. */
  function computeHealthScore(snap, junkItems) {
    if (!snap || !snap.mem_total_bytes) return null;
    const memPct = (snap.mem_used_bytes / snap.mem_total_bytes) * 100;
    const cpuPct = Math.max(0, Math.min(100, snap.cpu_usage || 0));
    const mainDisk = (snap.disks || [])
      .slice()
      .sort((a, b) => b.total_bytes - a.total_bytes)[0];
    const freePct = mainDisk && mainDisk.total_bytes
      ? (mainDisk.free_bytes / mainDisk.total_bytes) * 100
      : null;
    const factors = [];
    let penalty = cpuPct * 0.3 + memPct * 0.35;
    factors.push(`CPU ${Math.round(cpuPct)}%`);
    factors.push(`memory ${Math.round(memPct)}%`);
    if (freePct !== null) {
      factors.push(`disk ${Math.round(freePct)}% free`);
      if (freePct < 10) penalty += 18;
      else if (freePct < 20) penalty += 9;
      else if (freePct < 30) penalty += 4;
    }
    if (Array.isArray(junkItems)) {
      const gb = junkItems.reduce((a, b) => a + (b.size_bytes || 0), 0) / 1024 ** 3;
      penalty += Math.min(15, gb * 2);
      factors.push(`${fmtBytes(gb * 1024 ** 3)} junk found`);
    } else {
      factors.push("junk not scanned yet");
    }
    const score = Math.max(5, Math.min(100, Math.round(100 - penalty)));
    return { score, factors };
  }

  /* Combine the independent parts of a scan. Each part may succeed or
     fail on its own; the scan as a whole is usable when at least one
     part succeeded, and Optimize is ready when the tweak catalog and
     states both loaded — a junk failure must never block it, and a
     tweak failure must never hide junk results. */
  function summarizeScanParts(parts) {
    const junkOk = !!(parts.junk && parts.junk.ok);
    const catalogOk = !!(parts.catalog && parts.catalog.ok);
    const statesOk = !!(parts.states && parts.states.ok);
    const errors = [];
    for (const [name, part] of Object.entries(parts)) {
      if (part && !part.ok && part.error) errors.push({ part: name, error: String(part.error) });
    }
    return {
      junkOk,
      catalogOk,
      statesOk,
      optimizeReady: catalogOk && statesOk,
      anyOk: junkOk || catalogOk || statesOk,
      partial: errors.length > 0 && (junkOk || catalogOk || statesOk),
      errors,
    };
  }

  function junkTotals(items) {
    const list = items || [];
    return {
      size: list.reduce((a, b) => a + (b.size_bytes || 0), 0),
      files: list.reduce((a, b) => a + (b.file_count || 0), 0),
      recentSize: list.reduce((a, b) => a + (b.recent_bytes || 0), 0),
      recentFiles: list.reduce((a, b) => a + (b.recent_count || 0), 0),
      withJunk: list.filter((i) => i.size_bytes > 0).length,
      failed: list.filter((i) => i.error && i.size_bytes === 0).length,
      truncated: list.filter((i) => i.truncated).length,
    };
  }

  /* Plain-text diagnostics + scan report the user can copy or save and
     send for support. Built only from data the app really measured;
     every per-category error is included verbatim. */
  function buildReport(data) {
    const lines = [];
    lines.push("Optimakerpro diagnostics report");
    lines.push(`Generated: ${data.generatedAt || new Date().toISOString()}`);
    lines.push(`App version: ${data.version || "unknown"}`);
    lines.push(`Platform: ${data.platform || "unknown"}`);
    if (data.snapshot) {
      const s = data.snapshot;
      lines.push(
        `System: ${s.os_name || ""} ${s.os_version || ""} · ${s.cpu_name || ""} · ${s.cpu_cores || "?"} cores`
      );
      lines.push(
        `Memory: ${fmtBytes(s.mem_used_bytes)} of ${fmtBytes(s.mem_total_bytes)} used · CPU ${Math.round(s.cpu_usage || 0)}% · ${s.process_count || "?"} processes`
      );
      for (const d of s.disks || []) {
        lines.push(`Disk ${d.mount}: ${fmtBytes(d.free_bytes)} free of ${fmtBytes(d.total_bytes)}`);
      }
    } else {
      lines.push("System: no live snapshot available");
    }
    if (data.score) {
      lines.push(`Health score: ${data.score.score} (${(data.score.factors || []).join(", ")})`);
    }
    lines.push("");
    if (data.scannedAt) {
      lines.push(`Last scan: ${new Date(data.scannedAt).toISOString()}${data.scanCancelled ? " (cancelled — partial)" : ""}`);
    } else {
      lines.push("Last scan: never run in this session");
    }
    for (const err of data.scanErrors || []) {
      lines.push(`Scan part failed — ${err.part}: ${err.error}`);
    }
    for (const item of data.junk || []) {
      let line = `- ${item.label}: ${fmtBytes(item.size_bytes)} in ${item.file_count} files`;
      if (item.recent_count) {
        line += `; ${fmtBytes(item.recent_bytes)} in ${item.recent_count} files too recent (<1h, left alone)`;
      }
      if (item.unreadable) line += `; ${item.unreadable} unreadable`;
      if (item.truncated) line += "; TRUNCATED (lower bound)";
      if (item.error) line += `; note: ${item.error}`;
      lines.push(line);
    }
    if (data.optimize) {
      lines.push("");
      lines.push(
        data.optimize.applied
          ? `Optimization: ON (${(data.optimize.tweak_ids || []).length} tweaks: ${(data.optimize.tweak_ids || []).join(", ")})`
          : "Optimization: OFF"
      );
    }
    if (data.tweakStates) {
      const active = Object.values(data.tweakStates).filter((t) => t.active).length;
      lines.push(`Tweaks active: ${active} of ${Object.keys(data.tweakStates).length}`);
      for (const t of Object.values(data.tweakStates)) {
        if (t.error) lines.push(`- tweak ${t.id}: ${t.error}`);
      }
    }
    if (data.update) {
      lines.push(
        `Updates: source=${data.update.source || "?"} available=${!!data.update.available} version=${data.update.version || "-"}`
      );
    }
    lines.push("");
    lines.push("No personal files are listed in this report — only totals and errors.");
    return lines.join("\n");
  }

  /* Optimizations lists: Recommended (curated, best first) vs All
     (complete catalog, nothing dropped), category filter, and sort.
     Recommended/Impact order by real impact then safe-first; Newest
     puts the latest catalog additions first; Name is A-Z. */
  function sortTweaks(catalog, opts) {
    const { view = "recommended", sort = "recommended", category = "all" } = opts || {};
    let items = (catalog || []).filter(
      (d) => category === "all" || d.category === category
    );
    if (view === "recommended") items = items.filter((d) => d.recommended);
    const byImpact = (a, b) =>
      (b.impact || 0) - (a.impact || 0) ||
      (a.badge === b.badge ? 0 : a.badge === "safe" ? -1 : 1) ||
      a.title.localeCompare(b.title);
    const sorted = items.slice();
    if (sort === "name") sorted.sort((a, b) => a.title.localeCompare(b.title));
    else if (sort === "newest")
      sorted.sort((a, b) => (b.added || 0) - (a.added || 0) || byImpact(a, b));
    else sorted.sort(byImpact); // recommended + impact
    return sorted;
  }

  /* Fresh install: every toggle OFF, nothing pre-selected. */
  function freshDefaults() {
    return {
      autoMemoryBoost: false,
      autoCleanup: false,
      silentMode: false,
      launchOnStartup: false,
      reduceAnimations: false,
      restorePointFirst: false,
      confirmBeforeClean: false,
      selectedTweaks: [],
      theme: "device",
    };
  }

  /* Resolve the theme setting to what actually renders. */
  function resolveTheme(setting, systemPrefersDark) {
    if (setting === "light" || setting === "dark") return setting;
    return systemPrefersDark ? "dark" : "light"; // device
  }

  const api = {
    fmtBytes,
    computeHealthScore,
    summarizeScanParts,
    junkTotals,
    buildReport,
    sortTweaks,
    freshDefaults,
    resolveTheme,
  };
  global.OPMLogic = api;
  if (typeof module !== "undefined" && module.exports) module.exports = api;
})(typeof window !== "undefined" ? window : globalThis);

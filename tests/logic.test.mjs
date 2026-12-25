import { test } from "node:test";
import assert from "node:assert/strict";
import { createRequire } from "node:module";

const require = createRequire(import.meta.url);
const logic = require("../ui/logic.js");

const snap = {
  os_name: "Windows",
  os_version: "11",
  cpu_name: "8-Core",
  cpu_cores: 8,
  cpu_usage: 10,
  mem_total_bytes: 16e9,
  mem_used_bytes: 8e9,
  process_count: 200,
  disks: [{ mount: "C:\\", total_bytes: 1e12, free_bytes: 5e11 }],
};

test("health score derives from real inputs and shows factors", () => {
  const before = logic.computeHealthScore(snap, null);
  assert.ok(before.score > 70);
  assert.ok(before.factors.some((f) => f.includes("not scanned")));
  const junky = logic.computeHealthScore(snap, [{ size_bytes: 5 * 1024 ** 3 }]);
  assert.ok(junky.score < before.score, "junk lowers the score");
  const fullDisk = logic.computeHealthScore(
    { ...snap, disks: [{ mount: "C:\\", total_bytes: 1e12, free_bytes: 1e10 }] },
    []
  );
  assert.ok(fullDisk.score < before.score, "nearly-full disk lowers the score");
  assert.equal(logic.computeHealthScore(null, []), null);
});

test("scan parts: one failure never blocks the rest", () => {
  // Junk succeeded, tweak states failed -> junk usable, optimize not ready.
  let s = logic.summarizeScanParts({
    junk: { ok: true },
    catalog: { ok: true },
    states: { ok: false, error: "powercfg hung" },
  });
  assert.equal(s.junkOk, true);
  assert.equal(s.optimizeReady, false);
  assert.equal(s.partial, true);
  assert.equal(s.errors[0].part, "states");

  // Junk failed, tweaks fine -> Optimize still ready.
  s = logic.summarizeScanParts({
    junk: { ok: false, error: "cancelled" },
    catalog: { ok: true },
    states: { ok: true },
  });
  assert.equal(s.optimizeReady, true);
  assert.equal(s.anyOk, true);

  // Everything failed -> not usable, all errors kept.
  s = logic.summarizeScanParts({
    junk: { ok: false, error: "a" },
    catalog: { ok: false, error: "b" },
    states: { ok: false, error: "c" },
  });
  assert.equal(s.anyOk, false);
  assert.equal(s.errors.length, 3);
});

test("junk totals include recent and failed categories", () => {
  const t = logic.junkTotals([
    { size_bytes: 100, file_count: 2, recent_bytes: 50, recent_count: 1 },
    { size_bytes: 0, file_count: 0, error: "Folder not found" },
    { size_bytes: 25, file_count: 1, truncated: true },
  ]);
  assert.equal(t.size, 125);
  assert.equal(t.files, 3);
  assert.equal(t.recentFiles, 1);
  assert.equal(t.failed, 1);
  assert.equal(t.truncated, 1);
});

test("report contains per-category errors and no invented data", () => {
  const text = logic.buildReport({
    generatedAt: "2026-12-24T00:00:00Z",
    version: "1.2.0",
    platform: "Windows · 64-bit",
    snapshot: snap,
    scannedAt: Date.parse("2026-12-24T00:00:00Z"),
    scanErrors: [{ part: "states", error: "powercfg timed out" }],
    junk: [
      {
        label: "Temporary files",
        size_bytes: 1024,
        file_count: 3,
        recent_bytes: 2048,
        recent_count: 2,
        unreadable: 1,
        error: null,
      },
      { label: "Recycle Bin", size_bytes: 0, file_count: 0, error: "Folder not found" },
    ],
    optimize: { applied: false, tweak_ids: [] },
  });
  assert.match(text, /App version: 1\.2\.0/);
  assert.match(text, /Scan part failed — states: powercfg timed out/);
  assert.match(text, /too recent/);
  assert.match(text, /Recycle Bin.*Folder not found/);
  assert.match(text, /Optimization: OFF/);
});

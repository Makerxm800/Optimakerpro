/* Optimakerpro boot guard — loaded before logic.js/main.js.
   If the main script fails to load or throws before init() runs, the
   dashboard must say so visibly instead of sitting on the static
   "Connecting to your system…" placeholder forever. No inline script
   (CSP is script-src 'self'), so this tiny file does that job. */
(function () {
  "use strict";
  // Re-running this script (double load) must not reset the booted flag
  // or stack duplicate listeners/watchdogs after main.js has started.
  if (window.__OPM_BOOT_GUARD) return;
  window.__OPM_BOOT_GUARD = true;
  if (typeof window.__OPM_BOOTED === "undefined") window.__OPM_BOOTED = false;

  function el(id) {
    return document.getElementById(id);
  }

  function showBootError(detail) {
    if (window.__OPM_BOOTED) return; // main.js owns the UI now
    var status = el("statsStatus");
    if (status) {
      status.textContent =
        "The app interface didn't finish starting" +
        (detail ? ` (${detail})` : "") +
        ". Tap Try again to reload it.";
      status.classList.add("error");
    }
    var headline = el("scoreHeadline");
    if (headline) headline.textContent = "Startup problem";
    var label = el("platformLabel");
    if (label) label.textContent = "Startup failed";
    var pill = el("platformPill");
    if (pill) {
      pill.classList.remove("is-checking", "is-ready", "is-preview");
      pill.classList.add("is-error");
    }
    var retry = el("retryStatsBtn");
    if (retry) retry.classList.remove("hidden");
  }

  // Immediate visible sign of life, before any other script runs.
  var status = el("statsStatus");
  if (status) status.textContent = "Starting Optimakerpro…";
  var label = el("platformLabel");
  if (label) label.textContent = "Checking system";
  var pill = el("platformPill");
  if (pill) pill.classList.add("is-checking");

  window.addEventListener("error", function (e) {
    // Resource load errors (a script that 404s) have no message.
    var target = e && e.target;
    if (target && target !== window && target.tagName === "SCRIPT") {
      showBootError("a script failed to load");
    } else if (!window.__OPM_BOOTED) {
      showBootError(String((e && e.message) || "script error").slice(0, 120));
    }
  }, true);
  window.addEventListener("unhandledrejection", function (e) {
    if (!window.__OPM_BOOTED) {
      showBootError(String((e && e.reason) || "startup error").slice(0, 120));
    }
  });

  var retry = el("retryStatsBtn");
  if (retry) {
    retry.addEventListener("click", function () {
      if (!window.__OPM_BOOTED) window.location.reload();
    });
  }

  // Watchdog: main.js sets __OPM_BOOTED at the top of init(). If that
  // never happens, say so instead of spinning silently.
  setTimeout(function () {
    if (!window.__OPM_BOOTED) showBootError("startup timed out");
  }, 8000);
})();

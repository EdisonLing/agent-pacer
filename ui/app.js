(() => {
  const DEFAULT_BASE = "http://127.0.0.1:47821";
  const PROVIDER_NAMES = {
    claude: "Claude Code",
    codex: "Codex CLI",
    agy: "Antigravity",
  };
  const GROUP_NAMES = {
    gemini: "Gemini",
    claude_gpt: "Claude & GPT",
  };

  const VIEW_STYLE_KEY = "agentpacer.viewStyle";
  const SHOW_AGY_3P_KEY = "agentpacer.showAgyThirdParty";
  const EFFECTS_LEVEL_KEY = "agentpacer.effectsLevel";
  const DISMISSED_SETUP_KEY = "agentpacer.dismissedSetupSig";
  const RING_RADIUS = 25;
  const RING_CIRCUMFERENCE = 2 * Math.PI * RING_RADIUS;

  let apiBase = DEFAULT_BASE;
  let lastReport = null;
  let eventSource = null;
  let showAgyThirdParty = localStorage.getItem(SHOW_AGY_3P_KEY) === "true";
  let ringMode = localStorage.getItem(VIEW_STYLE_KEY) === "rings";
  let effectsLevel = localStorage.getItem(EFFECTS_LEVEL_KEY) === "glow" ? "glow" : "low";
  let enabledProviders = ["claude", "codex", "agy"];
  let pacingMode = "linear";
  let autoRefreshOnReset = true;
  let overlayFadeMode = "auto";

  const providersEl = document.getElementById("providers");
  const topbarEl = document.querySelector(".topbar");
  const viewBtn = document.getElementById("view-btn");
  const overlayBtn = document.getElementById("overlay-btn");
  const refreshBtn = document.getElementById("refresh-btn");
  const settingsBtn = document.getElementById("settings-btn");
  const closeBtn = document.getElementById("close-btn");
  const setupNudgeEl = document.getElementById("setup-nudge");
  const setupNudgeEnableBtn = document.getElementById("setup-nudge-enable");
  const setupNudgeDismissBtn = document.getElementById("setup-nudge-dismiss");
  const settingsPanel = document.getElementById("settings-panel");
  const settingsCloseBtn = document.getElementById("settings-close-btn");
  const settingsMsgEl = document.getElementById("settings-msg");
  const enableAllHooksBtn = document.getElementById("enable-all-hooks-btn");
  const settingRingBtn = document.getElementById("setting-ring-mode");
  const fadeModeButtons = Array.from(document.querySelectorAll("[data-fade-mode]"));
  const settingAgy3pBtn = document.getElementById("setting-agy-3p");
  const settingAutoRefreshBtn = document.getElementById("setting-auto-refresh");
  const settingPacingBtn = document.getElementById("setting-pacing-mode");
  const settingEffectsBtn = document.getElementById("setting-effects");
  const codexHookBadgeEl = document.getElementById("codex-hook-badge");
  const btnLabel = refreshBtn.querySelector(".btn-label");
  const bannerEl = document.getElementById("status-banner");
  const sseDotEl = document.getElementById("sse-dot");
  const generatedEl = document.getElementById("generated-at");
  const globalPacingEl = document.getElementById("global-pacing");

  async function resolveApiBase() {
    try {
      const invoke = window.__TAURI__?.core?.invoke;
      if (invoke) {
        apiBase = await invoke("server_base_url");
      }
    } catch {
      apiBase = DEFAULT_BASE;
    }
  }

  function showBanner(msg) {
    if (!msg) {
      bannerEl.classList.add("hidden");
      bannerEl.textContent = "";
      return;
    }
    bannerEl.textContent = msg;
    bannerEl.classList.remove("hidden");
  }

  function setRefreshing(active, label = "Refresh") {
    refreshBtn.disabled = active;
    refreshBtn.classList.toggle("loading", active);
    btnLabel.textContent = active ? "Refreshing…" : label;
  }

  function providerAgeSeconds(p, nowMs = Date.now()) {
    if (p.observed_at) {
      const observedMs = Date.parse(p.observed_at);
      if (Number.isFinite(observedMs)) {
        return Math.max(0, Math.floor((nowMs - observedMs) / 1000));
      }
    }
    if (typeof p.stale_seconds === "number" && Number.isFinite(p.stale_seconds)) {
      const generatedMs = lastReport?.generated_at ? Date.parse(lastReport.generated_at) : NaN;
      const sinceReport = Number.isFinite(generatedMs)
        ? Math.max(0, Math.floor((nowMs - generatedMs) / 1000))
        : 0;
      return Math.max(0, Math.floor(p.stale_seconds) + sinceReport);
    }
    return null;
  }

  function formatAgeBucket(seconds) {
    if (seconds == null) return "—";
    if (seconds < 60) return "now";
    if (seconds < 300) return "<5m";
    if (seconds < 900) return "<15m";
    if (seconds < 3600) return "<1h";
    if (seconds < 43200) return `<${Math.floor(seconds / 3600) + 1}h`;
    return ">12h";
  }

  function formatWindowLabel(w) {
    if (!w.model_group) return w.name;
    if (!showAgyThirdParty && w.model_group === "gemini") return w.name;
    const group = GROUP_NAMES[w.model_group] || w.model_group;
    return `${group} · ${w.name}`;
  }

  function isWindowResetPassed(w, nowMs = Date.now()) {
    return Boolean(w.reset_passed || (w.resets_at && Date.parse(w.resets_at) <= nowMs));
  }

  function formatCountdown(w) {
    if (!w.resets_at) return "Unused";
    if (isWindowResetPassed(w)) return "Reset (unverified)";
    const secs = Math.max(0, Math.floor((Date.parse(w.resets_at) - Date.now()) / 1000));
    if (secs <= 0) return "Reset (unverified)";
    if (secs < 60) return "Resets in < 1m";
    if (secs < 3600) return `Resets in ${Math.floor(secs / 60)}m`;
    if (secs < 86400) {
      const h = Math.floor(secs / 3600);
      const m = Math.floor((secs % 3600) / 60);
      return m === 0 ? `Resets in ${h}h` : `Resets in ${h}h ${m}m`;
    }
    const d = Math.floor(secs / 86400);
    const h = Math.floor((secs % 86400) / 3600);
    return h === 0 ? `Resets in ${d}d` : `Resets in ${d}d ${h}h`;
  }

  function formatExpiryDuration(seconds) {
    const secs = Math.max(0, Math.floor(seconds));
    if (secs < 60) return "< 1m";
    if (secs < 3600) return `${Math.floor(secs / 60)}m`;
    if (secs < 86400) {
      const h = Math.floor(secs / 3600);
      const m = Math.floor((secs % 3600) / 60);
      return m === 0 ? `${h}h` : `${h}h ${m}m`;
    }
    const d = Math.floor(secs / 86400);
    const h = Math.floor((secs % 86400) / 3600);
    return h === 0 ? `${d}d` : `${d}d ${h}h`;
  }

  function resolveResetCreditsDisplay(p, nowMs = Date.now()) {
    const rc = p.reset_credits;
    if (!rc || !rc.available_count || rc.available_count <= 0) return null;

    let count = rc.available_count;
    let expiresAtMs = rc.soonest_expires_at ? Date.parse(rc.soonest_expires_at) : NaN;
    let remainingSecs = Number.isFinite(expiresAtMs)
      ? Math.floor((expiresAtMs - nowMs) / 1000)
      : typeof rc.expires_in_seconds === "number" && Number.isFinite(rc.expires_in_seconds)
        ? Math.floor(rc.expires_in_seconds)
        : null;

    if (Number.isFinite(expiresAtMs) && remainingSecs != null && remainingSecs <= 0) {
      if (count <= 1) return null;
      count -= 1;
      expiresAtMs = NaN;
      remainingSecs = null;
    }

    let tier = "ok";
    if (remainingSecs != null) {
      if (remainingSecs <= 48 * 3600) {
        tier = "crit";
      } else if (remainingSecs <= 7 * 86400) {
        tier = "warn";
      }
    }

    const noun = count === 1 ? "free reset" : "free resets";
    let tooltip;
    if (remainingSecs != null) {
      const verb = count > 1 ? "Soonest expires" : "Expires";
      const localDate = Number.isFinite(expiresAtMs)
        ? ` (${new Date(expiresAtMs).toLocaleString()})`
        : "";
      tooltip = `${count} ${noun} available · ${verb} in ${formatExpiryDuration(remainingSecs)}${localDate}`;
    } else {
      tooltip = `${count} ${noun} available · No expiration date`;
    }

    return { count, tier, tooltip };
  }

  function freshnessAgeText(p, nowMs = Date.now()) {
    if (
      p.freshness === "unavailable" &&
      !p.observed_at &&
      p.stale_seconds == null
    ) {
      return "—";
    }
    return formatAgeBucket(providerAgeSeconds(p, nowMs));
  }

  function freshnessTooltip(p) {
    if (p.observed_at) {
      const when = new Date(p.observed_at).toLocaleString();
      const src = p.source ? ` via ${p.source}` : "";
      const resetNote =
        p.freshness === "reset_passed"
          ? " (reset passed; showing optimistic 100%)"
          : "";
      return `Last updated ${when}${src}${resetNote}`;
    }
    if (p.freshness === "unavailable") {
      return p.error || "Provider unavailable";
    }
    return "No snapshot recorded yet";
  }

  function barClass(remainingPct) {
    if (remainingPct <= 15) return "crit";
    if (remainingPct <= 40) return "warn";
    return "ok";
  }

  function expectedRemainingPct(w, nowMs = Date.now()) {
    if (isWindowResetPassed(w, nowMs) || !w.resets_at) return null;
    if (
      pacingMode === "smart" &&
      w.name === "7d" &&
      typeof w.pacing?.expected_remaining_pct === "number"
    ) {
      return Math.max(0, Math.min(100, w.pacing.expected_remaining_pct));
    }
    const mins = w.window_minutes || (w.name === "5h" ? 300 : w.name === "7d" ? 10080 : null);
    if (!mins || mins <= 0) {
      return typeof w.pacing?.expected_remaining_pct === "number"
        ? w.pacing.expected_remaining_pct
        : null;
    }
    const secsLeft = Math.max(0, (Date.parse(w.resets_at) - nowMs) / 1000);
    const totalSecs = mins * 60;
    return Math.max(0, Math.min(100, (secsLeft / totalSecs) * 100));
  }

  function formatPaceDetail(remaining, expected, isSmart = false) {
    if (expected == null) return "";
    const delta = Math.round(remaining - expected);
    const sign = delta >= 0 ? "+" : "";
    const ratio = (remaining / Math.max(1, expected)).toFixed(2);
    const prefix = isSmart ? "smart " : "";
    return ` · ${prefix}pace target ${Math.round(expected)}% (${sign}${delta}%, ${ratio}x)`;
  }

  function renderWindowRow(w, nowMs = Date.now()) {
    const resetPassed = isWindowResetPassed(w, nowMs);
    const row = document.createElement("div");
    row.className = resetPassed ? "window-row reset-unverified" : "window-row";

    const meta = document.createElement("div");
    meta.className = "window-meta";

    const label = document.createElement("span");
    label.className = "window-label";
    label.textContent = formatWindowLabel(w);

    const rawRemaining = Math.max(
      0,
      Math.min(100, w.remaining_pct ?? 100 - w.used_pct)
    );
    const remaining = resetPassed ? 100 : rawRemaining;
    const expected = expectedRemainingPct(w, nowMs);
    const isSmart = pacingMode === "smart" && w.name === "7d";
    const paceDetail = formatPaceDetail(remaining, expected, isSmart);
    const usedRounded = Math.round(w.used_pct);

    const stats = document.createElement("span");
    stats.className = "window-stats";
    if (resetPassed) {
      stats.title = `Reset passed — showing 100% optimistically (last observed: ${usedRounded}% used)`;
    } else if (w.resets_at) {
      stats.title = `${usedRounded}% used${paceDetail} · Local reset: ${new Date(
        w.resets_at
      ).toLocaleString()}`;
    } else {
      stats.title = `${usedRounded}% used`;
    }

    const pctStrong = document.createElement("strong");
    pctStrong.textContent = `${Math.round(remaining)}% left`;
    stats.append(pctStrong, document.createTextNode(` · ${formatCountdown(w)}`));

    meta.append(label, stats);

    const track = document.createElement("div");
    track.className = "bar-track";
    const fill = document.createElement("div");
    fill.className = `bar-fill ${barClass(remaining)}`;
    fill.style.width = `${remaining}%`;
    track.append(fill);

    if (expected != null) {
      const gap = remaining - expected;
      if (gap > 0.5) {
        const surplus = document.createElement("span");
        surplus.className = "bar-pace-surplus";
        surplus.style.left = `${expected.toFixed(1)}%`;
        surplus.style.width = `${gap.toFixed(1)}%`;
        track.append(surplus);
      } else if (gap < -0.5) {
        const deficit = document.createElement("span");
        deficit.className = "bar-pace-deficit";
        deficit.style.left = `${remaining.toFixed(1)}%`;
        deficit.style.width = `${(-gap).toFixed(1)}%`;
        track.append(deficit);
      }
      const tick = document.createElement("span");
      tick.className = "bar-pace-tick";
      tick.style.left = `${expected.toFixed(1)}%`;
      track.append(tick);
    }

    row.append(meta, track);
    return row;
  }

  function compactCountdown(w) {
    if (isWindowResetPassed(w)) return "Reset";
    if (!w.resets_at) return "Unused";
    return formatCountdown(w).replace(/^Resets in /, "");
  }

  function setSwitchUi(btn, enabled) {
    if (!btn) return;
    const on = Boolean(enabled);
    btn.textContent = on ? "On" : "Off";
    btn.classList.toggle("on", on);
    btn.classList.toggle("off", !on);
    btn.setAttribute("aria-pressed", String(on));
  }

  function showSettingsMsg(msg, isError = false) {
    if (!settingsMsgEl) return;
    if (!msg) {
      settingsMsgEl.textContent = "";
      settingsMsgEl.classList.add("hidden");
      settingsMsgEl.classList.remove("error");
      return;
    }
    settingsMsgEl.textContent = msg;
    settingsMsgEl.classList.remove("hidden");
    settingsMsgEl.classList.toggle("error", isError);
  }

  function applyRingModeUi(active) {
    ringMode = active;
    document.documentElement.classList.toggle("ring-mode", active);
    document.body.classList.toggle("ring-mode", active);
    viewBtn.textContent = active ? "Bars" : "Rings";
    setSwitchUi(settingRingBtn, active);
  }

  function applyAutoRefreshUi(enabled) {
    autoRefreshOnReset = Boolean(enabled);
    setSwitchUi(settingAutoRefreshBtn, autoRefreshOnReset);
  }

  function applyAgyThirdPartyUi(enabled) {
    showAgyThirdParty = Boolean(enabled);
    setSwitchUi(settingAgy3pBtn, showAgyThirdParty);
  }

  function applyOverlayFadeModeUi(mode) {
    const normalized = mode === "monitor" || mode === "hover" ? mode : "auto";
    overlayFadeMode = normalized;
    for (const btn of fadeModeButtons) {
      const active = btn.dataset.fadeMode === normalized;
      btn.classList.toggle("active", active);
      btn.setAttribute("aria-pressed", String(active));
    }
  }

  function applyPacingModeUi(mode) {
    pacingMode = mode === "smart" ? "smart" : "linear";
    const smart = pacingMode === "smart";
    if (settingPacingBtn) {
      settingPacingBtn.textContent = smart ? "Smart" : "Linear";
      settingPacingBtn.classList.toggle("on", smart);
      settingPacingBtn.classList.toggle("off", !smart);
      settingPacingBtn.setAttribute("aria-pressed", String(smart));
    }
  }

  function applyOverlayUi(active) {
    const enabled = Boolean(active);
    document.documentElement.classList.toggle("overlay-mode", enabled);
    document.body.classList.toggle("overlay-mode", enabled);
    if (enabled) {
      closeSettingsPanel();
    } else {
      document.documentElement.classList.remove("overlay-hovered");
      document.body.classList.remove("overlay-hovered");
    }
  }

  function applyEffectsUi(level) {
    effectsLevel = level === "glow" ? "glow" : "low";
    const glow = effectsLevel === "glow";
    document.documentElement.classList.toggle("effects-glow", glow);
    document.body.classList.toggle("effects-glow", glow);
    if (settingEffectsBtn) {
      settingEffectsBtn.textContent = glow ? "Glow" : "Low";
      settingEffectsBtn.classList.toggle("on", glow);
      settingEffectsBtn.classList.toggle("off", !glow);
      settingEffectsBtn.setAttribute("aria-pressed", String(glow));
    }
  }

  function renderEnabledProvidersUi(list) {
    if (Array.isArray(list) && list.length > 0) {
      enabledProviders = list;
    }
    for (const btn of document.querySelectorAll("[data-provider-toggle]")) {
      const p = btn.dataset.providerToggle;
      const enabled = enabledProviders.includes(p);
      btn.dataset.enabled = String(enabled);
      setSwitchUi(btn, enabled);
    }
  }

  function renderSetupStatus(status) {
    if (!status) return;
    const map = {
      claude: status.claude_hook,
      "claude-ide": status.claude_ide_hook,
      agy: status.agy_hook,
      "agy-ide": status.agy_ide_hook,
      autostart: status.autostart,
    };

    const detectedMap = {
      claude: Boolean(status.claude_cli_installed),
      "claude-ide": Boolean(status.claude_cli_installed),
      agy: Boolean(status.agy_cli_installed),
      "agy-ide": Boolean(status.agy_cli_installed || status.agy_conversations_exists),
      autostart: true,
    };

    for (const btn of document.querySelectorAll("[data-setup-target]")) {
      const target = btn.dataset.setupTarget;
      const enabled = Boolean(map[target]);
      const detected = Boolean(detectedMap[target]);
      btn.dataset.enabled = String(enabled);
      setSwitchUi(btn, enabled);
      const targetRequiresCli =
        target !== "autostart" &&
        !(target === "agy-ide" && status.agy_ide_requires_cli === false);
      const cliMissing = !status.cli_binary_available && targetRequiresCli;
      const toolMissing = !detected && !enabled;
      btn.disabled = cliMissing || toolMissing;
      btn.title = toolMissing ? "Tool not detected on this machine" : "";
    }

    if (enableAllHooksBtn) {
      const anyDetected = Boolean(
        status.claude_cli_installed || status.agy_cli_installed || status.agy_conversations_exists
      );
      const needsCli = Boolean(status.claude_cli_installed || status.agy_cli_installed);
      enableAllHooksBtn.disabled = !anyDetected || (needsCli && !status.cli_binary_available);
    }

    const hintClaude = document.getElementById("hint-claude");
    if (hintClaude) {
      hintClaude.textContent = status.claude_cli_installed
        ? "statusLine instant updates (CLI found)"
        : "Claude CLI not found on PATH";
    }
    const hintClaudeIde = document.getElementById("hint-claude-ide");
    if (hintClaudeIde) {
      hintClaudeIde.textContent = status.claude_cli_installed
        ? "VS Code / JetBrains Stop hook"
        : "Claude CLI not detected";
    }
    const hintAgy = document.getElementById("hint-agy");
    if (hintAgy) {
      hintAgy.textContent = status.agy_cli_installed
        ? "statusLine instant updates (CLI found)"
        : "agy CLI not found on PATH";
    }
    const hintAgyIde = document.getElementById("hint-agy-ide");
    if (hintAgyIde) {
      if (status.agy_ide_strategy === "conversations_watcher") {
        hintAgyIde.textContent = status.agy_conversations_exists
          ? "Zero-flash watcher (~/.gemini/antigravity/conversations)"
          : "Antigravity folder not detected";
      } else {
        hintAgyIde.textContent = "Global hooks.json Stop trigger";
      }
    }
    const codexDetected = Boolean(status.codex_sessions_exists || status.codex_home_exists);
    const hintCodex = document.getElementById("hint-codex");
    if (hintCodex) {
      hintCodex.textContent = codexDetected
        ? "Watching ~/.codex (CLI & app)"
        : "Codex not detected yet";
    }
    if (codexHookBadgeEl) {
      codexHookBadgeEl.textContent = codexDetected ? "Active" : "Waiting";
      codexHookBadgeEl.classList.toggle("missing", !codexDetected);
    }

    if (!status.cli_binary_available) {
      showSettingsMsg(
        "agentpacer.exe CLI binary not found next to tray app; build or install agentpacer-cli to toggle hooks.",
        true
      );
    }

    if (setupNudgeEl && setupNudgeEnableBtn) {
      const missing = [];
      if (enabledProviders.includes("claude") && status.claude_cli_installed) {
        if (!status.claude_hook) missing.push("Claude CLI");
        if (!status.claude_ide_hook) missing.push("Claude IDE");
      }
      if (enabledProviders.includes("agy") && (status.agy_cli_installed || status.agy_conversations_exists)) {
        if (status.agy_cli_installed && !status.agy_hook) missing.push("Antigravity CLI");
        if (!status.agy_ide_hook) missing.push("Antigravity IDE");
      }
      const sig = missing.join(",");
      setupNudgeEl.dataset.sig = sig;
      const dismissed = Boolean(sig) && localStorage.getItem(DISMISSED_SETUP_KEY) === sig;
      const missingNeedsCli = missing.some(
        (item) => item !== "Antigravity IDE" || status.agy_ide_requires_cli !== false
      );
      const canRunNudge = status.cli_binary_available || !missingNeedsCli;
      const showNudge = canRunNudge && missing.length > 0 && !dismissed;
      setupNudgeEl.classList.toggle("hidden", !showNudge);
      if (showNudge) {
        setupNudgeEnableBtn.textContent =
          missing.length === 1
            ? "Enable 1 live hook"
            : `Enable ${missing.length} live hooks`;
        setupNudgeEnableBtn.title = `Enable live updates for: ${missing.join(", ")} (manage anytime in Settings)`;
      }
    }
  }

  async function refreshSetupStatus() {
    const invoke = window.__TAURI__?.core?.invoke;
    if (!invoke) return;
    try {
      const status = await invoke("get_setup_status");
      renderSetupStatus(status);
    } catch {
      // Ignore outside Tauri runtime.
    }
  }

  function openSettingsPanel() {
    if (!settingsPanel) return;
    showSettingsMsg(null);
    settingsPanel.classList.remove("hidden");
    void refreshSetupStatus();
  }

  function closeSettingsPanel() {
    if (!settingsPanel) return;
    settingsPanel.classList.add("hidden");
    showSettingsMsg(null);
  }

  function buildRingArcPath(startPct, endPct) {
    const start = Math.max(0, Math.min(100, startPct));
    const end = Math.max(start, Math.min(100, Math.min(endPct, start + 99.5)));
    if (end - start <= 0.4) return null;
    const a1 = (start / 100) * Math.PI * 2;
    const a2 = (end / 100) * Math.PI * 2;
    const x1 = 32 + RING_RADIUS * Math.cos(a1);
    const y1 = 32 + RING_RADIUS * Math.sin(a1);
    const x2 = 32 + RING_RADIUS * Math.cos(a2);
    const y2 = 32 + RING_RADIUS * Math.sin(a2);
    const largeArc = end - start > 50 ? 1 : 0;
    return `M ${x1.toFixed(2)} ${y1.toFixed(2)} A ${RING_RADIUS} ${RING_RADIUS} 0 ${largeArc} 1 ${x2.toFixed(2)} ${y2.toFixed(2)}`;
  }

  function renderWindowRing(w, nowMs = Date.now()) {
    const svgNs = "http://www.w3.org/2000/svg";
    const resetPassed = isWindowResetPassed(w, nowMs);
    const rawRemaining = Math.max(
      0,
      Math.min(100, w.remaining_pct ?? 100 - w.used_pct)
    );
    const remaining = resetPassed ? 100 : rawRemaining;
    const expected = expectedRemainingPct(w, nowMs);
    const isSmart = pacingMode === "smart" && w.name === "7d";
    const paceDetail = formatPaceDetail(remaining, expected, isSmart);
    const usedRounded = Math.round(w.used_pct);
    const labelText = formatWindowLabel(w);
    const countdownText = formatCountdown(w);

    const item = document.createElement("div");
    item.className = resetPassed ? "ring-item reset-unverified" : "ring-item";
    if (resetPassed) {
      item.title = `${labelText}: 100% left (optimistic reset; last observed: ${usedRounded}% used)`;
    } else if (w.resets_at) {
      item.title = `${labelText}: ${Math.round(remaining)}% left (${usedRounded}% used)${paceDetail} · ${countdownText} (${new Date(w.resets_at).toLocaleString()})`;
    } else {
      item.title = `${labelText}: ${Math.round(remaining)}% left (${usedRounded}% used) · ${countdownText}`;
    }

    const wrap = document.createElement("div");
    wrap.className = "ring-wrap";

    const svg = document.createElementNS(svgNs, "svg");
    svg.setAttribute("class", "ring-svg");
    svg.setAttribute("viewBox", "0 0 64 64");
    svg.setAttribute("aria-hidden", "true");

    const track = document.createElementNS(svgNs, "circle");
    track.setAttribute("class", "ring-track");
    track.setAttribute("cx", "32");
    track.setAttribute("cy", "32");
    track.setAttribute("r", String(RING_RADIUS));

    const fill = document.createElementNS(svgNs, "circle");
    fill.setAttribute("class", `ring-fill ${barClass(remaining)}`);
    fill.setAttribute("cx", "32");
    fill.setAttribute("cy", "32");
    fill.setAttribute("r", String(RING_RADIUS));
    fill.setAttribute("stroke-dasharray", RING_CIRCUMFERENCE.toFixed(2));
    fill.setAttribute(
      "stroke-dashoffset",
      (RING_CIRCUMFERENCE * (1 - remaining / 100)).toFixed(2)
    );

    svg.append(track);

    const gap = expected != null ? remaining - expected : 0;
    if (expected != null && gap < -0.5) {
      const deficitD = buildRingArcPath(remaining, expected);
      if (deficitD) {
        const deficitArc = document.createElementNS(svgNs, "path");
        deficitArc.setAttribute("class", "ring-pace-deficit");
        deficitArc.setAttribute("d", deficitD);
        svg.append(deficitArc);
      }
    }

    svg.append(fill);

    if (expected != null && gap > 0.5) {
      const surplusD = buildRingArcPath(expected, remaining);
      if (surplusD) {
        const surplusArc = document.createElementNS(svgNs, "path");
        surplusArc.setAttribute("class", "ring-pace-surplus");
        surplusArc.setAttribute("d", surplusD);
        svg.append(surplusArc);
      }
    }

    if (expected != null) {
      const theta = (expected / 100) * Math.PI * 2;
      const cos = Math.cos(theta);
      const sin = Math.sin(theta);
      const rIn = RING_RADIUS - 4.2;
      const rOut = RING_RADIUS + 4.2;
      const tick = document.createElementNS(svgNs, "line");
      tick.setAttribute("class", "ring-pace-tick");
      tick.setAttribute("x1", (32 + rIn * cos).toFixed(2));
      tick.setAttribute("y1", (32 + rIn * sin).toFixed(2));
      tick.setAttribute("x2", (32 + rOut * cos).toFixed(2));
      tick.setAttribute("y2", (32 + rOut * sin).toFixed(2));
      svg.append(tick);
    }

    const value = document.createElement("span");
    value.className = "ring-value";
    value.textContent = `${Math.round(remaining)}%`;

    wrap.append(svg, value);

    const label = document.createElement("span");
    label.className = "ring-label";
    label.textContent = labelText;

    const time = document.createElement("span");
    time.className = "ring-time";
    time.textContent = compactCountdown(w);

    item.append(wrap, time, label);
    return item;
  }

  function renderWindowsContainer(windows, nowMs = Date.now()) {
    if (ringMode) {
      const grid = document.createElement("div");
      grid.className = "rings-grid";
      for (const w of windows) {
        grid.append(renderWindowRing(w, nowMs));
      }
      return grid;
    }

    const frag = document.createDocumentFragment();
    for (const w of windows) {
      frag.append(renderWindowRow(w, nowMs));
    }
    return frag;
  }

  const MIN_PRIORITY_REMAINING_PCT = 5;

  function pickPriorityProvider(providers, nowMs = Date.now()) {
    let best = null;
    for (const p of providers || []) {
      if (p.status === "unavailable" || !p.windows || p.windows.length === 0) {
        continue;
      }

      let candidates;
      if (p.provider === "agy") {
        candidates = p.windows.filter((w) => w.model_group !== "claude_gpt");
      } else {
        const ungrouped = p.windows.filter((w) => !w.model_group);
        candidates = ungrouped.length > 0 ? ungrouped : p.windows;
      }

      const w5h = candidates.find((w) => w.name === "5h");
      const w7d = candidates.find((w) => w.name === "7d");
      if (!w5h || !w7d || !w7d.resets_at) continue;

      const rem5h = isWindowResetPassed(w5h, nowMs)
        ? 100
        : Math.max(0, Math.min(100, w5h.remaining_pct ?? 100 - w5h.used_pct));
      const weeklyResetMs = Date.parse(w7d.resets_at);
      const rem7d = Math.max(
        0,
        Math.min(100, w7d.remaining_pct ?? 100 - w7d.used_pct)
      );
      if (
        rem5h <= MIN_PRIORITY_REMAINING_PCT ||
        isWindowResetPassed(w7d, nowMs) ||
        !Number.isFinite(weeklyResetMs) ||
        rem7d <= MIN_PRIORITY_REMAINING_PCT
      ) {
        continue;
      }

      const expected7d = expectedRemainingPct(w7d, nowMs) ?? 100;
      const baseRatio = Math.min(10, rem7d / Math.max(1, expected7d));
      const runway = rem5h < 25 ? 0.5 + 0.5 * (rem5h / 25) : 1.0;
      const score = baseRatio * runway;

      if (
        !best ||
        score > best.score ||
        (score === best.score && weeklyResetMs < best.weeklyResetMs)
      ) {
        best = { provider: p.provider, score, weeklyResetMs };
      }
    }
    return best ? best.provider : null;
  }

  function renderGlobalPacing(gp) {
    if (!globalPacingEl) return;
    if (!gp || gp.providers_counted === 0) {
      globalPacingEl.className = "global-pacing hidden";
      globalPacingEl.textContent = "";
      globalPacingEl.title = "";
      return;
    }
    const actual = Math.round(gp.actual_remaining_pct);
    const expected = Math.round(gp.expected_remaining_pct);
    const delta = Math.round(gp.pace_delta_pct);
    const sign = delta >= 0 ? "+" : "";
    const statusCls = gp.status || "on_pace";
    globalPacingEl.className = `global-pacing ${statusCls}`;
    globalPacingEl.textContent = `Week ${actual}% (${sign}${delta}%)`;
    const ratio =
      gp.available_pace_ratio != null ? ` · ${gp.available_pace_ratio.toFixed(2)}x pace` : "";
    globalPacingEl.title = `Global weekly pool across ${gp.providers_counted} vendor(s): ${gp.actual_remaining_pct.toFixed(1)}% left vs ${gp.expected_remaining_pct.toFixed(1)}% linear target (${sign}${gp.pace_delta_pct.toFixed(1)}%${ratio})`;
  }

  function renderReport(report) {
    lastReport = report;
    if (report.pacing_mode === "smart" || report.pacing_mode === "linear") {
      applyPacingModeUi(report.pacing_mode);
    }
    providersEl.innerHTML = "";
    const nowMs = Date.now();
    const priorityProvider =
      report.recommended || pickPriorityProvider(report.providers || [], nowMs);
    renderGlobalPacing(report.global_pacing);

    for (const p of report.providers || []) {
      const card = document.createElement("section");
      const isPriority = p.provider === priorityProvider;
      card.className = isPriority ? "card recommended" : "card";
      if (isPriority) {
        card.title =
          "Suggested next: best weekly surplus pace with >5% remaining on 5h & 7d";
      }

      const head = document.createElement("div");
      head.className = "card-head";

      const titleWrap = document.createElement("span");
      titleWrap.className = "provider-title";

      if (isPriority) {
        const marker = document.createElement("span");
        marker.className = "priority-dot";
        marker.setAttribute("aria-hidden", "true");
        titleWrap.append(marker);
      }

      const title = document.createElement("span");
      title.className = "provider-name";
      title.textContent = PROVIDER_NAMES[p.provider] || p.provider;
      titleWrap.append(title);

      const cardMeta = document.createElement("span");
      cardMeta.className = "card-meta";

      const resetCredit = resolveResetCreditsDisplay(p, nowMs);
      if (resetCredit) {
        const indicator = document.createElement("span");
        indicator.className = `reset-credit-indicator ${resetCredit.tier}`;
        indicator.title = resetCredit.tooltip;
        indicator.setAttribute("aria-label", resetCredit.tooltip);

        const dot = document.createElement("span");
        dot.className = "reset-credit-dot";
        dot.setAttribute("aria-hidden", "true");
        indicator.append(dot);

        if (resetCredit.count > 1) {
          const countEl = document.createElement("span");
          countEl.className = "reset-credit-count";
          countEl.textContent = String(resetCredit.count);
          indicator.append(countEl);
        }

        cardMeta.append(indicator);
      }

      const age = document.createElement("span");
      age.className = "provider-age";
      age.textContent = freshnessAgeText(p, nowMs);
      age.title = freshnessTooltip(p);
      cardMeta.append(age);

      head.append(titleWrap, cardMeta);
      card.append(head);

      if (!p.windows || p.windows.length === 0) {
        const note = document.createElement("div");
        note.className = "empty-note";
        note.textContent = p.error || "No quota snapshot recorded yet.";
        card.append(note);
        providersEl.append(card);
        continue;
      }

      const isAgy = p.provider === "agy";
      const primaryWindows = isAgy
        ? p.windows.filter((w) => w.model_group !== "claude_gpt")
        : p.windows;
      const extraWindows = isAgy
        ? p.windows.filter((w) => w.model_group === "claude_gpt")
        : [];

      card.append(renderWindowsContainer(primaryWindows, nowMs));

      if (showAgyThirdParty && extraWindows.length > 0) {
        const extraSection = document.createElement("div");
        extraSection.className = "extra-section";

        const extraList = document.createElement("div");
        extraList.className = "extra-windows";
        extraList.append(renderWindowsContainer(extraWindows, nowMs));
        extraSection.append(extraList);

        card.append(extraSection);
      }

      providersEl.append(card);
    }

    if (report.generated_at) {
      generatedEl.textContent = `Updated ${new Date(report.generated_at).toLocaleTimeString([], {
        hour: "2-digit",
        minute: "2-digit",
      })}`;
    }
  }

  async function fetchCached() {
    try {
      const res = await fetch(`${apiBase}/v1/usage?cached=true`);
      if (!res.ok) return;
      renderReport(await res.json());
      showBanner(null);
    } catch {
      showBanner("Waiting for local AgentPacer service…");
    }
  }

  async function fetchLive() {
    setRefreshing(true);
    try {
      const res = await fetch(`${apiBase}/v1/usage`);
      if (res.ok) {
        renderReport(await res.json());
        showBanner(null);
      }
    } catch {
      showBanner("Local AgentPacer service unavailable.");
    } finally {
      setRefreshing(false);
    }
  }

  async function refreshProvidersAuto(providers) {
    if (!Array.isArray(providers) || providers.length === 0) return;
    try {
      const res = await fetch(`${apiBase}/v1/refresh`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ providers }),
      });
      if (res.ok) {
        renderReport(await res.json());
        showBanner(null);
      }
    } catch {
      // Quietly keep optimistic 100% display if local service is busy/unreachable.
    }
  }

  async function triggerForceRefresh() {
    setRefreshing(true);
    showBanner(null);
    try {
      const res = await fetch(`${apiBase}/v1/refresh?force=true`, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: "{}",
      });
      if (res.status === 429) {
        const err = await res.json().catch(() => ({}));
        const wait = err.retry_after_seconds || 10;
        showBanner(`Cooldown active — retry in ${wait}s.`);
        return;
      }
      if (res.ok) {
        renderReport(await res.json());
      } else {
        showBanner("Refresh failed; showing cached snapshot.");
      }
    } catch {
      showBanner("Unable to reach local AgentPacer service.");
    } finally {
      setRefreshing(false);
    }
  }

  function connectSse() {
    if (eventSource) {
      eventSource.close();
    }
    eventSource = new EventSource(`${apiBase}/v1/events`);
    eventSource.onopen = () => sseDotEl.classList.add("connected");
    eventSource.onerror = () => sseDotEl.classList.remove("connected");
    eventSource.addEventListener("usage", (evt) => {
      try {
        renderReport(JSON.parse(evt.data));
        showBanner(null);
      } catch {
        // Ignore malformed event payloads.
      }
    });
  }

  async function init() {
    applyRingModeUi(ringMode);
    applyAgyThirdPartyUi(showAgyThirdParty);
    applyEffectsUi(effectsLevel);
    const invoke = window.__TAURI__?.core?.invoke;
    if (invoke) {
      void invoke("set_ring_mode", { enabled: ringMode });
      void invoke("set_show_agy_third_party", { enabled: showAgyThirdParty });
      try {
        const enabled = await invoke("get_auto_refresh_on_reset");
        applyAutoRefreshUi(enabled);
      } catch {
        applyAutoRefreshUi(true);
      }
      try {
        const fadeMode = await invoke("get_overlay_fade_mode");
        applyOverlayFadeModeUi(fadeMode);
      } catch {
        applyOverlayFadeModeUi("auto");
      }
      try {
        const providersList = await invoke("get_enabled_providers");
        renderEnabledProvidersUi(providersList);
      } catch {
        renderEnabledProvidersUi(enabledProviders);
      }
      try {
        const mode = await invoke("get_pacing_mode");
        applyPacingModeUi(mode);
      } catch {
        applyPacingModeUi("linear");
      }
      try {
        const isOverlay = await invoke("get_overlay_mode");
        applyOverlayUi(isOverlay);
      } catch {
        applyOverlayUi(false);
      }
    } else {
      applyAutoRefreshUi(true);
      applyOverlayFadeModeUi("auto");
      renderEnabledProvidersUi(enabledProviders);
      applyPacingModeUi("linear");
    }

    await resolveApiBase();
    await fetchCached();
    connectSse();
    void fetchLive();
    void refreshSetupStatus();

    const toggleRingMode = () => {
      const next = !ringMode;
      localStorage.setItem(VIEW_STYLE_KEY, next ? "rings" : "bars");
      applyRingModeUi(next);
      if (lastReport) renderReport(lastReport);
      const tauriInvoke = window.__TAURI__?.core?.invoke;
      if (tauriInvoke) {
        void tauriInvoke("set_ring_mode", { enabled: next });
      }
    };

    const toggleAgyThirdParty = () => {
      const next = !showAgyThirdParty;
      localStorage.setItem(SHOW_AGY_3P_KEY, String(next));
      applyAgyThirdPartyUi(next);
      if (lastReport) renderReport(lastReport);
      const tauriInvoke = window.__TAURI__?.core?.invoke;
      if (tauriInvoke) {
        void tauriInvoke("set_show_agy_third_party", { enabled: next });
      }
    };

    const toggleAutoRefresh = () => {
      const next = !autoRefreshOnReset;
      applyAutoRefreshUi(next);
      const tauriInvoke = window.__TAURI__?.core?.invoke;
      if (tauriInvoke) {
        void tauriInvoke("set_auto_refresh_on_reset", { enabled: next });
      }
    };

    viewBtn.addEventListener("click", toggleRingMode);
    if (settingRingBtn) settingRingBtn.addEventListener("click", toggleRingMode);
    for (const btn of fadeModeButtons) {
      btn.addEventListener("click", async () => {
        const mode = btn.dataset.fadeMode || "auto";
        applyOverlayFadeModeUi(mode);
        const tauriInvoke = window.__TAURI__?.core?.invoke;
        if (!tauriInvoke) return;
        for (const b of fadeModeButtons) b.disabled = true;
        showSettingsMsg(null);
        try {
          const saved = await tauriInvoke("set_overlay_fade_mode", { mode });
          applyOverlayFadeModeUi(saved);
        } catch (err) {
          showSettingsMsg(String(err), true);
        } finally {
          for (const b of fadeModeButtons) b.disabled = false;
        }
      });
    }
    if (settingAgy3pBtn) settingAgy3pBtn.addEventListener("click", toggleAgyThirdParty);
    if (settingAutoRefreshBtn) settingAutoRefreshBtn.addEventListener("click", toggleAutoRefresh);
    if (settingPacingBtn) {
      settingPacingBtn.addEventListener("click", async () => {
        const next = pacingMode === "smart" ? "linear" : "smart";
        settingPacingBtn.disabled = true;
        showSettingsMsg(null);
        try {
          const tauriInvoke = window.__TAURI__?.core?.invoke;
          const saved = tauriInvoke ? await tauriInvoke("set_pacing_mode", { mode: next }) : next;
          applyPacingModeUi(saved);
          await fetchCached();
        } catch (err) {
          showSettingsMsg(String(err), true);
        } finally {
          settingPacingBtn.disabled = false;
        }
      });
    }
    if (settingEffectsBtn) {
      settingEffectsBtn.addEventListener("click", () => {
        const next = effectsLevel === "glow" ? "low" : "glow";
        localStorage.setItem(EFFECTS_LEVEL_KEY, next);
        applyEffectsUi(next);
      });
    }

    for (const btn of document.querySelectorAll("[data-provider-toggle]")) {
      btn.addEventListener("click", async () => {
        const tauriInvoke = window.__TAURI__?.core?.invoke;
        if (!tauriInvoke) return;
        const provider = btn.dataset.providerToggle;
        const next = btn.dataset.enabled !== "true";
        btn.disabled = true;
        showSettingsMsg(null);
        try {
          const updatedList = await tauriInvoke("set_provider_enabled", {
            provider,
            enabled: next,
          });
          renderEnabledProvidersUi(updatedList);
          await fetchCached();
          void refreshSetupStatus();
          if (next) {
            void fetchLive();
          }
        } catch (err) {
          showSettingsMsg(String(err), true);
        } finally {
          btn.disabled = false;
        }
      });
    }

    if (settingsBtn) {
      settingsBtn.addEventListener("click", () => {
        if (settingsPanel && !settingsPanel.classList.contains("hidden")) {
          closeSettingsPanel();
        } else {
          openSettingsPanel();
        }
      });
    }
    if (setupNudgeEnableBtn) {
      setupNudgeEnableBtn.addEventListener("click", async () => {
        const tauriInvoke = window.__TAURI__?.core?.invoke;
        if (!tauriInvoke) return;
        setupNudgeEnableBtn.disabled = true;
        try {
          localStorage.removeItem(DISMISSED_SETUP_KEY);
          const status = await tauriInvoke("enable_all_detected_hooks");
          renderSetupStatus(status);
        } catch (err) {
          showBanner(`Hook setup failed: ${err}`);
        } finally {
          setupNudgeEnableBtn.disabled = false;
        }
      });
    }
    if (setupNudgeDismissBtn && setupNudgeEl) {
      setupNudgeDismissBtn.addEventListener("click", () => {
        const sig = setupNudgeEl.dataset.sig || "";
        if (sig) {
          localStorage.setItem(DISMISSED_SETUP_KEY, sig);
        }
        setupNudgeEl.classList.add("hidden");
      });
    }
    if (settingsCloseBtn) settingsCloseBtn.addEventListener("click", closeSettingsPanel);

    document.addEventListener("keydown", (evt) => {
      if (evt.key === "Escape" && settingsPanel && !settingsPanel.classList.contains("hidden")) {
        closeSettingsPanel();
      }
    });

    for (const btn of document.querySelectorAll("[data-setup-target]")) {
      btn.addEventListener("click", async () => {
        const tauriInvoke = window.__TAURI__?.core?.invoke;
        if (!tauriInvoke) return;
        const target = btn.dataset.setupTarget;
        const next = btn.dataset.enabled !== "true";
        btn.disabled = true;
        showSettingsMsg(null);
        try {
          const status = await tauriInvoke("set_setup_target", { target, enabled: next });
          renderSetupStatus(status);
        } catch (err) {
          showSettingsMsg(String(err), true);
          await refreshSetupStatus();
        }
      });
    }

    if (enableAllHooksBtn) {
      enableAllHooksBtn.addEventListener("click", async () => {
        const tauriInvoke = window.__TAURI__?.core?.invoke;
        if (!tauriInvoke) return;
        enableAllHooksBtn.disabled = true;
        showSettingsMsg(null);
        try {
          const status = await tauriInvoke("enable_all_detected_hooks");
          renderSetupStatus(status);
          showSettingsMsg("Enabled live hooks for detected providers.");
        } catch (err) {
          showSettingsMsg(String(err), true);
        } finally {
          enableAllHooksBtn.disabled = false;
        }
      });
    }

    overlayBtn.addEventListener("click", () => {
      const tauriInvoke = window.__TAURI__?.core?.invoke;
      if (tauriInvoke) {
        void tauriInvoke("set_overlay_mode", { enabled: true });
      }
    });

    refreshBtn.addEventListener("click", () => void triggerForceRefresh());

    if (closeBtn) {
      closeBtn.addEventListener("click", () => {
        const tauriInvoke = window.__TAURI__?.core?.invoke;
        if (tauriInvoke) {
          void tauriInvoke("hide_main_window");
        }
      });
    }

    if (topbarEl) {
      topbarEl.addEventListener("mousedown", (evt) => {
        if (evt.button !== 0 || evt.target.closest("button")) return;
        const tauriInvoke = window.__TAURI__?.core?.invoke;
        if (tauriInvoke) {
          void tauriInvoke("start_window_drag");
        }
      });
    }

    for (const handle of document.querySelectorAll("[data-resize]")) {
      handle.addEventListener("mousedown", (evt) => {
        if (evt.button !== 0) return;
        evt.preventDefault();
        const direction = handle.dataset.resize;
        if (!direction) return;
        const currentWin = window.__TAURI__?.window?.getCurrentWindow?.();
        if (currentWin?.startResizeDragging) {
          void currentWin.startResizeDragging(direction);
        } else {
          const tauriInvoke = window.__TAURI__?.core?.invoke;
          if (tauriInvoke) {
            void tauriInvoke("plugin:window|start_resize_dragging", {
              value: direction,
            });
          }
        }
      });
    }

    const listen = window.__TAURI__?.event?.listen;
    if (listen) {
      await listen("overlay-changed", (evt) => {
        applyOverlayUi(evt.payload);
      });
      await listen("open-settings", () => {
        openSettingsPanel();
      });
      await listen("overlay-hover", (evt) => {
        const hovered = Boolean(evt.payload);
        document.documentElement.classList.toggle("overlay-hovered", hovered);
        document.body.classList.toggle("overlay-hovered", hovered);
      });
      await listen("ring-mode-changed", (evt) => {
        const active = Boolean(evt.payload);
        localStorage.setItem(VIEW_STYLE_KEY, active ? "rings" : "bars");
        if (active !== ringMode) {
          applyRingModeUi(active);
          if (lastReport) renderReport(lastReport);
        }
      });
      await listen("agy-third-party-changed", (evt) => {
        const active = Boolean(evt.payload);
        localStorage.setItem(SHOW_AGY_3P_KEY, String(active));
        if (active !== showAgyThirdParty) {
          applyAgyThirdPartyUi(active);
          if (lastReport) renderReport(lastReport);
        }
      });
      await listen("auto-refresh-changed", (evt) => {
        applyAutoRefreshUi(Boolean(evt.payload));
      });
      await listen("overlay-fade-mode-changed", (evt) => {
        applyOverlayFadeModeUi(evt.payload);
      });
      await listen("enabled-providers-changed", async (evt) => {
        renderEnabledProvidersUi(evt.payload);
        await fetchCached();
        void refreshSetupStatus();
      });
      await listen("pacing-mode-changed", async (evt) => {
        applyPacingModeUi(evt.payload);
        await fetchCached();
      });
      await listen("reset-auto-refresh", (evt) => {
        if (Array.isArray(evt.payload) && evt.payload.length > 0) {
          void refreshProvidersAuto(evt.payload);
        }
      });
      await listen("tray-opened", async () => {
        await fetchCached();
        void fetchLive();
      });
      await listen("tray-force-refresh", async () => {
        await fetchCached();
        void triggerForceRefresh();
      });
    }

    // Purely local 15s countdown tick (zero network requests).
    setInterval(() => {
      if (lastReport) renderReport(lastReport);
    }, 15_000);
  }

  void init();
})();

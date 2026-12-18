# AgentPacer — Public Architecture & Design Specification (v0.2)

> **Project Name:** `AgentPacer` (CLI: `agentpacer`, Desktop Tray App: `agentpacer-tray`)  
> **Visibility & Licensing:** Source-visible public portfolio repository (All Rights Reserved — no `LICENSE` file)  
> **Target OS:** Windows-first (with macOS & Linux support)  
> **Primary Language:** Rust (2024 edition)

---

## 1. Overview & Goals

Developers using multiple subscription-based AI coding agents hit rolling session caps (typically 5-hour windows) and weekly quotas across separate vendors. Checking remaining capacity normally requires interrupting work to inspect web dashboards or run interactive CLI commands, and local scripts or MCP orchestrators have no unified interface to query quota before dispatching tasks.

`AgentPacer` solves this with four core goals:

1. **Unified, Zero-Token Monitoring:** Track remaining percentages (`% left`), countdown-first reset times (`resets_in_human`), and observation freshness across **Claude Code (`claude`)**, **OpenAI Codex CLI (`codex`)**, and **Google Antigravity (`agy`)** without consuming inference tokens.
2. **ToS-Safe Telemetry:** Rely strictly on official CLI hooks, local session logs, and official zero-token CLI commands—never consumer OAuth tokens or browser cookies against undocumented web endpoints.
3. **Local-First Reliability:** Persist normalized quota snapshots to an atomic local state file so CLI queries and hook ingestion complete in milliseconds even when the tray service is not running.
4. **Focused Scope & Extensibility:** Keep this repository focused on the Rust backend, CLI, minimal native tray/overlay app, and a small `/v1` loopback HTTP/SSE API for external local dashboards, scripts, and MCP tools.

### Non-Goals
- **No credential or cookie scraping:** Never read or store API keys, OAuth access/refresh tokens, passwords, or browser cookies.
- **No unattended background polling loops:** Active refreshes run only on window open, manual Refresh, on-demand CLI/API requests, or a single optional 15s post-reset verification while the window is visible.
- **No cloud sync or telemetry upload:** All state remains strictly on the local machine.
- **No pay-as-you-go billing tracker:** Focus is subscription rolling windows (`5h`, `7d`, and vendor model-pool quotas).

---

## 2. Security, Privacy & Hygiene Model

- **Zero-Credential Guarantee:** `agentpacer` never reads `~/.claude/.credentials.json`, `~/.codex/auth.json`, browser cookie stores, OS keychains, or provider API key environment variables. Active refreshes delegate authentication entirely to the user's already-authenticated official vendor CLIs running as child processes.
- **Loopback Service Hardening:**
  - Binds strictly to `127.0.0.1:<port>` (default `47821`, never `0.0.0.0` by default).
  - Validates the HTTP `Host` header (`127.0.0.1:<port>` or `localhost:<port>`) to prevent DNS rebinding.
  - Keeps CORS closed by default; external local apps opt in via `allowed_origins` in `config.toml`.
  - Protects active refreshes with single-flight coalescing, a `30s` per-provider cooldown (`GET /v1/usage`), and a `10s` hard safety floor (`429 Retry-After`) on forced refreshes (`POST /v1/refresh`). `GET /v1/usage?cached=true` is read-only and never spawns child processes.
- **Strict Data Minimization:** `state.json` and `/v1` responses store only provider ID, window metadata (`name`, `model_group`, `window_minutes`, `used_pct`, `remaining_pct`, `resets_at`), optional non-PII `reset_credits` summary (`available_count`, optional `soonest_expires_at`), `observed_at`, `source`, and non-sensitive status codes. Emails, account/org/session IDs, credit balances, reset-credit IDs/labels, prompts, transcripts, and workspace paths are stripped at ingestion time.
- **Public-Repo Guardrails:** `.gitignore`, synthetic-only fixtures under `tests/fixtures/`, redacted diagnostics in `agentpacer doctor`, `SECURITY.md`, and automated CI checks (`gitleaks` + `scripts/check-hygiene.py`).

---

## 3. System Architecture (3-Layer Design)

```text
  Passive Sources & Activity Triggers (Instant / Zero-Flash)
  ├── claude statusLine hook                ──▶ `agentpacer ingest claude` ──┐
  ├── agy statusLine hook                   ──▶ `agentpacer ingest agy`    ──┼──▶ [Atomic State Store]
  ├── ~/.codex/sessions/             ──▶ file watcher / tail scan   ──┘      (state.json)
  ├── ~/.claude/projects/**/*.jsonl  ──▶ mtime watcher (4s/90s)     ──▶ ConPTY `/usage` (60s dedup)
  ├── ~/.codex/*.sqlite-wal          ──▶ desktop app WAL watcher (4s/60s) ──▶ `codex app-server`
  ├── ~/.gemini/antigravity/conversations/ ──▶ mtime watcher (zero-flash) ──▶ `agy usage --json`
  └── Claude IDE `Stop` hook         ──▶ `agentpacer notify claude` ──▶ `POST /v1/refresh?async=true`
                                                                           ▲
  Zero-Token Active Refresh (Window Open / Manual / On-Demand API)         │
  ├── Claude Code (`claude` `/usage` via ConPTY) ──────────────────────────┤
  ├── Codex CLI (`codex app-server --stdio` `account/rateLimits/read`) ────┤
  └── Antigravity (`agy usage --json`) ────────────────────────────────────┘
                                                                           ▼
                                                        ┌────────────────────────────────┐
                                                        │  Dual Query & Service Layer    │
                                                        │  1. CLI (`status --json`)      │
                                                        │  2. Daemon (`127.0.0.1:47821`) │
                                                        └──────┬─────────────────┬───────┘
                                                               │                 │
                                                  SSE + HTTP   ▼                 ▼   HTTP / CLI / file fallback
                                                    [Tray & Overlay App]  [External Consumers:
                                                                           MCP Tools, Dashboards, Scripts]
```

### 3.1 Local State Store
- **Standard OS Data Paths:** `%LOCALAPPDATA%\agentpacer\state.json` (Windows), `$XDG_DATA_HOME/agentpacer/state.json` or `~/.local/share/agentpacer/state.json` (Linux), `~/Library/Application Support/agentpacer/state.json` (macOS).
- **Atomic Persistence:** Acquires `state.lock`, writes to a sibling temporary file, syncs, and renames atomically so CLI and daemon processes safely share state.
- **Bucket-Level Merge & Expiry:** Partial passive payloads (such as single-pool `statusLine` updates) update matching `(model_group, name)` windows in place while preserving other cached buckets. Windows past `resets_at` compute `reset_passed: true` at read time rather than holding stale live status.

### 3.2 Provider Adapters
Each provider implements a unified adapter supporting passive telemetry and bounded zero-token active refresh, degrading gracefully (`status: "unavailable"`) when a CLI is not installed:

| Provider | Passive Source | Zero-Token Active Refresh | Notes |
| :--- | :--- | :--- | :--- |
| **Claude Code (`claude`)** | `statusLine` hook (`ingest claude`) + zero-flash `~/.claude/projects/**/*.jsonl` mtime watcher + optional IDE `Stop` hook (`notify claude`) | Hidden ConPTY `/usage` probe | Non-destructive passthrough preserves user `statusLine`; mid-task watcher uses `90s` cooldown / `60s` dedup without reading transcripts; resolves fallback Windows install paths, sets `DISABLE_AUTOUPDATER=1`, and wraps `.cmd`/`.bat` shims via `cmd /C`. |
| **Codex CLI (`codex`)** | Newest `rollout-*.jsonl` tail scan + `~/.codex/` desktop app SQLite WAL activity watcher | `codex app-server --stdio` JSON-RPC (`account/rateLimits/read`) | Resolves native `codex.exe` directly on Windows (`CREATE_NO_WINDOW`) to prevent console flashes; refreshes Codex desktop/ChatGPT app turns without reading SQLite DB contents; extracts non-PII free-reset count & soonest expiry while stripping account/credit IDs and balances. |
| **Antigravity (`agy`)** | `statusLine` hook (`ingest agy`, `stack_with_default: true`) + zero-flash `~/.gemini/antigravity/conversations/` activity watcher | `agy usage --json` (`CREATE_NO_WINDOW`) | Pluggable IDE trigger (`ConversationsWatcher` active by default to avoid Windows `hooks.json` `cmd.exe` flash; `HooksJsonStop` retained cleanly for future toggle); sets `AGY_CLI_DISABLE_AUTO_UPDATE=true` + temp working directory to suppress background updater/git console flashes; wraps `.cmd`/`.bat` shims via `cmd /C` on Windows; normalizes model pools (`"gemini"`, `"claude_gpt"`). |

### 3.3 Interfaces & Desktop UX

- **Pure-Rust CLI (`agentpacer`):** Fast single-binary entrypoint (`status`, `recommend`, `ingest`, `notify`, `refresh`, `serve`, `setup`, `doctor`) keeping hook execution around `5–15 ms` without WebView startup overhead. Shared Windows CLI discovery checks `PATH` plus standard install directories (`%USERPROFILE%\.local\bin`, `%APPDATA%\npm`, `%LOCALAPPDATA%\Programs\claude`, `%LOCALAPPDATA%\agy\bin`).
- **Loopback HTTP & SSE API (`127.0.0.1:47821`):** Compact 5-endpoint `/v1` surface (`/v1/health`, `/v1/usage`, `/v1/recommend`, `/v1/refresh` with `?force=true` / `?async=true`, `/v1/events`) documented in [README.md](../README.md).
- **Standalone Tray & Click-Through Overlay App (`agentpacer-tray`):** Built on Tauri 2 with Windows GUI subsystem (`windows_subsystem = "windows"`, zero console window):
  - **Tray & Standalone Window:** Tray tooltip summarizes lowest `% remaining` and countdown until reset across enabled vendors; the tray menu stays focused on 5 actions (**Open AgentPacer**, **Overlay Mode**, **Refresh Now**, **Settings & Live Hooks…**, **Quit**). On fresh first launch (before `config.toml` exists), opens visibly and persists auto-detected `enabled_providers` immediately. Clicking opens a frameless custom-topbar window (`440×580` default, orientation-aware minimums with zero scrollbars, 8-way resize handles, close-to-tray `×`, dynamic vertical/horizontal card layout). Window position, size, visibility, and Overlay Mode persist in `config.toml` across launches—restoring your last monitor and mode, with proportional relative-position scaling onto the primary display if an external monitor is unplugged.
  - **In-App Settings & Live Hooks Drawer (`⚙`):** Offers one-click switches for **Enabled Vendors** (`enabled_providers` in `config.toml`, auto-detected from installed tools on first run), **Claude CLI**, **Claude IDE**, **Antigravity CLI**, **Antigravity IDE / 2.0** (zero-flash conversations watcher; no CLI binary required), **Start on Login**, and **Display & Overlay** preferences (**Rings**, **Overlay Fade: Auto | Monitor | Hover**, **Agy 3P**, **Auto-Refresh on Reset**, **Weekly Pacing: Linear | Smart**, **Visual Effects: Low | Glow**), plus a one-time dismissible footer prompt only when detected enabled CLIs still need live hooks. Hook switches only allow enabling tools detected on the machine.
  - **Pixel-Locked Translucent Overlay:** Hides chrome and drawers in place via `visibility: hidden` / `display: none` so card geometry stays anchored at the exact same screen coordinates while enabling always-on-top cursor passthrough. Local OS cursor tracking adjusts opacity via **Overlay Fade** (`overlay_fade_mode` in `config.toml`): **Auto** (default) uses **Monitor** fade when 2+ displays are connected and **Hover** fade on a single display; **Monitor** stays solid while the cursor is on another display and fades whenever the cursor enters the overlay's monitor; **Hover** stays solid normally and fades only when the cursor hovers directly over the overlay window. Right-click the tray icon → **Overlay Mode** (or left-click the tray icon) to exit overlay mode and restore interactive controls.
  - **Quota Pacing (`Linear` | `Smart`), Visual Gauges & Priority Glow:** Toggleable progress bars (`Bars`) or circular SVG gauges (`Rings`) with white pace-target tick marks (`Linear` default even burn vs. `Smart` pool-conserving urgency-weighted weekly allocation where `5h` windows stay linear), optional `Agy 3P` pool visibility (`Off` by default for aligned cards), footer **Global Weekly Pacing** badge (`Week X% (+Y%)`) across staggered weekly resets, pacing-aware priority highlight on the top recommended vendor, `Glow` visual effects (breathing recommended halo plus luminous surplus sheen and dashed/hatched over-pace deficit indicators on rings and bars), a compact grey per-vendor age indicator (`now`, `<5m`, `<15m`, `<1h`, `<2h`–`<12h`, `>12h`) ticked locally from `observed_at`, and an urgency-colored free-reset indicator dot (plus count when `> 1`, with live expiry countdown tooltip) when claimable reset credits are available.
  - **Hybrid Reset Handling:** Passed resets immediately display optimistic `100% left` (`Reset (unverified)`). With **Auto-refresh** enabled (default on; persisted in `config.toml`), a single local timer verifies once `15s` post-reset while the window/overlay is visible; when off or hidden in the tray, zero refreshes fire.

---

## 4. Normalized Data Schema (`v1`)

See [README.md](../README.md#example-usagereport-v1) for the full example `UsageReport` payload.

- **`QuotaWindow` timing & pacing fields:** `window_minutes` (`300` for `5h`, `10080` for `7d`), nullable `resets_at` (UTC; `null` when untouched), nullable `resets_in_seconds` (clamped to `0` once passed), nullable `resets_in_human` (`"3h 45m"`, `"1d 22h"`, `"42m"`, `"< 1m"`, `"reset passed"`), `reset_passed` (`bool`), and optional `pacing` (`expected_remaining_pct`, `pace_delta_pct`, `available_pace_ratio`, `status`).
- **`ProviderReport.reset_credits`:** Optional `ResetCreditsInfo` (omitted when none are available or the sole credit has expired): `available_count`, `soonest_expires_at`, `expires_in_seconds`, and `expires_in_human`.
- **`UsageReport` top-level pacing fields:** Optional `pacing_mode` (`"linear"` | `"smart"`), `global_pacing` (`actual_remaining_pct`, `expected_remaining_pct`, `pace_delta_pct`, `available_pace_ratio`, `providers_counted`, `status`), and `recommended` (`ProviderId`).
- **`status`:** `"ok"` | `"degraded"` | `"unavailable"` | `"error"`
- **`freshness`:** `"live"` (`<= 60s`), `"recent"` (`<= 900s`), `"stale"` (`> 900s`), `"reset_passed"`, `"unavailable"`
- **`source`:** `"statusline"` | `"session_log"` | `"rpc"` | `"cli_json"` | `"cli_pty"`

---

## 5. Major Design Decisions Summary

1. **Separate CLI + GUI Binaries:** Keeping `agentpacer` pure Rust guarantees sub-15 ms `statusLine` hook invocations while `agentpacer-tray` hosts the desktop window and embedded loopback daemon.
2. **Remaining Capacity & Countdown First:** Displaying `% remaining` (`% left`) and time-until-reset (`resets_in_human`) rather than `% used` or wall-clock dates makes capacity and pacing decisions faster to scan.
3. **Zero-Token & Cooldown-Protected:** Telemetry relies exclusively on official CLI/hook/log paths with single-flight coalescing, a `30s` default cooldown, and zero periodic background polling loops.
4. **All Rights Reserved Portfolio Licensing & Release Notices:** Source-visible public repository with no open-source redistribution `LICENSE` file; portable `v*` Windows releases ship sibling `agentpacer-tray.exe` + `agentpacer.exe` together with generated `THIRD_PARTY_NOTICES.txt` and `SHA256SUMS.txt`.

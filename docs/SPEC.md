# AgentPacer — Technical Specification (v0.2)

> **Project Name:** `AgentPacer` (binary: `agentpacer`)  
> **Target Visibility:** Public GitHub Repository (All Rights Reserved — no `LICENSE` file; portfolio / source-visible)  
> **Target OS:** Windows-first (with macOS & Linux support)  
> **Primary Language:** Rust (2024 edition)

---

## 1. Project Overview

### 1.1 Problem Statement
Developers using multiple subscription-based AI coding agents hit invisible rolling session caps (typically 5-hour windows) and weekly quotas across separate vendors. Checking remaining capacity requires interrupting work to open web dashboards or run interactive TUI commands inside each CLI, and external orchestrators (such as `superspace` MCP tools) have no unified, local way to check remaining quota before dispatching work.

### 1.2 Goals
1. **Unified, Zero-Token Dashboard:** Display current usage percentages, remaining capacity, countdown-first reset times (`resets_in_human`), and data freshness across **Claude Code (`claude`)**, **OpenAI Codex CLI (`codex`)**, and **Google Antigravity (`agy`)** without consuming inference tokens.
2. **ToS-Safe Telemetry:** Rely strictly on official CLI hooks, local session logs, and official CLI zero-token status commands. Never use consumer OAuth tokens or browser session cookies against undocumented vendor web endpoints.
3. **Local-First Reliability:** Persist normalized snapshots to an atomic local state file so CLI status queries and `statusLine` ingestion work in milliseconds even when the background service is stopped.
4. **Backend, CLI & Minimal Tray App Scope:** Scope this repository strictly to the standalone Rust backend, CLI, and minimal native tray app exposing a simple `/v1` loopback API (documented directly in `README.md`). Full web dashboards and `superspace` MCP tools live out-of-repo as external API consumers.
5. **Public-Repo Ready:** Enforce strict data minimization, zero credential storage, and automated PII/secret checks from day one.

### 1.3 Non-Goals
- **No credential or cookie scraping:** Never read or store API keys, OAuth access/refresh tokens, passwords, or browser cookies.
- **No periodic background polling:** Never run scheduled background polling loops against vendor services. Active refresh runs only on tray open, manual Refresh, or on-demand API/CLI requests.
- **No out-of-scope UI/MCP bloat:** Full browser dashboards and `superspace`-specific MCP adapters stay in separate repositories as `/v1` API consumers.
- **No cloud sync or telemetry upload:** All state stays on the local machine.
- **No pay-as-you-go API billing engine in v1:** Focus is subscription-tier rolling windows (`5h`, `7d`, and model-pool quotas).

---

## 2. Security, Privacy & Public-Repo Hygiene Model

### 2.1 Zero-Credential Guarantee
- `agentpacer` never reads `~/.claude/.credentials.json`, `~/.codex/auth.json`, browser cookie stores, OS keychains, or `ANTHROPIC_API_KEY` / `OPENAI_API_KEY` environment variables.
- All active refreshes delegate authentication entirely to the already-installed official vendor binaries (`claude`, `codex`, `agy`) running as child processes.

### 2.2 Loopback Service Hardening
- **Bind Address:** Binds strictly to `127.0.0.1:<port>` (default `47821`; configurable, never `0.0.0.0` by default).
- **Host Header Validation:** Rejects requests whose `Host` header is not `127.0.0.1:<port>` or `localhost:<port>` to prevent DNS rebinding attacks.
- **Restrictive CORS:** Closed by default (tray/loopback only; never `Access-Control-Allow-Origin: *`). External local web dashboards can opt in via an explicit `allowed_origins` list in `config.toml` (e.g., `["http://localhost:5173"]`).
- **Refresh Guardrails:** `GET /v1/usage` is default-live and protected by single-flight coalescing plus a `30s` per-provider cooldown so repeated or accidental hits never spam CLIs. `GET /v1/usage?cached=true` is guaranteed instant (`< 5 ms`) and strictly read-only without spawning CLIs.

### 2.3 Data Minimization
The local state file (`state.json`) and HTTP responses store **only**:
- Provider ID (`claude`, `codex`, `agy`)
- Window identifier, optional `model_group`, `window_minutes`, `used_pct`, `remaining_pct`, and optional `resets_at`
- `observed_at` timestamp, `source` tag, and non-sensitive adapter status/error codes

Provider-specific sensitive or non-minimal fields — including `accountId`, `credits.balance`, `rateLimitResetCredits`, `email`, `cwd`, `transcript_path`, `conversation_id`, and `session_id` — are stripped immediately at ingestion/parse time and are **never** persisted, returned by the API, or logged.

They **never** store prompts, model responses, email addresses, account/org/user IDs, file paths from active workspaces, or raw CLI transcripts.

### 2.4 Public-Repository Guardrails
Because the implementation will live in a public GitHub repository:
- **`.gitignore`:** Ignore local runtime files, captures, `.env*`, `state.json`, and raw logs (`*.jsonl`, `*.log`), with explicit negation for synthetic fixtures under `tests/fixtures/`.
- **Automated Secret & PII Scanning:** Pre-commit checks and GitHub Actions CI run `gitleaks` plus regex checks rejecting absolute home directory paths (Windows/macOS/Linux user home directories), non-placeholder emails, and known API key or token prefixes.
- **Synthetic Fixtures Only:** All files under `tests/fixtures/` use fabricated timestamps, counts, and placeholders (`<user>`, `<path>`, `example.com`, `00000000-0000-4000-8000-000000000001`). Raw captures from a real account are never committed.
- **Redacted Diagnostics:** `agentpacer doctor` redacts user home directories to `~` / `%USERPROFILE%` so diagnostic output can be pasted safely into public GitHub issues.
- **Disclosure Policy:** Include `SECURITY.md` at the repository root.

---

## 3. System Architecture (3-Layer Local-First Design)

```text
  Passive Sources (Instant, Zero Extra Calls)
  ├── claude statusLine hook ──▶ `agentpacer ingest claude` ──┐
  ├── agy statusLine hook    ──▶ `agentpacer ingest agy`    ──┼──▶ [Atomic State Store]
  └── ~/.codex/sessions/     ──▶ file watcher / tail scan   ──┘      (state.json)
                                                                           ▲
  Zero-Token Active Refresh (Tray Open / Manual / On-Demand API)           │
  ├── `claude --safe-mode --strict-mcp-config --ax-screen-reader` (/usage) │
  ├── `codex app-server --stdio` (`account/rateLimits/read`) ──────────────┤
  └── `agy usage --json`                                                   │
                                                                           ▼
                                                        ┌────────────────────────────────┐
                                                        │  Dual Query & Service Layer    │
                                                        │  1. CLI (`status --json`)      │
                                                        │  2. Daemon (`127.0.0.1:47821`) │
                                                        └──────┬─────────────────┬───────┘
                                                               │                 │
                                                  SSE + HTTP   ▼                 ▼   HTTP / CLI / file fallback
                                                    [Minimal Tray App]   [External Consumers:
                                                                          superspace MCP, Web Dashboards, Scripts]
```

### 3.1 Layer 1 — Local State Store
- **Location (OS-standard user data directory):**
  - Windows: `%LOCALAPPDATA%\agentpacer\state.json`
  - Linux: `$XDG_DATA_HOME/agentpacer/state.json` or `~/.local/share/agentpacer/state.json`
  - macOS: `~/Library/Application Support/agentpacer/state.json`
- **Concurrency & Atomicity:**
  - Writes acquire an advisory OS file lock (`state.lock`), write to a sibling temporary file, `fsync`, and atomically rename over `state.json`.
  - Reads deserialize `state.json` cleanly even if `agentpacer serve` is not running.
- **Merge Semantics:**
  - Incoming passive snapshots (`ingest`) update only the matching provider entry if the incoming reading is newer or carries populated quota fields.
  - **Bucket-level merge:** When a partial passive payload arrives (such as `agy` `statusLine` reporting only active-model buckets), `agentpacer` updates matching `(model_group, name)` windows in place while preserving other cached buckets obtained from prior active refreshes (`agy usage --json`).
  - Expired windows (`now > resets_at`) are never overwritten with stale `used_pct` as "live"; consumers compute `reset_passed: true` at read time.

### 3.2 Layer 2 — Provider Adapters (`Provider` Trait)
Each provider implements a unified Rust trait supporting passive ingestion/reading and zero-token active refresh.

#### 3.2.1 Claude Code (`claude`)
- **Passive Capture (`statusLine` hook):**
  - Configured in `~/.claude/settings.json` to pipe `stdin` JSON to `agentpacer ingest claude`.
  - Reads `rate_limits.five_hour.{used_percentage, resets_at}` and `rate_limits.seven_day.{used_percentage, resets_at}` (`resets_at` in Unix epoch seconds).
  - Completes in `< 15 ms`, writes only if `rate_limits` is present (it may be absent on the first turn before a response or on raw API-key sessions).
  - **Non-destructive hook wrapping:** Because users often already configure a custom `statusLine` command in `~/.claude/settings.json`, `agentpacer setup claude` must wrap/passthrough any existing command so the user keeps their terminal status bar.
- **Zero-Token Active Refresh (`cli_pty`):**
  - Spawns `claude --safe-mode --strict-mcp-config --ax-screen-reader` inside a hidden pseudo-terminal (`portable-pty`) from a dedicated empty probe directory (e.g., `%LOCALAPPDATA%\agentpacer\claude-probe`) to prevent workspace trust or project `.mcp.json` approval prompts.
  - Sends `/usage` and waits (bounded timeout, default `10s`) for the **two-stage render**: `/usage` first paints cached percentages alongside `Refreshing usage…` and updates `1–2s` later with live percentages. The adapter must wait for `Refreshing usage…` to finish and parse the post-refresh values (never pre-refresh cached numbers), then terminate the child cleanly.
  - Parses observed reset string formats (`Resets 11:10pm (America/New_York)` and `Resets Dec 14, 2pm (America/New_York)`) with IANA timezone resolution via `chrono-tz`.
- **Explicit Design Constraints:**
  - *Never* calls `https://api.anthropic.com/api/oauth/usage` directly (subject to aggressive `429` throttling and Consumer ToS restrictions on third-party OAuth token reuse).
  - *Never* uses `claude -p "hi"` for refresh (`statusLine` is a TUI feature and does not fire in `-p` print mode).

#### 3.2.2 OpenAI Codex CLI (`codex`)
- **Passive Capture (`session_log`):**
  - Watches `~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl` (respecting `$CODEX_HOME` if set) using filesystem notifications (`notify`), plus fast newest-file tail scanning on CLI `status` reads.
  - Scans backward from the end of the newest rollout file for the latest `event_msg` with `payload.type == "token_count"` and non-null `payload.rate_limits`.
  - Uses **snake_case** fields: `payload.rate_limits.{limit_id, limit_name, primary, secondary}` where each window provides `{ used_percent, window_minutes, resets_at }` (`resets_at` in Unix epoch seconds).
- **Zero-Token Active Refresh (`rpc`):**
  - Spawns `codex app-server --stdio` (one-shot child process with bounded timeout, default `8s`; resolving Windows npm `.cmd` shims safely), completes the JSON-RPC initialization handshake, calls `account/rateLimits/read`, parses the structured response, and closes stdin/exits cleanly.
  - Uses **camelCase** fields: `result.rateLimits` and `result.rateLimitsByLimitId` map with `{ usedPercent, windowDurationMins, resetsAt }`.
  - **Protocol details:** Response frames omit `"jsonrpc": "2.0"`, and `stdout` streams unsolicited notifications (e.g., `configWarning`, `remoteControl/status/changed`) prior to the matching `id` response; the reader must skip notifications until the matching `id` arrives.
  - **Strict stripping:** Discard `accountId`, `credits`, and `rateLimitResetCredits` at parse time.
- **Explicit Design Constraints:**
  - *Never* calls `chatgpt.com/backend-api/wham/usage` directly with extracted `auth.json` tokens.
  - *Never* relies on `codex exec "hi"` rollout logs (`codex exec` leaves `rate_limits` as `null` in rollout JSONL).

#### 3.2.3 Google Antigravity (`agy`)
- **Passive Capture (`statusLine` hook):**
  - Configured in `~/.gemini/antigravity-cli/settings.json` (`statusLine.{type, command, enabled, stack_with_default}`; executed via `cmd /c` on Windows and `sh -c` on Unix). Setting `stack_with_default: true` allows `agentpacer setup agy` to run alongside the built-in status line.
  - Reads `quota` as a map keyed by bucket ID: `quota.<bucket_id>.{remaining_fraction | remaining_amount, reset_time, reset_in_seconds, disabled}`. `quota` may be absent or `null` at session startup before the first quota fetch.
  - Strictly discards PII fields (`email`, `cwd`, `transcript_path`, `conversation_id`, `session_id`) at ingestion time.
- **Zero-Token Active Refresh (`cli_json`):**
  - Runs `agy usage --json` (bounded timeout, default `8s`).
  - Parses the wrapper `command.data.groups[].buckets[]`, where each bucket has `id`, `window` (`"5h"` | `"weekly"`), `remaining_fraction`, and optional `reset_time` (omitted when untouched at `remaining_fraction == 1`).
  - Normalizes `window: "weekly"` → `"7d"` (`window_minutes: 10080`), `window: "5h"` → `"5h"` (`window_minutes: 300`), and `used_pct = (1.0 - remaining_fraction) * 100.0`.
  - Maps bucket/pool prefixes to canonical `model_group` identifiers: `gemini-*` / `"Gemini Models"` → `"gemini"`, `3p-*` / `"Claude and GPT models"` → `"claude_gpt"`, with unknown prefixes falling back to their raw prefix.
- **Missing Binary Handling:**
  - If `agy` is not found on `PATH` (e.g., only the Antigravity IDE/desktop app is installed), the adapter reports `status: "unavailable"` with a clear remediation hint rather than failing other providers.

#### 3.2.4 Refresh Policy, Cooldown & Single-Flight Protection
- **Zero Periodic Background Polling:** The service never schedules unattended background timers against vendor CLIs.
- **Single-Flight Deduplication:** Concurrent refresh requests for the same provider share one in-flight CLI execution.
- **Cooldowns:** Default `30s` per-provider cooldown for automatic/default refreshes (`GET /v1/usage` returns the recent cached snapshot seamlessly when within cooldown). Explicit `POST /v1/refresh` (manual Refresh button or explicit force refresh) supports `?force=true` subject to a hard safety floor (default `10s`, returning HTTP `429` with `retry_after_seconds` if hit faster).

### 3.3 Layer 3 — Interfaces & Consumers

#### 3.3.1 CLI (`agentpacer`)
| Command | Purpose |
| :--- | :--- |
| `agentpacer status [--json] [--provider <id>] [--refresh]` | Print normalized usage, remaining time until reset, and freshness for all (or one) provider. |
| `agentpacer ingest <claude\|agy>` | Read `stdin` hook JSON, update `state.json` atomically, emit optional statusline `stdout`, exit `0`. |
| `agentpacer refresh [--provider <id>] [--force]` | Trigger zero-token active refresh via official CLI adapters. |
| `agentpacer serve [--port 47821] [--no-tray]` | Start the background HTTP/SSE server, Codex session watcher, and minimal tray UI. |
| `agentpacer setup <claude\|agy\|codex\|autostart>` | Non-destructively install `statusLine` wrapper config or Windows login autostart (with `--dry-run`). |
| `agentpacer doctor [--json]` | Check installed CLI versions, `statusLine` hook wiring, Codex log directory, service health, and emit redacted diagnostics. |

#### 3.3.2 Local HTTP & SSE API (`http://127.0.0.1:47821`)
Because the `/v1` surface is intentionally small (4 endpoints), it is documented directly in `README.md` with example payloads and `curl` snippets rather than a separate `docs/API.md` or OpenAPI spec.

| Endpoint | Method | Behavior |
| :--- | :--- | :--- |
| `/v1/health` | `GET` | Returns service version, uptime, and enabled providers. |
| `/v1/usage` | `GET` | **Default-live:** runs zero-token active refresh (single-flight + `30s` cooldown; serves cached seamlessly if refreshed within `30s`) and returns normalized `UsageReport` JSON (`?provider=claude\|codex\|agy` optional). Pass `?cached=true` for an instant (`< 5 ms`) cached snapshot without spawning CLIs. |
| `/v1/refresh` | `POST` | Explicit refresh trigger for the manual **Refresh** button (`{"providers": [...]}` optional, `?force=true` optional). Returns `200 OK` with updated `UsageReport`, or `429 Too Many Requests` with `retry_after_seconds` if inside the `10s` hard safety floor. |
| `/v1/events` | `GET` | Server-Sent Events (`text/event-stream`) pushing updated `UsageReport` payloads whenever passive hooks, Codex logs, or live refreshes update a provider. |

#### 3.3.3 Minimal Native Tray App
- **System Tray Icon:** Lives in the Windows notification area; tooltip summarizes lowest **% remaining** and **remaining time until reset** across providers (e.g., `claude 5h 76% left (3h 45m)`), rather than a calendar day/clock timestamp.
- **Standalone Window Launch & Close-to-Tray:** Left-clicking the tray icon (or selecting **Open AgentPacer**) opens/focuses a frameless, resizable custom-topbar desktop window (`440×580`, orientation-aware minimums of `240×360` portrait / `360×150` landscape with zero scrollbars, `decorations: false`, `maximizable: false`, draggable custom header with only the close-to-tray `×` control plus 8-way edge/corner resize handles; never auto-hides on blur or refresh) using the Windows GUI subsystem (`windows_subsystem = "windows"`) so launching the executable shows no visible console window. The card layout dynamically switches between stacked vertical cards and a side-by-side horizontal row whenever window width exceeds height (`aspect-ratio > 1`). Clicking the custom close button (`×`) hides the window back to the system tray while keeping the background service alive; selecting **Quit** from the tray menu exits completely.
- **Click-Through Translucent Overlay Mode:** Clicking **Overlay** (or toggling **Overlay Mode** in the tray menu) keeps the exact same window geometry and card coordinates (hiding chrome via `visibility: hidden` and preserving border/padding/gaps so content never shifts) while setting always-on-top, translucent styling, and cursor transparency (`set_ignore_cursor_events(true)`). While locked in overlay mode, local OS cursor tracking automatically dims the overlay when the cursor is away and smoothly brightens it on hover—or, when **Fade Overlay on Monitor** (`overlay_fade_on_monitor` in `config.toml`, toggled via the footer `Dim: Away` / `Dim: Screen` button or tray menu) is enabled for side-monitor setups, stays solid while the cursor is on another display and fades whenever the cursor enters that monitor's screen. Right-click the tray icon → **Overlay Mode** (or left-click the tray icon) to exit overlay mode and restore interactive controls.
- **Compact Ring Gauges Toggle:** Users can toggle between horizontal progress bars (`Bars`) and compact circular SVG ring gauges (`Rings`) via the topbar toggle button or the tray menu's **Ring Gauges** checkmark (persisted in local UI preferences) to fit smaller overlay window sizes. An optional **Show Antigravity Claude/GPT** toggle (`Agy 3P: Off` by default, persisted in local UI preferences and accessible from both the footer and tray menu) omits Antigravity's third-party pool and the redundant `Gemini ·` label completely when off so all three provider cards maintain identical ring/bar alignment.
- **On Window Open (Instant Paint + Live Refresh):** Immediately renders the cached snapshot (`GET /v1/usage?cached=true`) in ~0 ms and automatically kicks off a live zero-token refresh (`GET /v1/usage`, respecting the `30s` cooldown) so gauges update live within ~2–4s. Displays:
  - Provider cards (`Claude Code`, `Codex`, `Antigravity`), with a subtle priority accent highlight on whichever active provider's weekly (`7d`) window resets soonest while retaining `> 5%` remaining on both `5h` and `7d`
  - Remaining-capacity progress bars and **% remaining** (`76% left`) per window (`5h`, `7d`, or per-`model_group`), with `% used` and exact local clock timestamp available as secondary hover detail
  - **Remaining time until reset by default** (`Resets in 3h 45m`, `Resets in 1d 22h`), with exact local clock timestamp available only as secondary hover detail
  - Freshness & source pill (`Observed 4m ago via statusline` or `Reset passed — refresh to verify`)
  - Manual **Refresh** button (with per-provider spinner & cooldown indicator)
- **While Tray Stays Open (Hybrid Reset Handling & Toggle):** Zero periodic background polling—updates arrive via SSE from passive CLI hooks/Codex log watcher, plus the manual **Refresh** button (`POST /v1/refresh`). When a window's `resets_at` passes, the tray app and UI immediately show an optimistic **`100% left`** (`Reset (unverified)`). With **Auto-Refresh on Reset** enabled (on by default; toggleable in the window footer and tray menu, persisted in `config.toml`), a purely local timer fires **one single** targeted `POST /v1/refresh` for that provider `15s` after `resets_at` **only while the window or overlay is visible**; when toggled off or hidden in the tray, zero vendor refreshes run until the next passive hook or window open.
- **Local-Timer Reset & Threshold Alerts:** Optional Windows desktop toast alerts fired from a purely local timer when `resets_at` passes (zero server requests), plus threshold alerts (e.g., `85%`) when passive capture or a refresh observes a crossing.

#### 3.3.4 External Consumers (`superspace` MCP & Web Dashboards)
- **`superspace` MCP ToolPack:** Calls `GET http://127.0.0.1:47821/v1/usage` for fresh data (or `?cached=true` when `< 500 ms` latency is required), falling back cleanly to `agentpacer status --json` or reading `state.json` directly if the service is stopped. Always respects `freshness` and `stale_seconds`.
- **External Web Dashboards / Scripts:** Opt in via `allowed_origins` in `config.toml` and consume `/v1/usage`, `/v1/refresh`, and `/v1/events` without duplicating vendor CLI/log adapters.

---

## 4. Normalized Data Schema (`v1`)

### 4.1 Example `UsageReport` Payload
```json
{
  "schema_version": 1,
  "generated_at": "2026-12-10T22:15:00Z",
  "providers": [
    {
      "provider": "claude",
      "status": "ok",
      "freshness": "recent",
      "source": "statusline",
      "observed_at": "2026-12-10T22:11:00Z",
      "stale_seconds": 240,
      "windows": [
        {
          "name": "5h",
          "model_group": null,
          "window_minutes": 300,
          "used_pct": 24.0,
          "remaining_pct": 76.0,
          "resets_at": "2026-12-11T02:00:00Z",
          "resets_in_seconds": 13500,
          "resets_in_human": "3h 45m",
          "reset_passed": false
        },
        {
          "name": "7d",
          "model_group": null,
          "window_minutes": 10080,
          "used_pct": 61.5,
          "remaining_pct": 38.5,
          "resets_at": "2026-12-14T18:00:00Z",
          "resets_in_seconds": 330300,
          "resets_in_human": "3d 19h",
          "reset_passed": false
        }
      ],
      "error": null
    },
    {
      "provider": "agy",
      "status": "ok",
      "freshness": "live",
      "source": "cli_json",
      "observed_at": "2026-12-10T22:14:55Z",
      "stale_seconds": 5,
      "windows": [
        {
          "name": "5h",
          "model_group": "gemini",
          "window_minutes": 300,
          "used_pct": 18.0,
          "remaining_pct": 82.0,
          "resets_at": "2026-12-11T01:14:55Z",
          "resets_in_seconds": 10795,
          "resets_in_human": "2h 59m",
          "reset_passed": false
        },
        {
          "name": "7d",
          "model_group": "gemini",
          "window_minutes": 10080,
          "used_pct": 42.0,
          "remaining_pct": 58.0,
          "resets_at": "2026-12-12T20:14:55Z",
          "resets_in_seconds": 165595,
          "resets_in_human": "1d 21h",
          "reset_passed": false
        },
        {
          "name": "5h",
          "model_group": "claude_gpt",
          "window_minutes": 300,
          "used_pct": 0.0,
          "remaining_pct": 100.0,
          "resets_at": null,
          "resets_in_seconds": null,
          "resets_in_human": null,
          "reset_passed": false
        },
        {
          "name": "7d",
          "model_group": "claude_gpt",
          "window_minutes": 10080,
          "used_pct": 0.0,
          "remaining_pct": 100.0,
          "resets_at": null,
          "resets_in_seconds": null,
          "resets_in_human": null,
          "reset_passed": false
        }
      ],
      "error": null
    }
  ]
}
```

### 4.2 Field Notes & Enum Definitions
- **`QuotaWindow` timing fields:**
  - `window_minutes`: `Option<u32>` (`300` for `5h`, `10080` for `7d`).
  - `resets_at`: `Option<DateTime<Utc>>` (`null` when untouched/omitted by the provider).
  - `resets_in_seconds`: `Option<i64>` (`null` when `resets_at` is `null`; clamped to `0` when passed).
  - `resets_in_human`: `Option<String>` — default countdown string (`"3h 45m"`, `"1d 22h"`, `"42m"`, `"< 1m"`, `"reset passed"`, or `null` when `resets_at` is `null`).
  - `reset_passed`: `bool` (`false` when `resets_at` is `null`).
- **`status`:** `"ok"` | `"degraded"` | `"unavailable"` | `"error"`
- **`freshness`:**
  - `"live"`: `stale_seconds <= 60` and no window has passed `resets_at`
  - `"recent"`: `60 < stale_seconds <= 900` (15 minutes)
  - `"stale"`: `stale_seconds > 900`
  - `"reset_passed"`: at least one window has `now > resets_at` since `observed_at`
  - `"unavailable"`: no reading recorded yet or provider CLI unavailable
- **`source`:** `"statusline"` | `"session_log"` | `"rpc"` | `"cli_json"` | `"cli_pty"`

---

## 5. Tech Stack & Proposed Rust Repository Layout

### 5.1 Core Dependencies
- **Async & HTTP/SSE:** `tokio`, `axum`
- **Serialization & CLI:** `serde`, `serde_json`, `clap`, `chrono`, `chrono-tz`, `thiserror`
- **File Watching & Locks:** `notify`, `fs2` (or `std::fs` lock equivalent)
- **Zero-Token PTY Adapter:** `portable-pty`, `vt100` (optional screen-buffer parsing)
- **Tray & UI Shell:** **Tauri 2** (`agentpacer-tray`) standalone tray-launched desktop window over Windows WebView2 (pre-created hidden window for instant open, close-to-tray on `×`, minimal vanilla HTML/CSS/JS frontend, plus first-party Tauri plugins: `notification`, `single-instance`). The CLI (`agentpacer`) stays a separate pure-Rust binary in the Cargo workspace so `statusLine` hooks remain `~5–15 ms` with zero WebView overhead.

### 5.2 Proposed Repository Tree
```text
agentpacer/
├── .github/
│   └── workflows/
│       └── ci.yml                 # cargo test, clippy, fmt, gitleaks + PII regex scan
├── crates/
│   ├── agentpacer-core/           # Schema, state store, provider trait, claude/codex/agy adapters
│   ├── agentpacer-server/         # Loopback axum HTTP/SSE server, Codex watcher, cooldown manager
│   ├── agentpacer-tray/           # Tauri 2 standalone tray-launched desktop app + loopback server host
│   └── agentpacer-cli/            # Pure-Rust CLI entrypoint (`ingest`, `status`, `refresh`, `serve`, `setup`, `doctor`)
├── scripts/
│   └── check-hygiene.py           # Cross-platform secret/PII/path hygiene scanner
├── ui/                            # Minimal tray popup UI assets
├── docs/
│   └── SPEC.md
├── tests/
│   └── fixtures/                  # Synthetic-only test fixtures (never real user logs)
├── .gitignore
├── Cargo.toml
├── README.md                      # Overview, quick start, and /v1 API reference
└── SECURITY.md
```

---

## 6. Phased Delivery Roadmap

- **Phase 0 — Local Telemetry Verification (No Repo Commits of Raw Data):**
  Verify exact local outputs on the target machine for `claude` (`/usage` PTY layout & `statusLine` JSON), `codex` (`rollout-*.jsonl` & `codex app-server` `account/rateLimits/read`), and `agy` (`agy usage --json` & `statusLine` JSON); author synthetic fixtures from those schemas.
- **Phase 1 — Core Store & Passive CLI:**
  Implement `agentpacer-core` schema, atomic `state.json` store, `ingest claude`, `ingest agy`, Codex rollout log tail reader, `status --json`, and redacted `doctor`.
- **Phase 2 — Zero-Token Active Refresh:**
  Implement `codex app-server` JSON-RPC client, `agy usage --json` runner, `claude` ConPTY `/usage` runner, single-flight deduplication, `30s` default cooldown, and `10s` hard safety floor.
- **Phase 3 — Background Service, Minimal Tray App & Alerts:**
  Implement `agentpacer serve` (`127.0.0.1:47821` + SSE + opt-in `allowed_origins`), minimal tray app with refresh-on-open, passive SSE updates, local-timer reset alerts, and `setup autostart`.
- **Phase 4 — `superspace` Integration:**
  Add an opt-in `quota` ToolPack in `superspace` consuming `GET /v1/usage` (and `?cached=true`) with CLI/file fallback.

---

## 7. Locked Decisions Summary

All pre-coding decisions are resolved:
1. **Project & Binary Name:** `AgentPacer` (`agentpacer`) — standalone repository (`agent-pacer/`, `main` branch) bound to the `AgentPacer` Subspace via `superspace registry bind`.
2. **Repo Scope & Refresh Model:** Rust backend, pure-Rust CLI, and Tauri 2 standalone tray-launched desktop app (`agentpacer-tray`, close-to-tray); `/v1` API documented directly in `README.md`; zero periodic background polling (refresh on window open + passive capture while open + default-live `GET /v1/usage` with `?cached=true`).
3. **Reset & Quota Display (`v0.2`):** Remaining percentage (`% left`) and countdown-first reset display (`resets_in_human`) in taskbar/tray UI, CLI table, and API, nullable `resets_at`/`resets_in_seconds`, `window_minutes` included in `QuotaWindow`, bucket-level merge semantics, and canonical `agy` `model_group` names (`"gemini"`, `"claude_gpt"`).
4. **Visibility & Licensing:** Public portfolio repository (All Rights Reserved — no `LICENSE` file).

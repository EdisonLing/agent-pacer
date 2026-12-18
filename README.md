# AgentPacer

> Unified, zero-token usage dashboard, local loopback service, and CLI for **Claude Code (`claude`)**, **OpenAI Codex CLI (`codex`)**, and **Google Antigravity (`agy`)**.

`AgentPacer` (`agentpacer`) tracks rolling session (`5h`), weekly (`7d`), and model-pool quotas locally without consuming inference tokens, scraping browser cookies, or reading vendor credentials.

## Highlights

- **Zero-Token Telemetry:**
  - **Claude Code (`claude`):** Passive `statusLine` hook ingestion + zero-flash `~/.claude/projects/**/*.jsonl` mid-task activity watcher (90s cooldown, 60s dedup against `statusLine`) + optional IDE `Stop` hook (`notify claude`) + zero-token ConPTY `/usage` refresh.
  - **OpenAI Codex CLI & App (`codex`):** Passive `~/.codex/sessions/.../rollout-*.jsonl` tail watcher + zero-flash `~/.codex/` desktop app WAL activity watcher + zero-token `codex app-server --stdio` (`account/rateLimits/read`) refresh (including non-PII free-reset availability & soonest expiration).
  - **Google Antigravity (`agy`):** Passive `statusLine` hook ingestion + zero-flash `~/.gemini/antigravity/conversations/` activity watcher (pluggable backend with `hooks.json` `Stop` preserved cleanly) + zero-token `agy usage --json` refresh.
- **Zero Periodic Background Polling:** Active refreshes run only on tray open, manual refresh, or on-demand API/CLI calls, protected by single-flight coalescing and a `30s` per-provider cooldown (`10s` hard safety floor).
- **Countdown-First Remaining Capacity:** Taskbar tooltip, desktop cards, CLI output, and `/v1/usage` emphasize **% remaining** (`76% left`) and remaining time until reset (`resets_in_human`, e.g. `3h 45m`, `1d 22h`) alongside exact UTC `resets_at` timestamps.
- **Standalone Frameless Tray App & Click-Through HUD Overlay:** Launches as a close-to-tray frameless window with pixel-locked translucent **Overlay Mode** (hover-fade or side-monitor fade), toggleable **Ring Gauges** or progress bars, dynamic portrait/landscape layout, priority provider highlight, compact per-vendor age indicator (`now`, `<5m`, `<15m`, `<1h`, `<2h`–`<12h`, `>12h`), and hybrid optimistic reset handling.
- **Local-First Atomic State:** Snapshots persist atomically to OS user data storage (`%LOCALAPPDATA%\agentpacer\state.json` on Windows, `~/.local/share/agentpacer/state.json` on Linux, `~/Library/Application Support/agentpacer/state.json` on macOS).
- **Security & Privacy First:** Binds strictly to `127.0.0.1:47821`, validates `Host` headers, closes CORS by default, and strips emails, account IDs, workspace paths, and transcripts at ingestion time.

## Desktop & Overlay Experience

- **Frameless Custom-Topbar Window & Remembers Layout:** Left-clicking the tray icon opens a resizable desktop window (`440×580` default) with a draggable header, close-to-tray `×` control, and 8-way edge/corner resize handles. Cards automatically switch between stacked vertical rows and side-by-side horizontal columns when the window is wider than tall. Your last window position, size, open/hidden state, and **Overlay Mode** persist across restarts (with proportional relative-coordinate fallback onto your primary screen if a side monitor is unplugged).
- **Pixel-Locked Translucent Overlay:** Clicking **Overlay** (or toggling **Overlay Mode** in the tray menu) hides window chrome in place so gauges never shift and enables always-on-top cursor passthrough with three **Overlay Fade** modes in **⚙ Settings & Live Hooks**:
  - **Auto (default):** Uses **Monitor** fade when 2+ displays are connected and **Hover** fade on a single display.
  - **Monitor:** Stays solid while your cursor is on another display and fades whenever your cursor enters the overlay's monitor.
  - **Hover:** Stays solid normally and fades only when your cursor hovers directly over the overlay window.
- **Compact Rings, Alignment, Pacing Modes & Pace-Gap Glow:** Switch between **Bars** and circular **Rings** (both displaying crisp white pace-target tick marks on active windows) and choose `Visual Effects: Low | Glow` (`Low` keeps minimal gauges with a subtle recommended border; `Glow` adds a smooth breathing halo plus luminous surplus sheen and dashed/hatched over-pace deficit indicators). Open **⚙ Settings & Live Hooks** (or right-click the tray → **Settings & Live Hooks…**) to toggle **Enabled Vendors**, live CLI/IDE hooks (`Claude CLI`, `Claude IDE`, `Antigravity CLI`, `Antigravity IDE / 2.0`), **Start on Login**, **Overlay Fade** (`Auto | Monitor | Hover`), **Show Antigravity Claude/GPT** (`Agy 3P`), **Auto-Refresh on Reset**, **Weekly Pacing** (`Linear` even burn vs. `Smart` urgency-weighted weekly allocation), and **Visual Effects** — with a compact dismissible footer prompt only when detected CLIs still need live hooks.
- **Global Weekly Pacing, Per-Vendor Age, Free-Reset Dot & Hybrid Resets:** The normal-mode footer shows a weighted **Global Weekly Pacing** badge (`Week 62% (+9%)`) across all active enabled vendors even when reset days are staggered, while each card header shows a compact grey age label (`now`, `<5m`, `<15m`, `<1h`, `<2h`–`<12h`, `>12h`) ticked locally from `observed_at` (with full timestamp and source on hover) and, when a provider exposes claimable free resets (such as Codex), a compact urgency-colored dot (`> 7d` / no expiry = green, `2d–7d` = amber, `<= 48h` = red, with live expiry countdown on hover). Passed resets immediately show an optimistic `100% left` and, when **Auto-refresh** is on while visible, run one targeted verification refresh 15s post-reset.

## Repository Layout

```text
agentpacer/
├── .github/workflows/         # CI (fmt/clippy/test/gitleaks/hygiene) & Windows release workflow
├── crates/
│   ├── agentpacer-core/       # Normalized v1 schema, timing, store, refresh, provider adapters
│   ├── agentpacer-server/     # Loopback axum HTTP/SSE server and file watchers
│   ├── agentpacer-cli/        # Pure-Rust CLI entrypoint (`agentpacer`)
│   └── agentpacer-tray/       # Standalone tray-launched desktop app (`agentpacer-tray`)
├── docs/SPEC.md               # Technical specification (v0.2)
├── scripts/                   # Hygiene scanner & third-party notices generator
├── tests/fixtures/            # Synthetic anonymized test fixtures only
└── ui/                        # Minimal desktop UI assets (`index.html`, `styles.css`, `app.js`)
```

## Portable Windows Release

If downloading a prebuilt Windows portable `.zip` release instead of building from source:

- **Keep both executables together in a permanent folder:** Extract **both** `agentpacer-tray.exe` and `agentpacer.exe` into a permanent directory (for example `%LOCALAPPDATA%\Programs\AgentPacer\`) *before* enabling live hooks or **Start on Login**, because hook commands and the startup registry entry store the executable path at setup time.
- **First launch & auto-detection:** Opening `agentpacer-tray.exe` for the first time shows the dashboard window immediately, auto-detects installed tools (`claude`, `codex`, `agy`), and persists initial defaults in `config.toml`. If you install a new agent CLI later while AgentPacer is running, restart AgentPacer so its file watcher attaches.
- **SmartScreen, Smart App Control & WebView2:** Release binaries are currently unsigned. Windows SmartScreen may ask for confirmation on first launch (**More info -> Run anyway**), while Windows 11 systems with **Smart App Control (SAC)** enforced block unsigned executables. Requires Microsoft Edge WebView2 Runtime (preinstalled on Windows 11 and most updated Windows 10 systems). Each release archive also bundles `THIRD_PARTY_NOTICES.txt` covering open-source Rust/Tauri dependencies.

## Quick Start

```bash
# Build all binaries (CLI + tray app)
cargo build --workspace

# Run all unit, integration, and fixture hygiene tests
cargo test --workspace

# Inspect installed CLIs, hook status, and redacted paths
cargo run -p agentpacer-cli -- doctor

# Trigger a live zero-token active refresh across claude, codex, and agy
cargo run -p agentpacer-cli -- refresh

# Show cached/passive usage table (or JSON)
cargo run -p agentpacer-cli -- status
cargo run -p agentpacer-cli -- status --json

# Non-destructively preview or install CLI statusLine hooks (and optional IDE Stop hooks)
cargo run -p agentpacer-cli -- setup claude --dry-run
cargo run -p agentpacer-cli -- setup agy --dry-run
cargo run -p agentpacer-cli -- setup agy-ide --dry-run
cargo run -p agentpacer-cli -- setup claude-ide --dry-run

# Launch the standalone tray-launched desktop app + embedded loopback server
cargo run -p agentpacer-tray

# Or run the headless loopback HTTP/SSE server only
cargo run -p agentpacer-cli -- serve --no-tray
```

### CLI Commands

| Command | Purpose |
| :--- | :--- |
| `agentpacer status [--json] [--provider <id>] [--refresh]` | Show normalized usage, pacing targets, remaining time until reset, and freshness |
| `agentpacer recommend [--json] [--live] [--provider <id>...] [--min-5h-pct <n>] [--min-weekly-pace-ratio <n>]` | Rank enabled vendors by weekly pacing surplus and return the recommended vendor |
| `agentpacer ingest <claude\|agy>` | Read `statusLine` JSON from `stdin` and update `state.json` atomically |
| `agentpacer notify <claude\|agy>` | Handle `Stop` hook events cleanly (emit `{}` and trigger async background refresh when cooldown allows) |
| `agentpacer refresh [--provider <id>] [--force] [--json]` | Run zero-token active refresh via official CLI adapters |
| `agentpacer serve [--port 47821] [--no-tray]` | Launch the tray app or headless loopback HTTP/SSE server |
| `agentpacer setup <claude\|claude-ide\|agy\|agy-ide\|codex\|autostart> [--dry-run] [--uninstall]` | Non-destructively configure hooks, zero-flash Antigravity IDE watcher, or login autostart |
| `agentpacer doctor [--json]` | Emit redacted diagnostics for CLI availability, hook wiring, and service health |

## Local `/v1` Loopback API (`http://127.0.0.1:47821`)

| Endpoint | Method | Behavior |
| :--- | :--- | :--- |
| `/v1/health` | `GET` | Service version, uptime, and enabled providers |
| `/v1/usage` | `GET` | Default-live usage report with per-window `pacing`, optional `reset_credits`, `pacing_mode`, `global_pacing`, and `recommended` (single-flight + `30s` cooldown; `?provider=claude\|codex\|agy` and `?pacing=linear\|smart` optional). Pass `?cached=true` for an instant (`< 5 ms`) read-only snapshot |
| `/v1/recommend` | `GET` | Pacing-aware vendor ranking & surplus signal (`?cached=true` default, `?providers=`, `?pacing=linear\|smart`, `?min_5h_pct=`, `?min_7d_pct=`, `?min_weekly_pace_ratio=`, `?max_stale_seconds=`) |
| `/v1/refresh` | `POST` | Explicit refresh trigger (`{"providers": [...]}` and `?force=true` optional; `?async=true` returns `202 Accepted` immediately while refreshing in background; returns `429` with `retry_after_seconds` inside the `10s` hard floor) |
| `/v1/events` | `GET` | Server-Sent Events (`text/event-stream`) emitting `event: usage` payloads |

### Example `curl` Requests

```bash
# Instant cached snapshot (no CLI subprocesses spawned)
curl -s "http://127.0.0.1:47821/v1/usage?cached=true"

# Default-live usage report (30s cooldown + single-flight protected)
curl -s "http://127.0.0.1:47821/v1/usage"

# Force refresh a specific provider
curl -s -X POST "http://127.0.0.1:47821/v1/refresh?force=true" \
  -H "Content-Type: application/json" \
  -d '{"providers":["claude"]}'
```

### Example `UsageReport` (`v1`)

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

## Documentation & Security

- Technical specification: [docs/SPEC.md](docs/SPEC.md)
- Changelog: [CHANGELOG.md](CHANGELOG.md)
- Security & privacy policy: [SECURITY.md](SECURITY.md)

## Copyright & Licensing

All Rights Reserved. This repository is source-visible for portfolio review only; no open-source license is granted for redistribution or derivative use.

*Independent project; not affiliated with or endorsed by Anthropic, OpenAI, or Google. All product names and trademarks remain the property of their respective owners.*

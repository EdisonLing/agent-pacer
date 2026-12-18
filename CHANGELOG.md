# Changelog

All notable changes to `AgentPacer` are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.1] - 2026-12-18

### Added
- **Zero-flash Claude IDE activity watcher:** Watches `~/.claude/projects/**/*.jsonl` write timestamps (metadata-only, `4s` debounce / `90s` max-wait and cooldown, `60s` deduplication against `statusLine`, probe directory excluded) to trigger hidden ConPTY `/usage` refreshes mid-task.
- **Codex free-reset availability & urgency dot:** Extracts non-PII `available_count` and soonest `expiresAt` from Codex `account/rateLimits/read` (`rateLimitResetCredits`) into `ProviderReport.reset_credits`, displays a `Free resets available` summary in `agentpacer status`, and shows an expiration urgency dot (`>7d` or no expiry = green, `2d–7d` = amber, `<=48h` = red with glow pulse) plus live countdown tooltip on provider cards.
- **3-way Overlay Fade mode (`Auto` | `Monitor` | `Hover`):** Replaced the binary monitor-fade toggle with `overlay_fade_mode` (`"auto"` default: Monitor fade when 2+ displays are connected, Hover fade on a single display), migrating legacy `overlay_fade_on_monitor` configs automatically.

### Changed
- **Hourly age increments:** Per-vendor card age indicator now shows hourly steps (`<2h` through `<12h`) between `<1h` and `>12h`.
- **Overlay hover default & Settings UI polish:** Overlay Mode stays solid by default and fades when hovered; improved Settings drawer caption readability and section divider spacing.

### Fixed
- **Untouched `5h` window handling:** Treated omitted `5h` windows alongside active `7d` windows as untouched (`100%` remaining) in `/v1/recommend` and Claude `statusLine` parsing.

## [0.1.0] - 2026-12-14

### Added
- **Zero-token multi-vendor telemetry:** Official adapters for **Claude Code (`claude`)** (`statusLine` hook w/ passthrough + IDE `Stop` hook + hidden ConPTY `/usage` probe), **OpenAI Codex CLI & App (`codex`)** (`rollout-*.jsonl` tail watcher + `~/.codex/` desktop app SQLite WAL watcher + native `codex app-server --stdio` JSON-RPC), and **Google Antigravity (`agy`)** (`statusLine` hook + zero-flash `~/.gemini/antigravity/conversations/` watcher + `agy usage --json`), with shared Windows CLI fallback discovery and `.cmd`/`.bat` shim wrapping.
- **Local-first atomic store & hybrid reset handling:** File-locked atomic `state.json` store with bucket-level merging, countdown-first `% remaining` (`% left`) display, optimistic `100% left` on passed resets, and optional single-shot `15s` post-reset verification while visible.
- **Pacing & recommendation engine:** `Linear` and pool-conserving urgency-weighted `Smart` weekly pacing, staggered-reset `GlobalPacing` weekly pool summary, and `/v1/recommend` + `agentpacer recommend` ranking.
- **Hardened loopback service (`/v1`):** `127.0.0.1:47821` HTTP/SSE daemon with `Host` header validation, opt-in CORS (`allowed_origins`), single-flight deduplication, `30s` cooldown, and `10s` hard safety floor.
- **Standalone tray & click-through overlay app (`agentpacer-tray`):** Tauri 2 frameless desktop window (`windows_subsystem = "windows"`) with close-to-tray, dynamic portrait/landscape layout, multi-monitor geometry persistence with proportional fallback, pixel-locked translucent Overlay Mode, toggleable `Bars` / `Rings` gauges, `Low` / `Glow` visual effects, local-timer alerts, and in-app **Settings & Live Hooks** drawer with first-run vendor detection.
- **Pure-Rust CLI (`agentpacer`):** Fast subcommands (`status`, `recommend`, `ingest`, `notify`, `refresh`, `serve`, `setup`, `doctor`) keeping hook execution around `5–15 ms`.
- **Hygiene & Windows portable release pipeline:** Automated PII/path/secret scanner (`scripts/check-hygiene.py`), `THIRD_PARTY_NOTICES.txt` generator, CI workflow, and portable Windows `.zip` + `SHA256SUMS.txt` GitHub Release workflow.

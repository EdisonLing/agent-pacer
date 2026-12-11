# AgentPacer

> Unified, zero-token usage dashboard, local loopback service, and CLI for **Claude Code (`claude`)**, **OpenAI Codex CLI (`codex`)**, and **Google Antigravity (`agy`)**.

`AgentPacer` (`agentpacer`) tracks rolling session (`5h`), weekly (`7d`), and model-pool quotas locally without consuming inference tokens, scraping browser cookies, or reading vendor credentials.

## Highlights

- **Zero-Token Telemetry:**
  - **Claude Code (`claude`):** Passive `statusLine` hook ingestion + zero-token ConPTY `/usage` refresh.
  - **OpenAI Codex CLI (`codex`):** Passive `~/.codex/sessions/.../rollout-*.jsonl` tail watcher + zero-token `codex app-server --stdio` (`account/rateLimits/read`) refresh.
  - **Google Antigravity (`agy`):** Passive `statusLine` hook ingestion + zero-token `agy usage --json` refresh.
- **Zero Periodic Background Polling:** Active refreshes run only on tray open, manual refresh, or on-demand API/CLI calls, protected by single-flight coalescing and a `30s` per-provider cooldown (`10s` hard safety floor).
- **Countdown-First Display:** Taskbar tooltip, tray cards, CLI output, and `/v1/usage` emphasize remaining time until reset (`resets_in_human`, e.g. `3h 45m`, `1d 22h`) alongside exact UTC `resets_at` timestamps.
- **Local-First Atomic State:** Snapshots persist atomically to OS user data storage (`%LOCALAPPDATA%\agentpacer\state.json` on Windows, `~/.local/share/agentpacer/state.json` on Linux, `~/Library/Application Support/agentpacer/state.json` on macOS).
- **Security & Privacy First:** Binds strictly to `127.0.0.1:47821`, validates `Host` headers, closes CORS by default, and strips emails, account IDs, workspace paths, and transcripts at ingestion time.

## Repository Layout

```text
agentpacer/
├── .github/workflows/ci.yml   # Rust fmt/clippy/test + gitleaks + PII/path hygiene scan
├── crates/
│   ├── agentpacer-core/       # Normalized v1 schema, timing, store, refresh, provider adapters
│   ├── agentpacer-server/     # Loopback axum HTTP/SSE server and file watchers
│   ├── agentpacer-cli/        # Pure-Rust CLI entrypoint (`agentpacer`)
│   └── agentpacer-tray/       # Standalone tray-launched desktop app (`agentpacer-tray`)
├── docs/SPEC.md               # Technical specification (v0.2)
├── scripts/check-hygiene.py   # Secret, PII, and local-path hygiene scanner
├── tests/fixtures/            # Synthetic anonymized test fixtures only
└── ui/                        # Minimal desktop UI assets (`index.html`, `styles.css`, `app.js`)
```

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

# Non-destructively preview or install statusLine hooks
cargo run -p agentpacer-cli -- setup claude --dry-run
cargo run -p agentpacer-cli -- setup agy --dry-run

# Launch the standalone tray-launched desktop app + embedded loopback server
cargo run -p agentpacer-tray

# Or run the headless loopback HTTP/SSE server only
cargo run -p agentpacer-cli -- serve --no-tray
```

### CLI Commands

| Command | Purpose |
| :--- | :--- |
| `agentpacer status [--json] [--provider <id>] [--refresh]` | Show normalized usage, remaining time until reset, and freshness |
| `agentpacer ingest <claude\|agy>` | Read `statusLine` JSON from `stdin` and update `state.json` atomically |
| `agentpacer refresh [--provider <id>] [--force] [--json]` | Run zero-token active refresh via official CLI adapters |
| `agentpacer serve [--port 47821] [--no-tray]` | Launch the tray app or headless loopback HTTP/SSE server |
| `agentpacer setup <claude\|agy\|codex\|autostart> [--dry-run] [--uninstall]` | Non-destructively configure hooks or login autostart |
| `agentpacer doctor [--json]` | Emit redacted diagnostics for CLI availability, hook wiring, and service health |

## Local `/v1` Loopback API (`http://127.0.0.1:47821`)

| Endpoint | Method | Behavior |
| :--- | :--- | :--- |
| `/v1/health` | `GET` | Service version, uptime, and enabled providers |
| `/v1/usage` | `GET` | Default-live usage report (single-flight + `30s` cooldown; `?provider=claude\|codex\|agy` optional). Pass `?cached=true` for an instant (`< 5 ms`) read-only snapshot |
| `/v1/refresh` | `POST` | Explicit refresh trigger (`{"providers": [...]}` and `?force=true` optional; returns `429` with `retry_after_seconds` inside the `10s` hard floor) |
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
- Security & privacy policy: [SECURITY.md](SECURITY.md)

## Copyright & Licensing

All Rights Reserved. This repository is source-visible for portfolio review only; no open-source license is granted for redistribution or derivative use.

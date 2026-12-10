# Security Policy

## Security & Privacy Architecture

`AgentPacer` (`agentpacer`) is designed around strict zero-credential and data-minimization principles:

- **Zero Credential Access:** `agentpacer` never reads, stores, logs, or transmits API keys, OAuth access/refresh tokens, browser cookies, OS keychain entries, or vendor auth files (`~/.claude/.credentials.json`, `~/.codex/auth.json`, or `ANTHROPIC_API_KEY` / `OPENAI_API_KEY`).
- **Official CLI Delegation:** All active refreshes delegate authentication entirely to the user's already-authenticated official vendor CLI (`claude`, `codex`, `agy`) running as a local child process.
- **Loopback-Only Binding:** `agentpacer serve` binds strictly to `127.0.0.1:<port>` (default `47821`), validates the HTTP `Host` header (`127.0.0.1:<port>` or `localhost:<port>`) to mitigate DNS rebinding, and keeps CORS closed by default (opt-in `allowed_origins` only).
- **Strict Data Minimization:** `state.json` and `/v1` API responses retain only provider ID, window metadata, usage percentages, reset timestamps/countdowns, `observed_at`, `source`, and non-sensitive status/error strings. Emails, account IDs, credit balances, workspace paths, prompts, and transcripts are stripped at ingestion/parse time.

## Reporting a Vulnerability

Please **do not** open a public GitHub issue for suspected security vulnerabilities, credential leaks, or PII exposure.

Instead, report vulnerabilities privately through **GitHub Security Advisories** (Private Vulnerability Reporting) on this repository's **Security** tab. Include:

- A clear description of the issue and affected component (`agentpacer-core`, `agentpacer-server`, `agentpacer-cli`, or `agentpacer-tray`)
- Minimal reproduction steps using synthetic/redacted inputs
- Your OS and `agentpacer --version` (redacted via `agentpacer doctor`)

We aim to acknowledge reports promptly and publish a fix before public disclosure.

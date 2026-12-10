#!/usr/bin/env python3
"""Repository hygiene scanner for AgentPacer.

Checks all git-tracked files for forbidden filenames, absolute local home paths,
non-placeholder email addresses, and known secret/token prefixes.
"""

from __future__ import annotations

import fnmatch
import pathlib
import re
import subprocess
import sys

ALLOWED_EMAIL_DOMAINS = {
    "example.com",
    "example.org",
    "example.net",
    "users.noreply.github.com",
}

FORBIDDEN_BASENAMES = {
    "AGENTS.md",
    ".mcp.json",
    "state.json",
    "state.lock",
    "auth.json",
    "LICENSE",
}

FORBIDDEN_GLOBS = (
    ".env",
    ".env.*",
    "*.credentials.json",
    "LICENSE.*",
)

HOME_PATH_PATTERNS = (
    ("windows_home_path", re.compile(r"[A-Za-z]:" + r"[\\/]Us" + r"ers[\\/](?!<user>)")),
    ("macos_home_path", re.compile(r"(?<![A-Za-z0-9_])" + "/Us" + "ers/" + r"(?!<user>)")),
    ("linux_home_path", re.compile(r"(?<![A-Za-z0-9_])" + "/ho" + "me/" + r"(?!<user>)")),
)

EMAIL_RE = re.compile(r"\b[A-Za-z0-9._%+-]+@([A-Za-z0-9.-]+\.[A-Za-z]{2,})\b")

SECRET_PREFIXES = (
    "sk-" + "ant-",
    "sk-" + "proj-",
    "sk-" + "live-",
    "AIza" + "Sy",
    "ghp" + "_",
    "gho" + "_",
    "github_pat" + "_",
    "xoxb" + "-",
    "xoxp" + "-",
    "eyJhbGci" + "Oi",
)


def git_tracked_files() -> list[pathlib.Path]:
    raw = subprocess.check_output(["git", "ls-files", "-z"])
    return [
        pathlib.Path(entry.decode("utf-8", errors="replace"))
        for entry in raw.split(b"\x00")
        if entry
    ]


def is_forbidden_path(rel_path: pathlib.Path) -> str | None:
    posix = rel_path.as_posix()
    name = rel_path.name

    if name in FORBIDDEN_BASENAMES:
        return f"forbidden filename: {posix}"
    for pattern in FORBIDDEN_GLOBS:
        if fnmatch.fnmatch(name, pattern):
            return f"forbidden filename pattern ({pattern}): {posix}"
    if name.endswith(".jsonl") and not posix.startswith("tests/fixtures/"):
        return f"raw .jsonl outside tests/fixtures/: {posix}"
    return None


def scan_file(rel_path: pathlib.Path) -> list[str]:
    issues: list[str] = []
    if not rel_path.is_file():
        return issues

    raw = rel_path.read_bytes()
    if b"\x00" in raw:
        return issues  # Skip binary files

    text = raw.decode("utf-8", errors="replace")
    posix = rel_path.as_posix()

    for lineno, line in enumerate(text.splitlines(), start=1):
        for label, regex in HOME_PATH_PATTERNS:
            if regex.search(line):
                issues.append(f"{posix}:{lineno}: {label} detected")

        for match in EMAIL_RE.finditer(line):
            domain = match.group(1).lower()
            if domain not in ALLOWED_EMAIL_DOMAINS:
                issues.append(f"{posix}:{lineno}: non-placeholder email domain '{domain}'")

        for prefix in SECRET_PREFIXES:
            if prefix in line:
                issues.append(f"{posix}:{lineno}: secret prefix '{prefix}' detected")

    return issues


def main() -> int:
    files = git_tracked_files()
    violations: list[str] = []

    for rel_path in files:
        path_issue = is_forbidden_path(rel_path)
        if path_issue:
            violations.append(path_issue)
        violations.extend(scan_file(rel_path))

    if violations:
        print("Hygiene check FAILED:", file=sys.stderr)
        for item in violations:
            print(f"  - {item}", file=sys.stderr)
        return 1

    print(f"Hygiene check PASSED ({len(files)} tracked files scanned).")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

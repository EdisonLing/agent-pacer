#!/usr/bin/env python3
"""Generate THIRD_PARTY_NOTICES.txt from Cargo.lock via `cargo metadata --locked`."""

from __future__ import annotations

import argparse
import json
import pathlib
import subprocess
import sys


def collect_third_party_packages(
    repo_root: pathlib.Path, filter_platform: str | None = None
) -> list[dict[str, str]]:
    cmd = ["cargo", "metadata", "--format-version", "1", "--locked"]
    if filter_platform:
        cmd.extend(["--filter-platform", filter_platform])
    raw = subprocess.check_output(
        cmd,
        cwd=repo_root,
        text=True,
        encoding="utf-8",
    )
    metadata = json.loads(raw)
    workspace_members = set(metadata.get("workspace_members", []))

    seen: set[tuple[str, str]] = set()
    packages: list[dict[str, str]] = []
    for pkg in metadata.get("packages", []):
        pkg_id = pkg.get("id", "")
        if pkg_id in workspace_members:
            continue

        name = str(pkg.get("name", "")).strip()
        version = str(pkg.get("version", "")).strip()
        if not name or not version:
            continue

        key = (name, version)
        if key in seen:
            continue
        seen.add(key)

        license_str = str(pkg.get("license") or "").strip() or "See repository"
        repo_url = str(pkg.get("repository") or "").strip()
        packages.append(
            {
                "name": name,
                "version": version,
                "license": license_str,
                "repository": repo_url,
            }
        )

    packages.sort(key=lambda item: (item["name"].lower(), item["version"]))
    return packages


def format_notices(packages: list[dict[str, str]]) -> str:
    lines = [
        "AgentPacer - Third-Party Software Notices",
        "=========================================",
        "",
        "AgentPacer itself is Copyright (c) AgentPacer Contributors (All Rights Reserved;",
        "no open-source license is granted for AgentPacer source code or binaries).",
        "",
        "Compiled AgentPacer binaries statically link or bundle the following third-party",
        "open-source crates under their respective license terms:",
        "",
    ]

    for pkg in packages:
        entry = f"- {pkg['name']} {pkg['version']} - License: {pkg['license']}"
        if pkg["repository"]:
            entry = f"{entry} ({pkg['repository']})"
        lines.append(entry)

    lines.append("")
    return "\n".join(lines)


def main() -> int:
    parser = argparse.ArgumentParser(
        description="Generate THIRD_PARTY_NOTICES.txt from locked Cargo metadata."
    )
    parser.add_argument(
        "--output",
        type=pathlib.Path,
        default=pathlib.Path("THIRD_PARTY_NOTICES.txt"),
        help="Destination path for the generated notices file.",
    )
    parser.add_argument(
        "--filter-platform",
        default=None,
        help="Optional Rust target triple passed to `cargo metadata --filter-platform`.",
    )
    args = parser.parse_args()

    repo_root = pathlib.Path(__file__).resolve().parent.parent
    packages = collect_third_party_packages(repo_root, args.filter_platform)
    if not packages:
        print("Error: no third-party dependencies returned by cargo metadata.", file=sys.stderr)
        return 1

    output_path = args.output
    if not output_path.is_absolute():
        output_path = pathlib.Path.cwd() / output_path
    output_path.parent.mkdir(parents=True, exist_ok=True)
    output_path.write_text(format_notices(packages), encoding="utf-8", newline="\n")
    print(f"Wrote {len(packages)} third-party notices to {output_path.name}.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())

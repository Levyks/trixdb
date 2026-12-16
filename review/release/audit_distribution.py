#!/usr/bin/env python3
"""Distribution audit for package metadata, licenses, credentials and paths.

Checks workspace package metadata and resolved dependency licenses through the
locked Cargo graph, then scans tracked distribution files (`crates/`, `vendor/`,
`.github/`, root manifests and README) for absolute machine-local paths and
high-confidence credential material. Non-distribution review transcripts are
outside this scope.

Usage: python -B review/release/audit_distribution.py
"""

import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent
CHECK = ROOT / "review" / "roadmap" / "check.py"
ROOT_FILES = {
    "Cargo.toml", "Cargo.lock", "README.md", "ROADMAP.md", "COMPATIBILITY.md", "AGENTS.md",
}
SCOPE_DIRS = {"crates", "vendor", ".github", "patches"}

LOCAL_PATH = re.compile(
    r"(?:[A-Za-z]:[\\/]+Users[\\/]+|/(?:home|Users)/[A-Za-z0-9_.-]+/)"
)
CREDENTIALS = re.compile(
    r"-----BEGIN [A-Z ]*PRIVATE KEY-----\r?\n[A-Za-z0-9+/=]{16,}"
    r"|AKIA[0-9A-Z]{16}"
    r"|ghp_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}"
    r"|xox[baprs]-[A-Za-z0-9-]{10,}|sk-[A-Za-z0-9]{20,}"
    r"|https?://[^/\s:@]+:[^/\s@]+@"
)
COPYLEFT = re.compile(r"(?<![A-Za-z])(?:A?GPL|LGPL|SSPL|BUSL)(?![A-Za-z])")


def has_permissive_alternative(expr):
    """True when at least one OR alternative avoids a copyleft license."""
    for alternative in re.split(r"\s+OR\s+", expr.strip("()")):
        if not COPYLEFT.search(alternative):
            return True
    return False


def run(cmd, cwd=ROOT, check=True):
    proc = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True, encoding="utf-8")
    if check and proc.returncode != 0:
        print(proc.stderr[-3000:], file=sys.stderr)
        raise SystemExit(f"FAILED: {' '.join(cmd)}")
    return proc


def cargo_metadata():
    proc = run([
        sys.executable, "-B", str(CHECK), "root", "900",
        "metadata", "--locked", "--format-version", "1",
    ])
    return json.loads(proc.stdout)


def distribution_files():
    proc = run(["git", "ls-files", "-z"])
    paths = [p for p in proc.stdout.split("\0") if p]
    result = []
    for path in paths:
        parts = Path(path).parts
        if path in ROOT_FILES or (parts and parts[0] in SCOPE_DIRS):
            result.append(path)
    return result


def main():
    issues = []

    metadata = cargo_metadata()
    members = set(metadata["workspace_members"])
    packages = metadata["packages"]
    workspace_packages = [p for p in packages if p["id"] in members]

    for pkg in workspace_packages:
        name = pkg["name"]
        if pkg.get("license") != "Apache-2.0":
            issues.append(f"{name}: license is {pkg.get('license')!r}, expected 'Apache-2.0'")
        if not pkg.get("repository"):
            issues.append(f"{name}: missing repository metadata")
        if not pkg.get("description"):
            issues.append(f"{name}: missing description metadata")

    licenses = set()
    for pkg in packages:
        license_expr = pkg.get("license") or pkg.get("license_file")
        if not license_expr:
            issues.append(f"{pkg['name']} {pkg['version']}: missing license metadata")
            continue
        licenses.add(license_expr)
        if not has_permissive_alternative(license_expr):
            issues.append(f"{pkg['name']} {pkg['version']}: disallowed copyleft license {license_expr!r}")

    files = distribution_files()
    local_hits = []
    credential_hits = []
    for path in files:
        raw = (ROOT / path).read_bytes()
        if b"\0" in raw:
            continue
        try:
            text = raw.decode("utf-8")
        except UnicodeDecodeError:
            continue
        for number, line in enumerate(text.splitlines(), 1):
            if LOCAL_PATH.search(line):
                local_hits.append(f"{path}:{number}")
            if CREDENTIALS.search(line):
                credential_hits.append(f"{path}:{number}")

    if local_hits:
        issues.append("machine-local paths in distribution files: " + ", ".join(local_hits[:20]))
    if credential_hits:
        issues.append("credential patterns in distribution files: " + ", ".join(credential_hits[:20]))

    print(f"workspace packages: {len(workspace_packages)}")
    print(f"resolved packages with licenses: {len(packages)} ({len(licenses)} distinct expressions)")
    print(f"distribution files scanned: {len(files)}")
    if issues:
        for issue in issues:
            print(f"AUDIT FAIL: {issue}", file=sys.stderr)
        raise SystemExit(1)
    print("distribution audit passed")


if __name__ == "__main__":
    main()

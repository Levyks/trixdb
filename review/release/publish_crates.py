"""Publish the TrixDB and Oracle wire 0.1.6 dependency closure through the repository Cargo queue.

Dry-run is the default. Publishing requires --publish and one token on stdin.
Run only from the prepared, clean release worktrees. No token is saved.
"""
import argparse
import datetime
import email.utils
import json
import getpass
import os
from pathlib import Path
import re
import subprocess
import sys
import time
import tomllib
import urllib.error
import urllib.request

ROOT = Path(__file__).resolve().parents[2]
VERSION = "0.1.6"
ORDER = (
    "tnswire", "trixdb-core", "trixdb-ir", "trixdb-storage",
    "trixdb-catalog", "trixdb-rowstore", "trixdb-planner", "trixdb-executor",
    "trixdb-compiler-port", "trixdb-frontend-support", "trixdb-engine",
    "trixdb-dialect-oracle", "trixdb-dialect-mysql", "trixdb-sql",
    "trixdb-server-tns", "trixdb-server-mysql", "trixdb",
)
MANIFESTS = {name: ROOT / "crates" / name / "Cargo.toml" for name in ORDER}
MANIFESTS["tnswire"] = ROOT.parent / "tnswire" / "Cargo.toml"
QUEUE = ROOT / "review/roadmap/check.py"


def index_path(name):
    name = name.lower()
    if len(name) == 1:
        return "1/" + name
    if len(name) == 2:
        return "2/" + name
    if len(name) == 3:
        return "3/" + name[0] + "/" + name
    return name[:2] + "/" + name[2:4] + "/" + name


def indexed(name):
    request = urllib.request.Request(
        "https://index.crates.io/" + index_path(name),
        headers={"User-Agent": "TrixDB-release-check/0.1"},
    )
    try:
        with urllib.request.urlopen(request, timeout=30) as response:
            return any(json.loads(line)["vers"] == VERSION for line in response if line.strip())
    except urllib.error.HTTPError as error:
        if error.code == 404:
            return False
        raise


def wait_for_index(name):
    for _ in range(60):
        if indexed(name):
            return
        time.sleep(10)
    raise SystemExit(f"{name} {VERSION} not yet visible in the registry index; resume later")


def require_clean(manifest):
    result = subprocess.run(
        ["git", "-C", str(manifest.parent), "status", "--porcelain"],
        capture_output=True, text=True, check=True,
    )
    if result.stdout.strip():
        raise SystemExit(f"Release worktree is not clean: {manifest.parent}")


def retry_delay(output):
    seconds = re.search(r"retry.after[\s:=]+(\d+)", output, re.I)
    if seconds:
        return max(60, int(seconds.group(1)))
    date = re.search(r"try again after ([^\r\n]+)", output, re.I)
    if date:
        try:
            at = email.utils.parsedate_to_datetime(date.group(1).strip())
            return max(60, int((at - datetime.datetime.now(datetime.timezone.utc)).total_seconds()) + 5)
        except (ValueError, TypeError):
            pass
    return 600


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--publish", action="store_true", help="upload permanently to crates.io")
    parser.add_argument("crates", nargs="*", help="ordered package names; default is the full closure")
    args = parser.parse_args()
    names = args.crates or list(ORDER)
    if len(set(names)) != len(names) or any(name not in MANIFESTS for name in names):
        parser.error("unknown or duplicate package name")
    if names != sorted(names, key=ORDER.index):
        parser.error("packages must be in dependency order")

    for name in names:
        manifest = MANIFESTS[name]
        if not manifest.is_file():
            raise SystemExit(f"Missing manifest: {manifest}")
        package = tomllib.loads(manifest.read_text(encoding="utf-8"))["package"]
        version = package.get("version")
        if isinstance(version, dict) and version.get("workspace"):
            version = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["workspace"]["package"]["version"]
        if package["name"] != name or version != VERSION or package.get("publish") is False:
            raise SystemExit(f"Unexpected release manifest: {manifest}")

    token = None
    if args.publish:
        if sys.stdin.isatty():
            token = getpass.getpass("crates.io token: ").strip()
        else:
            token = sys.stdin.readline().strip()
        if not token:
            raise SystemExit("A crates.io token on stdin is required")
        for name in names:
            require_clean(MANIFESTS[name])

    for name in names:
        manifest = MANIFESTS[name]
        if not manifest.is_file():
            raise SystemExit(f"Missing manifest: {manifest}")
        if args.publish and indexed(name):
            print(f"{name} {VERSION} already indexed; skipping", flush=True)
            continue
        queue_scope = "wire" if name == "tnswire" else "root"
        command = [
            sys.executable, "-B", str(QUEUE), queue_scope, "1800", "publish",
            "--manifest-path", str(manifest), "--locked", "--registry", "crates-io",
        ]
        if not args.publish:
            command.append("--dry-run")
        env = os.environ.copy()
        env["TRIXDB_CARGO_QUEUE"] = "1"
        env.pop("CARGO_REGISTRY_TOKEN", None)
        env.pop("CARGO_REGISTRIES_CRATES_IO_TOKEN", None)
        if token is not None:
            env["CARGO_REGISTRY_TOKEN"] = token
        for attempt in range(4):
            print(f"{'Publishing' if args.publish else 'Checking'} {name} {VERSION}", flush=True)
            result = subprocess.run(command, cwd=ROOT, env=env, capture_output=True,
                                    text=True, errors="replace")
            output = result.stdout + result.stderr
            if token:
                output = output.replace(token, "[REDACTED]")
            if result.returncode == 0:
                print(output[-3000:], flush=True)
                break
            if args.publish and attempt < 3 and re.search(r"429|too many requests|rate.limit", output, re.I):
                delay = retry_delay(output)
                print(f"Registry rate limit; waiting {delay}s", flush=True)
                time.sleep(delay)
                if indexed(name):
                    break
                continue
            print(output[-5000:], file=sys.stderr, flush=True)
            raise SystemExit(result.returncode)
        if args.publish:
            wait_for_index(name)


if __name__ == "__main__":
    main()

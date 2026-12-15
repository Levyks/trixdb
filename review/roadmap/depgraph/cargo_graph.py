"""Collect the resolved Cargo dependency graph through the repository watchdog.

Every cargo call goes through ``review/roadmap/check.py`` (never cargo directly),
so the same code path serves the real tree and the offline fixture workspaces.
"""
from __future__ import annotations

import json
import re
import subprocess
import sys
from pathlib import Path

REPO = Path(__file__).resolve().parents[3]
CHECK = REPO / "review" / "roadmap" / "check.py"

# name -> cargo flags.  Feature names come from crates/trixdb/Cargo.toml.
DEFAULT_CONFIGS: dict[str, list[str]] = {
    "default": ["-p", "trixdb", "--target", "all"],
    "minimal": ["-p", "trixdb", "--no-default-features", "--target", "all"],
    "redb": ["-p", "trixdb", "--no-default-features", "--features", "redb", "--target", "all"],
    "tns": ["-p", "trixdb", "--features", "tns", "--target", "all"],
    "tns-smol": ["-p", "trixdb", "--features", "tns-smol", "--target", "all"],
    "mysql": ["-p", "trixdb", "--features", "mysql", "--target", "all"],
    "all-features": ["-p", "trixdb", "--all-features", "--target", "all"],
    "wasm32": ["-p", "trixdb", "--no-default-features", "--target", "wasm32-unknown-unknown"],
    # every workspace member with every feature: the union used for package-edge rules
    "workspace": ["--workspace", "--all-features", "--target", "all"],
}
# metadata variants (workspace-wide feature unification; used for build/dev edges + inventory)
DEFAULT_METADATA: dict[str, list[str]] = {
    "default": [],
    "all-features": ["--all-features"],
}


class CargoError(RuntimeError):
    pass


class Runner:
    """Runs cargo subcommands through check.py and returns stdout."""

    def __init__(self, check: Path = CHECK, seconds: int = 900, extra: list[str] | None = None,
                 manifest: Path | None = None, locked: bool = True):
        self.check, self.seconds = check, seconds
        self.extra = list(extra or [])
        self.manifest = manifest
        self.locked = locked

    def cargo(self, *args: str) -> str:
        cmd = [sys.executable, "-B", str(self.check), "root", str(self.seconds), *args]
        if self.manifest is not None:
            cmd += ["--manifest-path", str(self.manifest)]
        if self.locked:
            cmd.append("--locked")
        cmd += self.extra
        proc = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                              encoding="utf-8", errors="replace")
        if proc.returncode != 0:
            raise CargoError(f"{' '.join(cmd[4:])} -> exit {proc.returncode}\n{proc.stderr[-2000:]}")
        return proc.stdout


_TREE = re.compile(r"^(\d+)(\S+) v(\S+)(.*)$")


def parse_tree(text: str) -> tuple[set[str], set[tuple[str, str]]]:
    """Parse `cargo tree --prefix depth -f '{p}'` into node ids ('name@ver') and edges."""
    nodes: set[str] = set()
    edges: set[tuple[str, str]] = set()
    stack: list[str] = []
    for line in text.splitlines():
        m = _TREE.match(line.strip())
        if not m:
            continue
        depth, name, ver, _rest = int(m.group(1)), m.group(2), m.group(3), m.group(4)
        node = f"{name}@{ver}"
        nodes.add(node)
        del stack[depth:]
        if depth and stack:
            edges.add((stack[depth - 1], node))
        stack.append(node)
    return nodes, edges


def collect_tree(runner: Runner, flags: list[str], kind: str = "normal") -> dict:
    out = runner.cargo("tree", "-e", kind, "--prefix", "depth", "-f", "{p}", *flags)
    nodes, edges = parse_tree(out)
    return {"nodes": sorted(nodes), "edges": sorted([a, b] for a, b in edges)}


def _pkg_key(p: dict) -> str:
    return f"{p['name']}@{p['version']}"


def collect_metadata(runner: Runner, flags: list[str], root: Path) -> dict:
    raw = json.loads(runner.cargo("metadata", "--format-version", "1", *flags))
    by_id = {p["id"]: p for p in raw["packages"]}
    members = set(raw["workspace_members"])

    def rel(path: str) -> str:
        try:
            return Path(path).resolve().relative_to(root.resolve()).as_posix()
        except ValueError:
            return "<outside>"

    packages = {}
    for pid, p in by_id.items():
        info = {
            "name": p["name"],
            "version": p["version"],
            "workspace": pid in members,
            "links": p.get("links"),
            "source": "registry" if (p.get("source") or "").startswith("registry") else (
                "git" if (p.get("source") or "").startswith("git") else "path"),
        }
        if pid in members:
            info["features"] = {k: sorted(v) for k, v in sorted(p.get("features", {}).items())}
            info["manifest"] = rel(p["manifest_path"])
            info["declared"] = sorted(
                (
                    {
                        "name": d["name"],
                        "kind": d.get("kind") or "normal",
                        "optional": d["optional"],
                        "target": d.get("target"),
                        "default_features": d["uses_default_features"],
                        "features": sorted(d["features"]),
                        "path": d.get("path") is not None,
                    }
                    for d in p["dependencies"]
                ),
                key=lambda d: (d["name"], d["kind"], d["target"] or ""),
            )
        packages[_pkg_key(p)] = info
    edges: dict[str, set[tuple[str, str]]] = {"normal": set(), "build": set(), "dev": set()}
    for node in raw["resolve"]["nodes"]:
        a = _pkg_key(by_id[node["id"]])
        for dep in node["deps"]:
            b = _pkg_key(by_id[dep["pkg"]])
            for dk in dep["dep_kinds"] or [{"kind": None}]:
                edges[dk["kind"] or "normal"].add((a, b))
    return {
        "packages": {k: packages[k] for k in sorted(packages)},
        "edges": {k: sorted([a, b] for a, b in v) for k, v in edges.items()},
    }


def collect(runner: Runner, root: Path = REPO, configs: dict[str, list[str]] | None = None,
            metadata: dict[str, list[str]] | None = None) -> dict:
    configs = DEFAULT_CONFIGS if configs is None else configs
    metadata = DEFAULT_METADATA if metadata is None else metadata
    doc = {"schema": 1, "configs": {}, "metadata": {}}
    for name in sorted(metadata):
        doc["metadata"][name] = collect_metadata(runner, metadata[name], root)
    for name in sorted(configs):
        doc["configs"][name] = {"flags": configs[name], "normal": collect_tree(runner, configs[name])}
    return doc


def dumps(doc: dict) -> str:
    return json.dumps(doc, indent=1, sort_keys=True) + "\n"

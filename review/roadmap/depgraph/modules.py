"""INTERIM module-boundary check for the monolithic trixdb-sql crate.

The Cargo package graph (cargo_graph/enforce) is the final authority.  This
check maps each module to the component that will own it and applies the same
allowed-edge table, so that boundaries are enforced before packages exist.
"""
from __future__ import annotations

from pathlib import Path

from . import rustscan

LABEL = "INTERIM module-boundary check (the Cargo package graph is the final authority)"


def unit_of(module: str, units: dict[str, str]) -> str | None:
    """Longest mapped prefix of a dotted module path ('a::b::c')."""
    if module == "":
        return "<root>"
    parts = module.split("::")
    for n in range(len(parts), 0, -1):
        cand = "::".join(parts[:n])
        if cand in units:
            return cand
    return None


def allowed(rules: dict, a: str, b: str) -> bool:
    if a == b:
        return True
    allow = rules["components"][a]["allow"]
    return "*" in allow or b in allow


def analyze(src_root: Path, mcfg: dict, rules: dict, rel_to: Path | None = None) -> dict:
    """Return {'violations': [...], 'unmapped': [...], 'edges': {...}, 'stats': {...}}."""
    units: dict[str, str] = mcfg["units"]
    watch = set(mcfg.get("watch_external", []))
    patterns = {k: v for k, v in mcfg.get("patterns", {}).items()}
    scan = rustscan.scan_crate(src_root, rel_to=rel_to or src_root, watch=watch, patterns=patterns)
    ignore = set(mcfg.get("ignore_units", ["<root>"]))
    unmapped = sorted(m for m in scan.modules if unit_of(m, units) is None)

    edges: dict[tuple[str, str], list[str]] = {}
    for ref in scan.refs:
        a = unit_of(ref.module, units)
        tmod = rustscan.resolve(scan, ref.path)
        if a is None or tmod is None:
            continue
        b = unit_of(tmod, units)
        if b is None or a == b or a in ignore or b in ignore:
            continue
        edges.setdefault((a, b), []).append(f"{ref.file}:{ref.line}")

    violations = []
    for (a, b), sites in sorted(edges.items()):
        ca, cb = units[a], units[b]
        if allowed(rules, ca, cb):
            continue
        violations.append(
            {
                "category": "module-edge",
                "from": a,
                "to": b,
                "from_component": ca,
                "to_component": cb,
                "sites": len(sites),
                "files": sorted({x.rsplit(":", 1)[0] for x in sites}),
                "example": sorted(sites)[0],
            }
        )

    ext = mcfg.get("external_forbidden_below_compiler", {})
    lower = set(rules["lower_components"])
    bad_crates = set(ext.get("crates", []))
    bad_paths = ["::".join(p.split("::")) for p in ext.get("paths", [])]
    seen: dict[tuple[str, str], list[str]] = {}
    for ref in list(scan.ext_refs) + list(scan.pattern_refs):
        u = unit_of(ref.module, units)
        if u is None or u in ignore or units[u] not in lower:
            continue
        joined = "::".join(ref.path)
        hit = None
        for p in bad_paths:
            if joined == p or joined.startswith(p + "::"):
                hit = p
        if hit is None and ref.path[0] in bad_crates:
            hit = ref.path[0]
        if hit is not None:
            seen.setdefault((u, hit), []).append(f"{ref.file}:{ref.line}")
    for (u, target), sites in sorted(seen.items()):
        violations.append(
            {
                "category": "module-external",
                "from": u,
                "to": target,
                "from_component": units[u],
                "to_component": "external",
                "sites": len(sites),
                "files": sorted({x.rsplit(":", 1)[0] for x in sites}),
                "example": sorted(sites)[0],
            }
        )

    gap_seen: dict[tuple[str, str], int] = {}
    for kind, file, _line in scan.gaps:
        gap_seen[(kind, file)] = gap_seen.get((kind, file), 0) + 1
    for (kind, file), n in sorted(gap_seen.items()):
        violations.append({"category": "scan-gap", "from": kind, "to": file, "from_component": "-",
                           "to_component": "-", "sites": n, "files": [file], "example": file})

    pub_mods = sorted(m for m, _ in scan.pub_mods)
    return {
        "label": LABEL,
        "violations": violations,
        "unmapped": unmapped,
        "unit_edges": sorted(f"{a} -> {b}" for a, b in edges),
        "stats": {"modules": len(scan.modules), "references": len(scan.refs),
                  "external_references": len(scan.ext_refs), "units": len(units)},
        "public_modules": pub_mods,
        "limits": rustscan.LIMITS,
    }


def facade_reexports(src_root: Path, rel_to: Path | None = None) -> list[dict]:
    scan = rustscan.scan_crate(src_root, rel_to=rel_to or src_root)
    out = []
    for mod, file, path, line in scan.pub_use:
        if path and path[0] == "crate":
            continue  # facade-internal
        out.append({"path": "::".join(path), "file": file, "line": line})
    return sorted(out, key=lambda d: (d["path"], d["file"], d["line"]))

def frontend_violations(repo: Path, rules: dict) -> list[dict]:
    """Enforce the same component edges for dialects compiled inside trixdb-sql."""
    config = rules["frontend_modules"]
    src = repo / config["src"]
    if not (src / "lib.rs").exists():
        return []
    units = config["units"]
    external = {pkg.replace("-", "_"): name
                for name, component in rules["components"].items()
                for pkg in component["packages"]}
    scan = rustscan.scan_crate(src, rel_to=repo, watch=set(external))
    violations = []
    for ref in scan.refs + scan.ext_refs:
        source = unit_of(ref.module, units)
        if source not in units:
            continue
        target = external.get(ref.path[0])
        if target is None:
            resolved = rustscan.resolve(scan, ref.path)
            if resolved is None:
                continue
            target = units.get(unit_of(resolved, units), "sql-frontend")
        if not allowed(rules, units[source], target):
            violations.append({"category": "module-edge", "from": source, "to": target,
                               "from_component": units[source], "to_component": target,
                               "sites": 1, "files": [ref.file], "example": f"{ref.file}:{ref.line}"})
    for kind, file, line in scan.gaps:
        violations.append({"category": "scan-gap", "from": kind, "to": file,
                           "from_component": "-", "to_component": "-", "sites": 1,
                           "files": [file], "example": f"{file}:{line}"})
    return violations

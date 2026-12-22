"""Target architecture boundaries from ARCHITECTURE.md#dependency-direction.

The target split is stricter than the interim package/module table: the
engine must not import parser/dialect crates or an adapter, parser types may
not leak through public re-exports, listeners may not parse or classify SQL
themselves, and async runtimes may not enter the memory-only closure.

The parser/dialect/listener boundaries are staged behind
``target_boundaries.enforce`` while owner A moves the compiler port.  Runtime
ownership is always active and its violations are never waivable through the
legacy exception file.
"""
from __future__ import annotations

from collections import deque
from pathlib import Path

from . import rustscan
from .enforce import RUNTIME_OWNERSHIP, TARGET_BOUNDARY

TARGET_CATEGORY = TARGET_BOUNDARY
RUNTIME_CATEGORY = RUNTIME_OWNERSHIP


def _strip_version(node: str) -> str:
    return node.rsplit("@", 1)[0]


def _ident(name: str) -> str:
    return name.replace("-", "_")


def _violation(category: str, src: str, dst: str, detail: str) -> dict:
    return {
        "category": category,
        "from": src,
        "to": dst,
        "id": f"{category}:{src}->{dst}",
        "detail": detail,
    }


def _graph_adjacency(graph: dict) -> dict[str, set[str]]:
    adj: dict[str, set[str]] = {}
    for md in graph.get("metadata", {}).values():
        for kind in ("normal", "build"):
            for a, b in md.get("edges", {}).get(kind, []):
                adj.setdefault(_strip_version(a), set()).add(_strip_version(b))
    for cfg in graph.get("configs", {}).values():
        for a, b in cfg.get("normal", {}).get("edges", []):
            adj.setdefault(_strip_version(a), set()).add(_strip_version(b))
    return adj


def _workspace_packages(graph: dict) -> dict[str, dict]:
    out: dict[str, dict] = {}
    for md in graph.get("metadata", {}).values():
        for _key, info in md.get("packages", {}).items():
            if info.get("workspace"):
                out.setdefault(info["name"], info)
    return out


def _paths(prev: dict[str, str | None], node: str) -> list[str]:
    path: list[str] = []
    cur: str | None = node
    while cur is not None:
        path.append(cur)
        cur = prev.get(cur)
    return list(reversed(path))


def _scan_reachable(adj: dict[str, set[str]], start: str) -> dict[str, str | None]:
    prev: dict[str, str | None] = {start: None}
    queue = deque([start])
    while queue:
        cur = queue.popleft()
        for nxt in sorted(adj.get(cur, ())):
            if nxt not in prev:
                prev[nxt] = cur
                queue.append(nxt)
    return prev


def _target_rules(rules) -> dict:
    return rules.doc.get("target_boundaries", {})


def engine_violations(repo: Path, rules, graph: dict) -> list[dict]:
    """Engine must not reach parser/dialect crates or an adapter, by package
    closure or by a source import (including a hidden re-export target)."""
    tb = _target_rules(rules).get("engine", {})
    if not tb:
        return []
    forbidden_components = set(tb.get("forbidden_components", []))
    forbidden_externals = set(tb.get("forbidden_externals", []))
    parser_crates = set(rules.doc.get("target_boundaries", {}).get("parser_crates", []))
    metadata = graph.get("metadata", {})
    workspace = _workspace_packages(graph)
    rules.workspace = set(workspace)
    adj = _graph_adjacency(graph)
    out: dict[str, dict] = {}
    engine_pkgs = sorted(p for p in rules.pkg_comp if rules.pkg_comp[p] in tb.get("components", ["engine"]))
    for start in engine_pkgs:
        if start not in adj:
            continue
        prev = _scan_reachable(adj, start)
        for node in sorted(prev):
            if node == start:
                continue
            comp = rules.comp(node)
            bad = node in forbidden_externals or node in parser_crates or comp in forbidden_components
            if not bad:
                continue
            v = _violation(
                TARGET_CATEGORY,
                start,
                node,
                "engine reaches forbidden dependency via " + " -> ".join(_paths(prev, node)),
            )
            out.setdefault(v["id"], v)

    # Source-level imports catch a dialect/parser path even when a package
    # edge is hidden behind a feature or re-export.
    src_root = repo / tb.get("src", "crates/trixdb-engine/src")
    if (src_root / "lib.rs").is_file():
        forbidden_idents = {_ident(x) for x in forbidden_externals | parser_crates}
        scan = rustscan.scan_crate(src_root, rel_to=repo, watch=forbidden_idents)
        for ref in scan.ext_refs:
            if ref.path and ref.path[0] in forbidden_idents:
                v = _violation(
                    TARGET_CATEGORY,
                    f"module:{tb.get('source_package', 'trixdb-engine')}",
                    ref.path[0],
                    f"engine imports forbidden crate at {ref.file}:{ref.line}",
                )
                out.setdefault(v["id"], v)
    return sorted(out.values(), key=lambda v: v["id"])


def _public_modules(scan: rustscan.CrateScan) -> set[str]:
    pub = {m for m, _ in scan.pub_mods}
    reachable = {""}
    for m in sorted(pub):
        parts = m.split("::")
        if all("::".join(parts[: i + 1]) in pub for i in range(len(parts))):
            reachable.add(m)
    return reachable


def public_export_violations(repo: Path, rules, graph: dict) -> list[dict]:
    """Parser/dialect types must not leak through a public re-export.

    Checks direct public re-exports, local re-exports that launder a private
    module's parser/dialect import, and public modules named ``parser`` in
    components that must not expose a parser surface.
    """
    tb = _target_rules(rules).get("public_exports", {})
    if not tb:
        return []
    parser_crates = set(_target_rules(rules).get("parser_crates", []))
    parser_idents = {_ident(x) for x in parser_crates}
    forbid_parser_modules = set(tb.get("forbid_parser_module_in", []))
    forbidden_targets = {k: set(v) for k, v in tb.get("forbidden_targets", {}).items()}
    ident_to_pkg = {_ident(pkg): (pkg, comp) for pkg, comp in rules.pkg_comp.items()}
    workspace = _workspace_packages(graph)
    rules.workspace = set(workspace)
    out: dict[str, dict] = {}
    for pkg in sorted(workspace):
        comp = rules.comp(pkg)
        if comp in (None, "observer"):
            continue
        info = workspace[pkg]
        manifest = repo / info.get("manifest", f"crates/{pkg}/Cargo.toml")
        src_root = manifest.parent / "src"
        if not (src_root / "lib.rs").is_file():
            continue
        scan = rustscan.scan_crate(src_root, rel_to=repo)
        reachable = _public_modules(scan)
        tainted: dict[str, tuple[str, str]] = {}
        forbidden_comps = forbidden_targets.get(comp, set())

        def classify(path: list[str]) -> tuple[str, str] | None:
            first = path[0]
            if first in parser_idents:
                return ("parser", first.replace("_", "-"))
            target = ident_to_pkg.get(first)
            if target is not None:
                target_pkg, target_comp = target
                if target_pkg != pkg and target_comp in forbidden_comps:
                    return ("component", target_pkg)
            return None

        for mod, file, path, line in scan.pub_use:
            if not path:
                continue
            first = path[0]
            if first in ("crate", "self", "super"):
                continue
            hit = classify(path)
            if hit is None:
                continue
            label = hit[1]
            tainted.setdefault(mod, (label, "::".join(path)))
            if mod in reachable:
                v = _violation(
                    TARGET_CATEGORY,
                    f"public-export:{pkg}",
                    label,
                    f"{file}:{line} re-exports {'::'.join(path)}",
                )
                out.setdefault(v["id"], v)

        # A private module's parser import re-exported through a public local
        # `pub use crate::hidden::Thing` is still a parser leak.
        for mod, file, path, line in scan.pub_use:
            if not path or path[0] != "crate" or mod not in reachable:
                continue
            segs = path[1:]
            hit_label = None
            hit_prefix = None
            for n in range(len(segs), 0, -1):
                prefix = "::".join(segs[:n])
                if prefix in tainted:
                    hit_label, hit_prefix = tainted[prefix][0], prefix
                    break
            if hit_label is None and "parser" in segs and comp in forbid_parser_modules:
                hit_label, hit_prefix = "parser", "parser"
            if hit_label is not None:
                v = _violation(
                    TARGET_CATEGORY,
                    f"public-export:{pkg}",
                    hit_label,
                    f"{file}:{line} re-exports {'::'.join(path)} through {hit_prefix}",
                )
                out.setdefault(v["id"], v)

        if comp in forbid_parser_modules:
            for m in sorted(reachable):
                if m and "parser" in m.split("::"):
                    v = _violation(
                        TARGET_CATEGORY,
                        f"public-export:{pkg}",
                        f"module:{m}",
                        f"public module {m!r} exposes a parser surface",
                    )
                    out.setdefault(v["id"], v)
    return sorted(out.values(), key=lambda v: v["id"])


def listener_violations(repo: Path, rules, graph: dict) -> list[dict]:
    """Listeners may not parse or classify SQL or construct SQL execution
    state; they decode, invoke engine/facade APIs and encode."""
    tb = _target_rules(rules).get("listener", {})
    if not tb:
        return []
    components = set(tb.get("components", ["server"]))
    forbidden_crates = set(tb.get("forbidden_crates", []))
    forbidden_paths = list(tb.get("forbidden_paths", []))
    workspace = _workspace_packages(graph)
    rules.workspace = set(workspace)
    out: dict[str, dict] = {}
    for pkg in sorted(workspace):
        if rules.comp(pkg) not in components:
            continue
        info = workspace[pkg]
        manifest = repo / info.get("manifest", f"crates/{pkg}/Cargo.toml")
        src_root = manifest.parent / "src"
        if not (src_root / "lib.rs").is_file():
            continue
        watch = {_ident(x) for x in forbidden_crates}
        watch |= {p.split("::")[0] for p in forbidden_paths}
        forbidden_ident_crates = {_ident(x): x for x in forbidden_crates}
        scan = rustscan.scan_crate(src_root, rel_to=repo, watch=watch)
        for ref in scan.ext_refs:
            path = list(ref.path)
            if not path:
                continue
            joined = "::".join(path)
            hit = None
            if path[0] in forbidden_ident_crates:
                hit = forbidden_ident_crates[path[0]]
            else:
                for prefix in forbidden_paths:
                    if joined == prefix or joined.startswith(prefix + "::"):
                        hit = prefix
                        break
            if hit is None:
                continue
            v = _violation(
                TARGET_CATEGORY,
                f"listener:{pkg}",
                hit,
                f"{ref.file}:{ref.line} imports {joined}",
            )
            out.setdefault(v["id"], v)
    return sorted(out.values(), key=lambda v: v["id"])


def target_violations(repo: Path, rules, graph: dict | None) -> list[dict]:
    if not graph:
        return []
    out: dict[str, dict] = {}
    for fn in (engine_violations, public_export_violations, listener_violations):
        for v in fn(repo, rules, graph):
            out.setdefault(v["id"], v)
    return sorted(out.values(), key=lambda v: v["id"])


def runtime_ownership_violations(graph: dict | None, rules) -> list[dict]:
    """Runtime crates may not enter the memory-only closure, and non-server
    components may not even declare a normal/build runtime dependency (even
    optional) that a feature could enable."""
    if not graph:
        return []
    tb = _target_rules(rules).get("memory_only", {})
    if not tb:
        return []
    configs = tb.get("configs", ["default", "minimal", "redb", "wasm32"])
    forbidden_crates = set(tb.get("forbidden_crates", []))
    forbidden_components = set(tb.get("forbidden_components", []))
    out: dict[str, dict] = {}
    for cname in configs:
        cfg = graph.get("configs", {}).get(cname)
        if cfg is None:
            continue
        names = {_strip_version(n) for n in cfg.get("normal", {}).get("nodes", [])}
        for bad in sorted(names & forbidden_crates):
            v = _violation(
                RUNTIME_CATEGORY,
                cname,
                bad,
                f"runtime crate {bad} in the normal graph of memory-only config {cname}",
            )
            out.setdefault(v["id"], v)

    for md in graph.get("metadata", {}).values():
        for _key, info in md.get("packages", {}).items():
            if not info.get("workspace"):
                continue
            pkg = info["name"]
            comp = rules.comp(pkg)
            if comp is None:
                rules.workspace.add(pkg)
                comp = rules.comp(pkg)
            if comp in forbidden_components or comp == "observer":
                continue
            for dep in info.get("declared", []):
                if dep.get("kind") not in ("normal", "build"):
                    continue
                if dep["name"] in forbidden_crates:
                    v = _violation(
                        RUNTIME_CATEGORY,
                        pkg,
                        dep["name"],
                        f"{pkg} declares a {dep.get('kind')} dependency on runtime crate {dep['name']} "
                        "(can enter a memory-only feature closure)",
                    )
                    out.setdefault(v["id"], v)
    return sorted(out.values(), key=lambda v: v["id"])

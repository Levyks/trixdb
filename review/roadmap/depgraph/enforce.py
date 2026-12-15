"""Rule evaluation and the shrink-only exception ratchet."""
from __future__ import annotations

import json
from collections import deque
from pathlib import Path

CATEGORIES = [
    "package-edge",
    "external-dependency",
    "closure-forbidden",
    "config-closure",
    "c-backed-engine",
    "module-edge",
    "module-external",
    "facade-reexport",
]
CARGO_CATEGORIES = {"package-edge", "external-dependency", "closure-forbidden", "config-closure", "c-backed-engine"}
MODULE_CATEGORIES = {"module-edge", "module-external"}
FACADE_CATEGORIES = {"facade-reexport"}


def load_json(path: Path) -> dict:
    return json.loads(Path(path).read_text(encoding="utf-8"))


def vid(category: str, a: str, b: str) -> str:
    return f"{category}:{a}->{b}"


def name_of(node: str) -> str:
    return node.rsplit("@", 1)[0]


class Rules:
    def __init__(self, doc: dict):
        self.doc = doc
        self.pkg_comp: dict[str, str] = {}
        for comp, spec in doc["components"].items():
            for p in spec["packages"]:
                self.pkg_comp[p] = comp

    def comp(self, package: str) -> str | None:
        return self.pkg_comp.get(package)

    def allowed(self, a: str, b: str) -> bool:
        if a == b:
            return True
        allow = self.doc["components"][a]["allow"]
        return "*" in allow or b in allow


def _adjacency(edges) -> dict[str, set[str]]:
    adj: dict[str, set[str]] = {}
    for a, b in edges:
        adj.setdefault(a, set()).add(b)
    return adj


def package_violations(graph: dict, rules: Rules) -> list[dict]:
    r = rules.doc
    ext = r["external"]
    checked_kinds = r["dependency_kinds_checked"]
    out: dict[str, dict] = {}

    # name-level edges per origin, normal+build only
    origins: dict[str, set[tuple[str, str]]] = {}
    for cname, cfg in graph.get("configs", {}).items():
        origins[f"tree:{cname}"] = {(name_of(a), name_of(b)) for a, b in cfg["normal"]["edges"]}
    for mname, md in graph.get("metadata", {}).items():
        for kind in checked_kinds:
            origins[f"metadata:{mname}:{kind}"] = {(name_of(a), name_of(b)) for a, b in md["edges"].get(kind, [])}

    def add(v: dict, origin: str) -> None:
        cur = out.setdefault(v["id"], {**v, "origins": []})
        if origin not in cur["origins"]:
            cur["origins"].append(origin)

    for origin, edges in sorted(origins.items()):
        for a, b in sorted(edges):
            ca, cb = rules.comp(a), rules.comp(b)
            if ca is not None and cb is not None:
                if not rules.allowed(ca, cb):
                    add({"category": "package-edge", "from": a, "to": b, "id": vid("package-edge", a, b),
                         "detail": f"{ca} -> {cb} is not an allowed edge"}, origin)
            elif ca is not None:
                msg = None
                if b in ext["parser_crates"] and ca not in ext["parser_allowed_in"]:
                    msg = f"parser crate below the compiler (component {ca})"
                elif b in ext["runtime_crates"] and ca not in ext["runtime_allowed_in"]:
                    msg = f"async runtime outside servers (component {ca})"
                elif b in ext["server_crates"] and ca not in ext["server_allowed_in"]:
                    msg = f"server/wire/vendor crate outside servers (component {ca})"
                if msg:
                    add({"category": "external-dependency", "from": a, "to": b,
                         "id": vid("external-dependency", a, b), "detail": msg}, origin)

    # transitive closure from lower components over the union of normal edges
    union_adj = _adjacency(e for edges in origins.values() for e in edges)
    forbidden = set(r["forbidden_below_compiler"]["crates"])
    forbidden_comps = set(r["forbidden_below_compiler"]["components"])
    lower_pkgs = sorted(p for p, c in rules.pkg_comp.items() if c in r["lower_components"])
    for start in lower_pkgs:
        if start not in union_adj:
            continue
        prev = {start: None}
        q = deque([start])
        while q:
            cur = q.popleft()
            for nxt in sorted(union_adj.get(cur, ())):
                if nxt in prev:
                    continue
                prev[nxt] = cur
                q.append(nxt)
        for node in sorted(prev):
            if node == start:
                continue
            bad = node in forbidden or rules.comp(node) in forbidden_comps
            if not bad:
                continue
            path, p = [], node
            while p is not None:
                path.append(p)
                p = prev[p]
            add({"category": "closure-forbidden", "from": start, "to": node,
                 "id": vid("closure-forbidden", start, node),
                 "detail": "reaches via " + " -> ".join(reversed(path))}, "closure")

    # per-config closure rules
    for rname, rule in sorted(r["config_closure_rules"].items()):
        if rname == "comment":
            continue
        for cname in rule["configs"]:
            cfg = graph.get("configs", {}).get(cname)
            if cfg is None:
                continue
            names = {name_of(n) for n in cfg["normal"]["nodes"]}
            for bad in sorted(set(rule["forbid"]) & names):
                add({"category": "config-closure", "from": cname, "to": bad,
                     "id": vid("config-closure", cname, bad),
                     "detail": f"rule '{rname}': {bad} in the normal graph of config {cname}"}, f"tree:{cname}")

    # C-backed engines anywhere in a production (normal/build) graph
    cb = set(ext["c_backed_engine_crates"])
    pats = ext["c_backed_engine_patterns"]
    all_names = {n for edges in origins.values() for e in edges for n in e}
    for cfg in graph.get("configs", {}).values():
        all_names |= {name_of(n) for n in cfg["normal"]["nodes"]}
    for n in sorted(all_names):
        if n in cb or any(p in n for p in pats):
            add({"category": "c-backed-engine", "from": "production-graph", "to": n,
                 "id": vid("c-backed-engine", "production-graph", n),
                 "detail": "C-backed engines are confined to the benchmark workspace"}, "any")

    return sorted(out.values(), key=lambda v: v["id"])


def facade_violations(reexports: list[dict], rules: Rules) -> list[dict]:
    public = set(rules.doc["facade"]["public_items"])
    out = {}
    for item in reexports:
        if item["path"] in public:
            continue
        i = vid("facade-reexport", "trixdb", item["path"])
        out.setdefault(i, {"category": "facade-reexport", "from": "trixdb", "to": item["path"], "id": i,
                           "detail": f"{item['file']}:{item['line']}"})
    return sorted(out.values(), key=lambda v: v["id"])


def module_violations(report: dict) -> list[dict]:
    out = []
    for v in report["violations"]:
        out.append({**v, "id": vid(v["category"], v["from"], v["to"]),
                    "detail": f"{v['from_component']} -> {v['to_component']}; {v['sites']} site(s), e.g. {v['example']}"})
    for m in report["unmapped"]:
        out.append({"category": "module-edge", "from": m, "to": "<unmapped>", "id": vid("module-edge", m, "<unmapped>"),
                    "detail": "module has no component mapping in rules.json module_check.units"})
    return sorted(out, key=lambda v: v["id"])


# ------------------------------------------------------------------ owners


def assign_owner(v: dict, rules: Rules) -> tuple[str, str] | None:
    lo = rules.doc["legacy_owners"]
    if v["category"] == "module-external":
        for rule in lo["external_rules"]:
            if "match_path" in rule and v["to"].startswith(rule["match_path"]):
                return rule["goal"], rule["milestone"]
            if "match_crate" in rule and rule["match_crate"] == v["to"]:
                return rule["goal"], rule["milestone"]
        return None
    if v["category"] == "facade-reexport":
        return "G18", "G18 complete: facade exposes only the redesigned public API"
    fc, tc = v.get("from_component"), v.get("to_component")
    if v["category"] == "package-edge":
        fc, tc = rules.comp(v["from"]), rules.comp(v["to"])
    elif v["category"] in ("external-dependency", "closure-forbidden"):
        fc = rules.comp(v["from"])
    for rule in lo["rules"]:
        if "to_component" in rule and rule["to_component"] != tc:
            continue
        if "from_component" in rule and rule["from_component"] != fc:
            continue
        return rule["goal"], rule["milestone"]
    return None


# ------------------------------------------------------------------ ratchet


def new_exceptions_doc(violations: list[dict], rules: Rules) -> dict:
    entries = []
    for v in violations:
        owner = assign_owner(v, rules)
        if owner is None:
            raise ValueError(f"no legacy owner rule for {v['id']}")
        entries.append({"id": v["id"], "category": v["category"], "from": v["from"], "to": v["to"],
                        "owner_goal": owner[0], "removal_milestone": owner[1],
                        "reason": v.get("detail", "").split(";")[0].split(" e.g.")[0]
                        if v["category"] != "facade-reexport" else "public re-export of an internal item"})
    return _finish(entries)


def _finish(entries: list[dict]) -> dict:
    entries = sorted(entries, key=lambda e: e["id"])
    counts = {c: sum(1 for e in entries if e["category"] == c) for c in CATEGORIES}
    return {
        "schema": 1,
        "purpose": "Legacy dependency-rule exceptions (review/architecture-v2/G08.md). Exact edges only. The count may only shrink; every entry must be deleted by its removal milestone and by G42.",
        "g42_requirement": "G42 runs the graph check with no exceptions: this file must be empty then.",
        "max": counts,
        "exceptions": entries,
    }


def shrink(doc: dict, live_ids: set[str], categories: set[str]) -> dict:
    kept = [e for e in doc["exceptions"] if e["category"] not in categories or e["id"] in live_ids]
    return _finish(kept)


def evaluate(violations: list[dict], exceptions: dict | None, categories: set[str],
             baseline: dict | None = None) -> dict:
    """Pure function used by the CLI and by the tests.

    Returns {'errors': [...], 'covered': n, 'violations': n}.
    """
    errors: list[str] = []
    exceptions = exceptions or {"exceptions": [], "max": {}}
    entries = exceptions["exceptions"]
    ids = [e["id"] for e in entries]
    for dup in sorted({i for i in ids if ids.count(i) > 1}):
        errors.append(f"DUPLICATE exception {dup}")
    by_id = {e["id"]: e for e in entries}
    live = {v["id"]: v for v in violations if v["category"] in categories}

    for e in entries:
        if e["category"] not in CATEGORIES:
            errors.append(f"UNKNOWN category in exception {e['id']}")
        if not e.get("owner_goal") or not e.get("removal_milestone"):
            errors.append(f"EXCEPTION without owner_goal/removal_milestone: {e['id']}")
        elif not str(e["removal_milestone"]).startswith(str(e["owner_goal"])):
            errors.append(f"EXCEPTION milestone must start with its owner goal: {e['id']}")
        if e["id"] != f"{e['category']}:{e['from']}->{e['to']}":
            errors.append(f"EXCEPTION id does not match category/from/to: {e['id']}")
    for i, v in sorted(live.items()):
        if i not in by_id:
            errors.append(f"VIOLATION {i}: {v.get('detail', '')}")
    for e in entries:
        if e["category"] in categories and e["id"] not in live:
            errors.append(f"STALE exception (no longer violated; delete it and lower max): {e['id']}")
    for cat in CATEGORIES:
        if cat not in categories:
            continue
        n = sum(1 for e in entries if e["category"] == cat)
        mx = exceptions.get("max", {}).get(cat, 0)
        if n > mx:
            errors.append(f"EXCEPTION COUNT INCREASE in {cat}: {n} entries > recorded max {mx}")
        elif n < mx:
            errors.append(f"EXCEPTION CEILING SLACK in {cat}: max {mx} > {n} entries; lower max (shrink-exceptions)")
    if baseline is not None:
        base_ids = {e["id"] for e in baseline["exceptions"]}
        for e in entries:
            if e["category"] in categories and e["id"] not in base_ids:
                errors.append(f"EXCEPTION ADDED relative to baseline: {e['id']}")
        for cat in CATEGORIES:
            if cat in categories and exceptions.get("max", {}).get(cat, 0) > baseline.get("max", {}).get(cat, 0):
                errors.append(f"EXCEPTION COUNT INCREASE in {cat} relative to baseline: "
                              f"{exceptions['max'].get(cat, 0)} > {baseline['max'].get(cat, 0)}")
    return {"errors": errors, "violations": len(live), "covered": len([i for i in live if i in by_id])}

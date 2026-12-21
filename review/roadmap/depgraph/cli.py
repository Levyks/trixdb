"""Command line driver for the G08 dependency-graph enforcement tool."""
from __future__ import annotations

import argparse
import json
import subprocess
import sys
import tomllib
from pathlib import Path

from . import baseline as bl, boundaries, cargo_graph, enforce, modules, rustscan

REPO = cargo_graph.REPO
HERE = Path(__file__).resolve().parent
RULES = HERE / "rules.json"
EXCEPTIONS = REPO / "review" / "roadmap" / "graph-exceptions.json"


def inventory_consumers(repo: Path, rules: enforce.Rules, graph: dict | None) -> dict:
    """Who consumes each workspace package: Cargo dependents plus the bench workspace."""
    out: dict[str, dict] = {}
    names = sorted(rules.pkg_comp)
    if graph:
        md = graph["metadata"].get("all-features") or next(iter(graph["metadata"].values()), None)
        if md:
            for pkg, info in md["packages"].items():
                if not info["workspace"]:
                    continue
                for d in info.get("declared", []):
                    if d["name"] in rules.pkg_comp:
                        e = out.setdefault(d["name"], {"workspace_dependents": [], "external_manifests": []})
                        e["workspace_dependents"].append(f"{info['name']} ({d['kind']})")
    bench = repo / "bench"
    if bench.is_dir():
        for manifest in sorted(bench.rglob("Cargo.toml")):
            if "target" in manifest.relative_to(bench).parts:
                continue
            try:
                doc = tomllib.loads(manifest.read_text(encoding="utf-8"))
            except tomllib.TOMLDecodeError:
                continue
            for table in ("dependencies", "dev-dependencies", "build-dependencies"):
                for dep, spec in doc.get(table, {}).items():
                    if isinstance(spec, dict) and "path" in spec and dep in rules.pkg_comp:
                        e = out.setdefault(dep, {"workspace_dependents": [], "external_manifests": []})
                        e["external_manifests"].append(f"{manifest.relative_to(repo).as_posix()} ({table})")
    for e in out.values():
        e["workspace_dependents"] = sorted(set(e["workspace_dependents"]))
        e["external_manifests"] = sorted(set(e["external_manifests"]))
    return {n: out[n] for n in sorted(out)}


def git_show(repo: Path, ref: str, rel: str) -> dict | None:
    proc = subprocess.run(["git", "-C", str(repo), "show", f"{ref}:{rel}"], capture_output=True, text=True,
                          encoding="utf-8")
    if proc.returncode != 0:
        return None
    return json.loads(proc.stdout)


def gather(args, repo: Path, rules: enforce.Rules, graph: dict | None,
           workspace_root: Path | None = None) -> tuple[list[dict], set[str], dict]:
    workspace_root = workspace_root or repo
    violations: list[dict] = []
    cats: set[str] = set()
    extra: dict = {}
    if graph is not None:
        violations += enforce.package_violations(graph, rules)
        cats |= enforce.CARGO_CATEGORIES
        runtime = boundaries.runtime_ownership_violations(graph, rules)
        violations += runtime
        cats |= {enforce.RUNTIME_OWNERSHIP}
        extra["runtime_ownership"] = runtime
        target = boundaries.target_violations(workspace_root, rules, graph)
        enforce_target = bool(args.enforce_target_boundaries or
                              rules.doc.get("target_boundaries", {}).get("enforce", False))
        if enforce_target:
            violations += target
            cats |= {enforce.TARGET_BOUNDARY}
            extra["target_boundaries"] = {"enforced": True, "violations": target}
        else:
            extra["target_boundaries"] = {"enforced": False, "pending": target}
    if not args.no_modules:
        mcfg = rules.doc["module_check"]
        report = modules.analyze(repo / mcfg["src"], mcfg, rules.doc, rel_to=repo)
        report["violations"] += modules.frontend_violations(repo, rules.doc)
        violations += enforce.module_violations(report)
        cats |= enforce.MODULE_CATEGORIES
        extra["modules"] = {k: report[k] for k in ("label", "stats", "unit_edges", "public_modules", "unmapped", "limits")}
    if not args.no_facade:
        fdir = repo / rules.doc["facade"]["crate_dir"]
        re_ = modules.facade_reexports(fdir, rel_to=repo)
        violations += enforce.facade_violations(re_, rules)
        cats |= enforce.FACADE_CATEGORIES
        extra["facade_reexports"] = re_
    return violations, cats, extra


def load_graph(args, repo: Path) -> dict | None:
    if args.no_cargo:
        return None
    if args.graph_json:
        return json.loads(Path(args.graph_json).read_text(encoding="utf-8"))
    return cargo_graph.collect(make_runner(args), args.manifest_path.parent if args.manifest_path else repo,
                               configs=pick_configs(args))


def make_runner(args) -> cargo_graph.Runner:
    return cargo_graph.Runner(seconds=args.timeout, manifest=args.manifest_path,
                              locked=not args.offline, extra=["--offline"] if args.offline else [])


def pick_configs(args) -> dict[str, list[str]]:
    if not args.only_configs:
        return dict(cargo_graph.DEFAULT_CONFIGS)
    wanted = args.only_configs.split(",")
    unknown = [w for w in wanted if w not in cargo_graph.DEFAULT_CONFIGS]
    if unknown:
        raise SystemExit(f"unknown config(s): {unknown}")
    return {w: cargo_graph.DEFAULT_CONFIGS[w] for w in wanted}


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(prog="graph.py", description=__doc__)
    ap.add_argument("command", choices=["check", "graph", "init-exceptions", "shrink-exceptions", "modules", "selftest"])
    ap.add_argument("--repo", type=Path, default=REPO)
    ap.add_argument("--rules", type=Path, default=RULES)
    ap.add_argument("--exceptions", type=Path, default=EXCEPTIONS)
    ap.add_argument("--graph-json", help="reuse a graph document emitted by `graph`")
    ap.add_argument("--no-cargo", action="store_true", help="skip cargo metadata/tree (module and facade checks only)")
    ap.add_argument("--no-modules", action="store_true")
    ap.add_argument("--no-facade", action="store_true")
    ap.add_argument("--enforce-target-boundaries", action="store_true",
                    help="enforce the target ARCHITECTURE.md parser/dialect/listener boundaries now")
    ap.add_argument("--baseline-ref", help="git ref whose graph-exceptions.json is the ratchet baseline (e.g. origin/master)")
    ap.add_argument("--baseline-file", type=Path)
    ap.add_argument("--manifest-path", type=Path, help="collect from another workspace (fixtures); default is the repo root")
    ap.add_argument("--offline", action="store_true", help="pass --offline instead of --locked (fixtures without a lock file)")
    ap.add_argument("--only-configs", help="comma separated subset of feature configurations")
    ap.add_argument("--timeout", type=int, default=900, help="watchdog seconds per cargo call")
    ap.add_argument("--out", type=Path, help="write the JSON graph/report here")
    ap.add_argument("--epoch", type=int, default=1, help="init-exceptions: baseline epoch (>1 needs --reset-reason)")
    ap.add_argument("--reset-reason", help="init-exceptions: why the ratchet baseline is regenerated")
    ap.add_argument("--limits", action="store_true")
    args = ap.parse_args(argv)
    repo = args.repo.resolve()

    if args.command == "selftest":
        import unittest
        suite = unittest.defaultTestLoader.discover(str(HERE / "tests"), top_level_dir=str(HERE.parent))
        res = unittest.TextTestRunner(verbosity=2).run(suite)
        return 0 if res.wasSuccessful() else 1

    rules = enforce.Rules(enforce.load_json(args.rules))

    if args.command == "modules":
        mcfg = rules.doc["module_check"]
        rep = modules.analyze(repo / mcfg["src"], mcfg, rules.doc, rel_to=repo)
        print(rep["label"])
        print(json.dumps({k: rep[k] for k in ("stats", "unmapped")}, indent=1))
        for e in rep["unit_edges"]:
            print("  ", e)
        if args.limits:
            print("Limits of the module scanner:")
            for item in rep["limits"]:
                print(" -", item)
        return 0

    if args.command == "graph":
        try:
            graph = cargo_graph.collect(make_runner(args), args.manifest_path.parent if args.manifest_path else repo,
                                        configs=pick_configs(args))
        except cargo_graph.CargoError as err:
            print(f"CARGO ERROR: {err}", file=sys.stderr)
            return 2
        text = cargo_graph.dumps(graph)
        if args.out:
            args.out.write_text(text, encoding="utf-8", newline="\n")
        else:
            sys.stdout.write(text)
        return 0

    try:
        graph = load_graph(args, repo)
    except cargo_graph.CargoError as err:
        print(f"CARGO ERROR: {err}", file=sys.stderr)
        return 2
    workspace_root = args.manifest_path.parent.resolve() if args.manifest_path else repo
    violations, cats, extra = gather(args, repo, rules, graph, workspace_root)
    exceptions = enforce.load_json(args.exceptions) if args.exceptions.exists() else None

    if args.command == "init-exceptions":
        if exceptions is not None:
            print(f"refusing: {args.exceptions} exists; exceptions may only shrink (use shrink-exceptions)", file=sys.stderr)
            return 2
        if not set(enforce.CATEGORIES) <= cats:
            print("init-exceptions needs every check enabled", file=sys.stderr)
            return 2
        try:
            doc = enforce.new_exceptions_doc(violations, rules)
        except ValueError as err:
            print(f"refusing: {err}", file=sys.stderr)
            return 2
        doc["epoch"] = args.epoch
        if args.epoch > 1:
            doc["resets"] = [{"epoch": args.epoch, "reason": args.reset_reason or ""}]
        args.exceptions.write_text(json.dumps(doc, indent=1, sort_keys=False) + "\n", encoding="utf-8", newline="\n")
        print(f"wrote {len(doc['exceptions'])} exceptions: {doc['max']}")
        return 0

    if args.command == "shrink-exceptions":
        if exceptions is None:
            print("no exceptions file", file=sys.stderr)
            return 2
        live = {v["id"]: v for v in violations}
        doc = enforce.shrink(exceptions, live, cats)
        removed = len(exceptions["exceptions"]) - len(doc["exceptions"])
        args.exceptions.write_text(json.dumps(doc, indent=1, sort_keys=False) + "\n", encoding="utf-8", newline="\n")
        print(f"removed {removed} stale exception(s); {doc['max']}")
        return 0

    ratchet_errors: list[str] = []
    notes: list[str] = []
    try:
        if exceptions is None:
            raise bl.BaselineError(f"{args.exceptions} is missing")
        rel = args.exceptions.resolve().relative_to(repo).as_posix()
        versions = bl.history(repo, rel)
        e, notes = bl.check_chain(versions, exceptions, cats)
        ratchet_errors += e
        if args.baseline_file:  # additional to the history walk, never a replacement
            ratchet_errors += enforce.ratchet_errors(exceptions, bl._parse(Path(args.baseline_file).read_text(encoding="utf-8"),
                                                                           str(args.baseline_file)), cats)
        if args.baseline_ref:
            rel = args.exceptions.resolve().relative_to(repo).as_posix()
            ratchet_errors += enforce.ratchet_errors(exceptions, bl.at_ref(repo, args.baseline_ref, rel), cats)
    except (bl.BaselineError, OSError, ValueError) as err:
        print(f"BASELINE ERROR: {err}", file=sys.stderr)
        return 2

    result = enforce.evaluate(violations, exceptions, cats, None)
    result["errors"] += ratchet_errors
    for n in notes:
        print("NOTE:", n)
    if args.out:
        report = {
            "schema": 1,
            "graph": graph,
            "violations": violations,
            "inventory": {"consumers": inventory_consumers(repo, rules, graph), **extra},
            "result": result,
        }
        args.out.write_text(json.dumps(report, indent=1, sort_keys=True) + "\n", encoding="utf-8", newline="\n")
    counts = {c: sum(1 for v in violations if v["category"] == c) for c in enforce.CATEGORIES if c in cats}
    print(f"graph check: {result['violations']} legacy violation(s) seen, {result['covered']} covered by exceptions; {counts}")
    tb = extra.get("target_boundaries")
    if tb and not tb.get("enforced") and tb.get("pending"):
        print(f"TARGET BOUNDARY (pending owner A): {len(tb['pending'])} violation(s) reported; "
              "run with --enforce-target-boundaries to gate them")
    if "modules" in extra:
        print(extra["modules"]["label"])
    for err in result["errors"]:
        print("FAIL:", err)
    if result["errors"]:
        print(f"graph check FAILED with {len(result['errors'])} error(s)")
        return 1
    print("graph check passed")
    return 0

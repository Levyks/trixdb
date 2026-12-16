#!/usr/bin/env python3
"""Validate and report TrixDB dialect compatibility inventories.

Usage:
  python -B review/roadmap/inventory.py check [--root DIR] [--dialect all|oracle|mysql]
        [--inventory FILE ...] [--schema FILE] [--corpus DIR]
  python -B review/roadmap/inventory.py report [same options] [--json]

The shared schema is crates/trixdb-difftest/inventory/schema.json.  The default
record files are crates/trixdb-difftest/inventory/oracle.json and mysql.json.
`check` validates every present record file with `--dialect all`; select a
single dialect while the other owner is still authoring its record.  Validation
never invents observations: evidence objects are checked against their
artifacts, corpora, revisions and profiles.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import re
import sys
from collections import Counter, defaultdict
from pathlib import Path

sys.dont_write_bytecode = True

DEFAULT_ROOT = Path(__file__).resolve().parents[2]
EVIDENCE_FIELDS = [
    "id", "kind", "reference_release", "reference_banner", "image_digest",
    "driver", "command", "artifact", "checksum", "implementation_revision",
    "evidence_manifest_revision", "observations",
]
OBSERVATION_FIELDS = {"probe_id", "case_id", "path", "outcome"}
ENTRY_FIELDS = {
    "id", "family", "profile", "state", "disposition", "contract", "owner",
    "paths", "manual_section", "source_ref", "case_ids", "zero_case",
    "evidence", "implementation_trace", "gap", "disposition_justification",
    "ledger_refs",
}
PROFILE_FIELDS = {
    "release", "edition", "compatibility", "manual", "platform", "settings",
    "image", "driver", "reference",
}
REFERENCE_FIELDS = {
    "status", "banner", "probe_command", "artifact_directory", "artifacts",
    "blockers",
}
SECTION_FIELDS = {"id", "profile", "title", "url"}
SURFACE_FIELDS = {"id", "kind", "ref", "entry_ids", "reachable", "note"}
LEDGER_SOURCE_FIELDS = {"path", "profile", "attribution", "historical_format"}
JUSTIFICATION_FIELDS = {
    "reason", "reference", "user_visible_behavior", "approval",
    "rejection_tests",
}
IMPLEMENTED_STATES = {
    "Implemented", "Tested", "Reference verified", "Qualified",
}
REFERENCE_STATES = {"Reference verified", "Qualified"}


def nonempty(value) -> bool:
    return isinstance(value, str) and bool(value.strip())


def nonempty_str_list(value) -> bool:
    return isinstance(value, list) and bool(value) and all(nonempty(v) for v in value)


def load_json(path: Path, errors: list[str]):
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except FileNotFoundError:
        errors.append(f"{path}: file not found")
    except json.JSONDecodeError as exc:
        errors.append(f"{path}: invalid JSON: {exc}")
    except OSError as exc:
        errors.append(f"{path}: cannot read: {exc}")
    return None


def unknown_keys(obj: dict, allowed: set[str], where: str, errors: list[str]) -> None:
    extra = sorted(set(obj) - allowed)
    if extra:
        errors.append(f"{where}: unknown field(s) {', '.join(extra)}")


class RefChecker:
    def __init__(self, root: Path, errors: list[str]):
        self.root = root
        self.errors = errors
        self.cache: dict[Path, str | None] = {}

    def text(self, path: Path) -> str | None:
        if path not in self.cache:
            try:
                self.cache[path] = path.read_text(encoding="utf-8", errors="replace")
            except OSError:
                self.cache[path] = None
        return self.cache[path]

    def check(self, ref, where: str) -> None:
        if not nonempty(ref):
            self.errors.append(f"{where}: source reference must be a non-empty string")
            return
        ref = ref.strip()
        rel = ref
        symbol = None
        line_no = None
        if "#" in rel:
            rel, symbol = rel.split("#", 1)
            if not symbol:
                self.errors.append(f"{where}: empty symbol after `#` in `{ref}`")
                return
        else:
            m = re.match(r"^(.*):(\d+)$", rel)
            if m and not re.match(r"^[A-Za-z]:[\\/]", rel):
                rel, line_no = m.group(1), int(m.group(2))
        if not rel or rel.startswith(("/", "\\")) or ".." in Path(rel).parts:
            self.errors.append(
                f"{where}: reference `{ref}` must be a repository-relative path without `..`"
            )
            return
        path = (self.root / rel).resolve()
        if not path.is_file():
            self.errors.append(f"{where}: referenced source file does not exist: {rel}")
            return
        text = self.text(path)
        if text is None:
            self.errors.append(f"{where}: cannot read referenced file: {rel}")
            return
        if symbol is not None and symbol not in text:
            self.errors.append(
                f"{where}: symbol `{symbol}` is not present in {rel} (unreachable/renamed capability)"
            )
        if line_no is not None:
            count = len(text.splitlines())
            if line_no < 1 or line_no > count:
                self.errors.append(
                    f"{where}: line {line_no} out of range for {rel} ({count} lines)"
                )


def corpus_index(corpus_dir: Path, dialect: str, errors: list[str]) -> dict[str, tuple[Path, int]]:
    pattern = "*.sql" if dialect == "oracle" else "mysql/*.sql"
    files = sorted(corpus_dir.glob(pattern))
    if not files:
        errors.append(f"{corpus_dir}: no corpus files match {pattern} for {dialect}")
        return {}
    out: dict[str, tuple[Path, int]] = {}
    for path in files:
        group = path.stem
        try:
            lines = path.read_text(encoding="utf-8", errors="replace").splitlines()
        except OSError as exc:
            errors.append(f"{path}: cannot read corpus file: {exc}")
            continue
        for number, line in enumerate(lines, 1):
            m = re.match(r"^\s*-- case:\s*(\S+)\s*$", line)
            if not m:
                continue
            cid = f"{group}::{m.group(1)}"
            if cid in out:
                errors.append(f"{path}:{number}: duplicate corpus case `{cid}`")
            out[cid] = (path, number)
            if dialect == "mysql":
                out.setdefault(f"mysql/{cid}", (path, number))
    return out


def validate_inventory(
    inv_path: Path,
    schema_path: Path,
    root: Path,
    corpus_dir: Path,
) -> tuple[list[str], dict]:
    errors: list[str] = []
    schema = load_json(schema_path, errors)
    if schema is None:
        return errors, {}
    schema_version = schema.get("x-schema-version")
    dialects = schema.get("x-dialects", {})
    trace_kinds = set(schema.get("x-trace-kinds", []))
    open_trace_kinds = set(schema.get("x-open-trace-kinds", []))
    states = set(schema.get("x-states", []))
    dispositions = set(schema.get("x-dispositions", []))
    source_kinds = set(schema.get("x-source-kinds", []))

    inv = load_json(inv_path, errors)
    if inv is None:
        return errors, {}
    if not isinstance(inv, dict):
        return [f"{inv_path}: inventory root must be a JSON object"], {}

    top_fields = {
        "schema_version", "dialect", "implementation_revision",
        "evidence_manifest_revision", "profiles", "manual_sections", "entries",
        "source_inventory", "ledger_sources",
    }
    unknown_keys(inv, top_fields, str(inv_path), errors)
    for field in sorted(top_fields):
        if field not in inv:
            errors.append(f"{inv_path}: missing top-level field `{field}`")

    if inv.get("schema_version") != schema_version:
        errors.append(
            f"{inv_path}: schema_version {inv.get('schema_version')!r} != schema {schema_version!r}"
        )
    dialect = inv.get("dialect")
    if dialect not in dialects:
        errors.append(f"{inv_path}: dialect {dialect!r} is not one of {sorted(dialects)}")
        return errors, {}
    req = dialects[dialect]
    families = list(req["families"])
    required_profiles = list(req["required_profiles"])
    if inv_path.name == "oracle.json" and dialect != "oracle":
        errors.append(f"{inv_path}: file name oracle.json requires dialect oracle, got {dialect}")
    if inv_path.name == "mysql.json" and dialect != "mysql":
        errors.append(f"{inv_path}: file name mysql.json requires dialect mysql, got {dialect}")

    impl_rev = inv.get("implementation_revision")
    manifest_rev = inv.get("evidence_manifest_revision")
    if not nonempty(impl_rev):
        errors.append(f"{inv_path}: implementation_revision must be a non-empty string")
    if not nonempty(manifest_rev):
        errors.append(f"{inv_path}: evidence_manifest_revision must be a non-empty string")

    corpus = corpus_index(corpus_dir, dialect, errors)
    refs = RefChecker(root, errors)

    # Profiles -----------------------------------------------------------------
    profiles = inv.get("profiles")
    if not isinstance(profiles, dict) or not profiles:
        errors.append(f"{inv_path}: profiles must be a non-empty object")
        profiles = {}
    else:
        for name in required_profiles:
            if name not in profiles:
                errors.append(f"{inv_path}: required profile `{name}` is missing")
        for name in profiles:
            if name not in required_profiles:
                errors.append(
                    f"{inv_path}: profile `{name}` is not required for {dialect} "
                    f"(required: {', '.join(required_profiles)})"
                )
        for name, profile in profiles.items():
            where = f"profile `{name}`"
            if not isinstance(profile, dict):
                errors.append(f"{where}: must be an object")
                continue
            unknown_keys(profile, PROFILE_FIELDS, where, errors)
            for field in sorted(PROFILE_FIELDS):
                if field not in profile:
                    errors.append(f"{where}: missing `{field}`")
            for field in ("release", "edition", "compatibility", "platform"):
                if not nonempty(profile.get(field)):
                    errors.append(f"{where}: `{field}` must be a non-empty string")
            manual = profile.get("manual")
            if not isinstance(manual, dict) or not all(
                nonempty(manual.get(k)) for k in ("title", "revision", "url")
            ):
                errors.append(f"{where}: manual needs non-empty title, revision and url")
            elif set(manual) - {"title", "revision", "url"}:
                errors.append(f"{where}: manual has unknown fields")
            if not isinstance(profile.get("settings"), dict) or not profile.get("settings"):
                errors.append(f"{where}: settings must be a non-empty object")
            image = profile.get("image")
            if not isinstance(image, dict) or not nonempty(image.get("ref")):
                errors.append(f"{where}: image needs non-empty ref")
            elif set(image) - {"ref", "digest"}:
                errors.append(f"{where}: image has unknown fields")
            driver = profile.get("driver")
            if not isinstance(driver, dict) or not nonempty(driver.get("name")):
                errors.append(f"{where}: driver needs non-empty name")
            elif set(driver) - {"name", "build"}:
                errors.append(f"{where}: driver has unknown fields")
            reference = profile.get("reference")
            if not isinstance(reference, dict):
                errors.append(f"{where}: reference must be an object")
                continue
            unknown_keys(reference, REFERENCE_FIELDS, f"{where}.reference", errors)
            for field in sorted(REFERENCE_FIELDS):
                if field not in reference:
                    errors.append(f"{where}.reference: missing `{field}`")
            status = reference.get("status")
            if status not in {"available", "unavailable", "unverified"}:
                errors.append(f"{where}.reference: bad status {status!r}")
            if not nonempty(reference.get("probe_command")):
                errors.append(f"{where}.reference: probe_command must be non-empty")
            if not nonempty(reference.get("artifact_directory")):
                errors.append(f"{where}.reference: artifact_directory must be non-empty")
            if not isinstance(reference.get("artifacts"), list) or not all(
                nonempty(a) for a in reference.get("artifacts", [])
            ):
                errors.append(f"{where}.reference: artifacts must be a list of strings")
            blockers = reference.get("blockers")
            if not isinstance(blockers, list) or not all(nonempty(b) for b in blockers):
                errors.append(f"{where}.reference: blockers must be a list of strings")
            if status == "available":
                if not nonempty(reference.get("banner")):
                    errors.append(f"{where}.reference: available reference needs a banner")
                if not nonempty(image.get("digest") if isinstance(image, dict) else None):
                    errors.append(f"{where}.reference: available reference needs image digest")
                if not nonempty(driver.get("build") if isinstance(driver, dict) else None):
                    errors.append(f"{where}.reference: available reference needs driver build")
                if not isinstance(reference.get("artifacts"), list) or not reference.get("artifacts"):
                    errors.append(f"{where}.reference: available reference needs artifacts")
            else:
                if not isinstance(blockers, list) or not blockers:
                    errors.append(f"{where}.reference: unavailable reference needs blockers")
                if reference.get("banner") is not None and not nonempty(reference.get("banner")):
                    errors.append(f"{where}.reference: banner must be null or a string")

    # Manual sections ----------------------------------------------------------
    manual_sections = inv.get("manual_sections")
    sections: dict[str, dict] = {}
    if not isinstance(manual_sections, list) or not manual_sections:
        errors.append(f"{inv_path}: manual_sections must be a non-empty array")
        manual_sections = []
    for index, section in enumerate(manual_sections):
        where = f"manual_sections[{index}]"
        if not isinstance(section, dict):
            errors.append(f"{where}: must be an object")
            continue
        unknown_keys(section, SECTION_FIELDS, where, errors)
        sid = section.get("id")
        if not nonempty(sid):
            errors.append(f"{where}: id must be non-empty")
            continue
        if sid in sections:
            errors.append(f"{where}: duplicate manual section id `{sid}`")
        if not all(nonempty(section.get(k)) for k in ("profile", "title", "url")):
            errors.append(f"{where} (`{sid}`): profile, title and url are required")
        if section.get("profile") not in profiles:
            errors.append(
                f"{where} (`{sid}`): profile {section.get('profile')!r} is not declared"
            )
        sections[sid] = section

    # Source inventory (reverse cross-reference) -------------------------------
    source_inventory = inv.get("source_inventory")
    surfaces: dict[str, dict] = {}
    if not isinstance(source_inventory, list) or not source_inventory:
        errors.append(f"{inv_path}: source_inventory must be a non-empty array")
        source_inventory = []
    for index, surface in enumerate(source_inventory):
        where = f"source_inventory[{index}]"
        if not isinstance(surface, dict):
            errors.append(f"{where}: must be an object")
            continue
        unknown_keys(surface, SURFACE_FIELDS, where, errors)
        sid = surface.get("id")
        if not nonempty(sid):
            errors.append(f"{where}: id must be non-empty")
            continue
        if sid in surfaces:
            errors.append(f"{where}: duplicate source surface id `{sid}`")
        surfaces[sid] = surface
        if surface.get("kind") not in source_kinds:
            errors.append(f"{where} (`{sid}`): unknown kind {surface.get('kind')!r}")
        refs.check(surface.get("ref"), f"{where} (`{sid}`)")
        ids = surface.get("entry_ids")
        if not isinstance(ids, list) or not ids or not all(nonempty(i) for i in ids):
            errors.append(f"{where} (`{sid}`): entry_ids must be a non-empty string list")
        elif len(set(ids)) != len(ids):
            errors.append(f"{where} (`{sid}`): duplicate entry_ids")
        if not isinstance(surface.get("reachable"), bool):
            errors.append(f"{where} (`{sid}`): reachable must be boolean")
        if "note" in surface and not isinstance(surface["note"], str):
            errors.append(f"{where} (`{sid}`): note must be a string")

    seen_kinds = {s.get("kind") for s in surfaces.values()}
    for missing_kind in sorted(source_kinds - seen_kinds):
        errors.append(f"{inv_path}: source_inventory has no `{missing_kind}` surface")

    # Ledger sources -----------------------------------------------------------
    ledger_sources = inv.get("ledger_sources")
    ledgers: dict[str, dict] = {}
    if not isinstance(ledger_sources, list):
        errors.append(f"{inv_path}: ledger_sources must be an array")
        ledger_sources = []
    for index, ledger in enumerate(ledger_sources):
        where = f"ledger_sources[{index}]"
        if not isinstance(ledger, dict):
            errors.append(f"{where}: must be an object")
            continue
        unknown_keys(ledger, LEDGER_SOURCE_FIELDS, where, errors)
        path_text = ledger.get("path")
        if not nonempty(path_text):
            errors.append(f"{where}: path must be non-empty")
            continue
        if path_text in ledgers:
            errors.append(f"{where}: duplicate ledger source `{path_text}`")
        ledgers[path_text] = ledger
        if ledger.get("profile") not in profiles:
            errors.append(f"{where}: profile {ledger.get('profile')!r} is not declared")
        if not nonempty(ledger.get("attribution")):
            errors.append(f"{where}: attribution must be non-empty")
        if not (root / path_text).is_file():
            errors.append(f"{where}: ledger file does not exist: {path_text}")

    # Entries ------------------------------------------------------------------
    entries = inv.get("entries")
    if not isinstance(entries, list) or not entries:
        errors.append(f"{inv_path}: entries must be a non-empty array")
        entries = []
    seen_ids: set[str] = set()
    evidence_ids: set[str] = set()
    used_sections: set[str] = set()
    family_profiles: set[tuple[str, str]] = set()
    family_in_scope: set[str] = set()
    referenced_entries: set[str] = set()
    imported_cases: set[str] = set()
    ledger_imported: set[tuple[str, int, str]] = set()
    entry_by_id: dict[str, dict] = {}
    id_pattern = re.compile(r"^(OR|MY)[0-9]{2}\.[a-z0-9_]+(\.[a-z0-9_]+)*$")

    for index, entry in enumerate(entries):
        where = f"entries[{index}]"
        if not isinstance(entry, dict):
            errors.append(f"{where}: must be an object")
            continue
        eid = entry.get("id")
        where = f"entry `{eid if nonempty(eid) else index}`"
        unknown_keys(entry, ENTRY_FIELDS, where, errors)
        for field in ENTRY_FIELDS - {"disposition_justification", "ledger_refs"}:
            if field not in entry:
                errors.append(f"{where}: missing `{field}`")
        if not nonempty(eid) or not id_pattern.match(eid):
            errors.append(f"{where}: invalid id (need ORnn.leaf[.leaf...]/MYnn.leaf)")
            continue
        if eid in seen_ids:
            errors.append(f"{where}: duplicate entry id")
            continue
        seen_ids.add(eid)
        entry_by_id[eid] = entry
        family = entry.get("family")
        prefix = eid.split(".", 1)[0]
        if not nonempty(family) or family != prefix:
            errors.append(f"{where}: family {family!r} does not match id prefix {prefix!r}")
        if family not in families:
            errors.append(f"{where}: family {family!r} is not valid for {dialect}")
        profile = entry.get("profile")
        if profile not in profiles:
            errors.append(f"{where}: profile {profile!r} is not declared for {dialect}")
        if family in families and profile in required_profiles:
            family_profiles.add((family, profile))
        state = entry.get("state")
        if state not in states:
            errors.append(f"{where}: unknown state {state!r}")
        disposition = entry.get("disposition")
        if disposition not in dispositions:
            errors.append(f"{where}: unknown disposition {disposition!r}")
        if disposition == "in_scope" and family in families:
            family_in_scope.add(family)
        if not nonempty(entry.get("contract")):
            errors.append(f"{where}: contract must be non-empty")
        if not nonempty(entry.get("owner")):
            errors.append(f"{where}: owner must be non-empty")
        if not nonempty(entry.get("gap")):
            errors.append(f"{where}: gap must be non-empty (name the specific missing variants)")
        paths = entry.get("paths")
        if not isinstance(paths, list) or not paths or not all(nonempty(p) for p in paths):
            errors.append(f"{where}: paths must be a non-empty string list")
        elif len(set(paths)) != len(paths):
            errors.append(f"{where}: duplicate paths")
        else:
            for p in paths:
                if not re.match(r"^[a-z][a-z0-9-]+$", p):
                    errors.append(f"{where}: bad path label `{p}`")
        ms = entry.get("manual_section")
        if not nonempty(ms) or ms not in sections:
            errors.append(f"{where}: manual_section {ms!r} is not declared")
        else:
            used_sections.add(ms)
            if sections[ms].get("profile") != profile:
                errors.append(
                    f"{where}: manual_section `{ms}` belongs to profile "
                    f"{sections[ms].get('profile')!r}, not {profile!r} (profile mismatch)"
                )
        refs.check(entry.get("source_ref"), f"{where}.source_ref")

        case_ids = entry.get("case_ids")
        if not isinstance(case_ids, list) or not all(nonempty(c) for c in case_ids):
            errors.append(f"{where}: case_ids must be a list of strings")
            case_ids = []
        elif len(set(case_ids)) != len(case_ids):
            errors.append(f"{where}: duplicate case_ids")
        for cid in case_ids:
            if cid not in corpus:
                errors.append(f"{where}: case id `{cid}` does not exist in the {dialect} corpus")
            else:
                imported_cases.add(cid)
        zero_case = entry.get("zero_case")
        if not isinstance(zero_case, bool):
            errors.append(f"{where}: zero_case must be boolean")
        elif zero_case != (len(case_ids) == 0):
            errors.append(
                f"{where}: zero_case={zero_case} but case_ids has {len(case_ids)} entries "
                "(zero-case entries must be explicit)"
            )
        if zero_case is True and not nonempty(entry.get("gap")):
            errors.append(f"{where}: zero-case entry must explain its gap")

        # Trace -----------------------------------------------------------------
        trace = entry.get("implementation_trace")
        trace_kinds_found: list[str] = []
        if not isinstance(trace, list) or not trace:
            errors.append(f"{where}: implementation_trace must be a non-empty array")
            trace = []
        for tindex, item in enumerate(trace):
            twhere = f"{where}.implementation_trace[{tindex}]"
            if not isinstance(item, dict):
                errors.append(f"{twhere}: must be an object")
                continue
            unknown_keys(item, {"kind", "ref", "note"}, twhere, errors)
            if item.get("kind") not in trace_kinds:
                errors.append(f"{twhere}: unknown trace kind {item.get('kind')!r}")
            else:
                trace_kinds_found.append(item["kind"])
            refs.check(item.get("ref"), twhere)
            if "note" in item and not isinstance(item["note"], str):
                errors.append(f"{twhere}: note must be a string")

        # Evidence --------------------------------------------------------------
        evidence = entry.get("evidence")
        if not isinstance(evidence, list):
            errors.append(f"{where}: evidence must be an array")
            evidence = []
        for ev_index, ev in enumerate(evidence):
            ewhere = f"{where}.evidence[{ev_index}]"
            if not isinstance(ev, dict):
                errors.append(f"{ewhere}: must be an object")
                continue
            allowed_ev = set(EVIDENCE_FIELDS) | {"wire_revision"}
            unknown_keys(ev, allowed_ev, ewhere, errors)
            for field in EVIDENCE_FIELDS:
                if field not in ev:
                    errors.append(f"{ewhere}: missing `{field}`")
            ev_id = ev.get("id")
            if not nonempty(ev_id):
                errors.append(f"{ewhere}: id must be non-empty")
            elif ev_id in evidence_ids:
                errors.append(f"{ewhere}: duplicate evidence id `{ev_id}`")
            else:
                evidence_ids.add(ev_id)
            if ev.get("kind") not in {"reference", "independent_model", "fault_oracle"}:
                errors.append(f"{ewhere}: bad evidence kind {ev.get('kind')!r}")
            for field in (
                "reference_release", "reference_banner", "image_digest", "driver",
                "command", "artifact", "implementation_revision",
                "evidence_manifest_revision",
            ):
                if not nonempty(ev.get(field)):
                    errors.append(f"{ewhere}: `{field}` must be non-empty")
            checksum = ev.get("checksum")
            if not isinstance(checksum, str) or not re.match(r"^sha256:[0-9a-f]{64}$", checksum):
                errors.append(f"{ewhere}: checksum must be sha256:<64 lowercase hex>")
            if ev.get("implementation_revision") != impl_rev:
                errors.append(
                    f"{ewhere}: incompatible evidence revision: implementation_revision "
                    f"{ev.get('implementation_revision')!r} != inventory {impl_rev!r}"
                )
            if ev.get("evidence_manifest_revision") != manifest_rev:
                errors.append(
                    f"{ewhere}: incompatible evidence manifest revision: "
                    f"{ev.get('evidence_manifest_revision')!r} != inventory {manifest_rev!r}"
                )
            artifact = ev.get("artifact")
            artifact_path = None
            if nonempty(artifact):
                artifact_path = (root / artifact).resolve()
                if not artifact_path.is_file():
                    errors.append(f"{ewhere}: evidence artifact does not exist: {artifact}")
                elif nonempty(checksum) and checksum.startswith("sha256:"):
                    digest = hashlib.sha256(artifact_path.read_bytes()).hexdigest()
                    if checksum != f"sha256:{digest}":
                        errors.append(f"{ewhere}: checksum does not match artifact {artifact}")
            observations = ev.get("observations")
            if not isinstance(observations, list) or not observations:
                errors.append(f"{ewhere}: zero observations (cannot support evidence)")
            else:
                for oi, obs in enumerate(observations):
                    owhere = f"{ewhere}.observations[{oi}]"
                    if not isinstance(obs, dict):
                        errors.append(f"{owhere}: must be an object")
                        continue
                    unknown_keys(obs, OBSERVATION_FIELDS, owhere, errors)
                    if not nonempty(obs.get("probe_id")):
                        errors.append(f"{owhere}: probe_id must be non-empty")
                    if not nonempty(obs.get("outcome")):
                        errors.append(f"{owhere}: outcome must be non-empty")
                    if "case_id" in obs:
                        if not nonempty(obs["case_id"]):
                            errors.append(f"{owhere}: case_id must be non-empty")
                        elif obs["case_id"] not in corpus:
                            errors.append(
                                f"{owhere}: observation case id `{obs['case_id']}` is not in the corpus"
                            )
                    if "path" in obs and not isinstance(obs["path"], str):
                        errors.append(f"{owhere}: path must be a string")

        # State promotion rules ------------------------------------------------
        if state in IMPLEMENTED_STATES:
            if "callsite" not in trace_kinds_found:
                errors.append(
                    f"{where}: state {state!r} requires a reachable `callsite` trace item"
                )
            for kind in sorted(set(trace_kinds_found) & open_trace_kinds):
                errors.append(
                    f"{where}: state {state!r} is incompatible with open trace `{kind}` "
                    "(parsed/recorded clause without consumer stays open)"
                )
            if not case_ids:
                errors.append(
                    f"{where}: state {state!r} requires discriminating corpus case_ids"
                )
        if state in REFERENCE_STATES:
            if not evidence:
                errors.append(
                    f"{where}: state {state!r} requires non-empty independent evidence"
                )
            else:
                # Zero observations and provenance fields are checked per evidence above.
                pass
            if profile in profiles:
                ref = profiles[profile].get("reference", {})
                if isinstance(ref, dict) and ref.get("status") != "available":
                    errors.append(
                        f"{where}: cannot claim {state!r}: profile `{profile}` reference "
                        f"status is {ref.get('status')!r} (needs a real live reference run)"
                    )

        # Disposition rules ----------------------------------------------------
        if disposition not in (None, "in_scope"):
            just = entry.get("disposition_justification")
            jwhere = f"{where}.disposition_justification"
            if not isinstance(just, dict):
                errors.append(
                    f"{where}: disposition {disposition!r} requires disposition_justification"
                )
            else:
                unknown_keys(just, JUSTIFICATION_FIELDS, jwhere, errors)
                for field in sorted(JUSTIFICATION_FIELDS):
                    if field not in just:
                        errors.append(f"{jwhere}: missing `{field}`")
                for field in ("reason", "reference", "user_visible_behavior", "approval"):
                    if not nonempty(just.get(field)):
                        errors.append(f"{jwhere}: `{field}` must be non-empty")
                tests = just.get("rejection_tests")
                if not nonempty_str_list(tests):
                    errors.append(f"{jwhere}: rejection_tests must be a non-empty string list")
                else:
                    for test in tests:
                        if "::" in test:
                            base = test.split("@", 1)[0]
                            if base not in corpus:
                                errors.append(
                                    f"{jwhere}: rejection test `{test}` is not in the corpus"
                                )

        # Ledger refs ----------------------------------------------------------
        lrefs = entry.get("ledger_refs", [])
        if not isinstance(lrefs, list):
            errors.append(f"{where}: ledger_refs must be an array")
            lrefs = []
        for li, lref in enumerate(lrefs):
            lwhere = f"{where}.ledger_refs[{li}]"
            if not isinstance(lref, dict):
                errors.append(f"{lwhere}: must be an object")
                continue
            unknown_keys(lref, {"file", "line", "case_id", "target"}, lwhere, errors)
            lfile = lref.get("file")
            lline = lref.get("line")
            lcase = lref.get("case_id")
            ltarget = lref.get("target")
            if not nonempty(lfile) or not isinstance(lline, int) or lline < 1 or not nonempty(lcase):
                errors.append(f"{lwhere}: file, positive line and case_id are required")
                continue
            if lfile not in ledgers:
                errors.append(f"{lwhere}: ledger source `{lfile}` is not declared")
                continue
            lsource = ledgers[lfile]
            if lsource.get("profile") != profile:
                errors.append(
                    f"{lwhere}: ledger ref profile mismatch: source is {lsource.get('profile')!r}, "
                    f"entry is {profile!r}"
                )
            path = root / lfile
            if not path.is_file():
                continue
            lines = path.read_text(encoding="utf-8", errors="replace").splitlines()
            if lline > len(lines):
                errors.append(f"{lwhere}: line {lline} is past end of {lfile}")
                continue
            body = lines[lline - 1].split("#", 1)[0].strip()
            if not body:
                errors.append(f"{lwhere}: {lfile}:{lline} is blank or comment-only")
                continue
            word = body.split()[0]
            expected = f"{lcase}@{ltarget}" if nonempty(ltarget) else lcase
            if word != expected:
                errors.append(
                    f"{lwhere}: {lfile}:{lline} names `{word}`, expected `{expected}` "
                    "(preserve case id and target suffix)"
                )
            if ltarget is not None and not nonempty(ltarget):
                errors.append(f"{lwhere}: empty target suffix")
            if lcase not in corpus:
                errors.append(f"{lwhere}: ledger case `{lcase}` is not in the corpus")
            ledger_imported.add((lfile, lline, word))

    # Cross-entry checks -------------------------------------------------------
    for family in families:
        if not any(e.get("family") == family for e in entries if isinstance(e, dict)):
            errors.append(f"{inv_path}: missing family `{family}` (removed from coverage)")
        for profile in required_profiles:
            if (family, profile) not in family_profiles:
                errors.append(
                    f"{inv_path}: family `{family}` has no entry for required profile `{profile}`"
                )
        if family not in family_in_scope:
            errors.append(
                f"{inv_path}: family `{family}` has no in_scope entry (unsupported/absent coverage must be explicit)"
            )

    for sid in sections:
        if sid not in used_sections:
            errors.append(f"{inv_path}: manual section `{sid}` is unassigned to any entry")

    # Source surfaces -> entries, and entries -> source surfaces.
    for sid, surface in surfaces.items():
        ids = surface.get("entry_ids")
        if not isinstance(ids, list):
            continue
        for eid in ids:
            if eid not in entry_by_id:
                errors.append(f"source surface `{sid}`: unknown entry id `{eid}`")
            else:
                referenced_entries.add(eid)
                if surface.get("reachable") is False and entry_by_id[eid].get("state") in IMPLEMENTED_STATES:
                    errors.append(
                        f"source surface `{sid}` is marked unreachable but entry `{eid}` "
                        f"claims state {entry_by_id[eid].get('state')!r} (unreachable advertised capability)"
                    )
    for eid in seen_ids:
        if eid not in referenced_entries:
            errors.append(
                f"entry `{eid}` is not cross-referenced by any source_inventory surface"
            )

    # Every ledger entry must be imported.
    for lpath, lsource in ledgers.items():
        path = root / lpath
        if not path.is_file():
            continue
        lines = path.read_text(encoding="utf-8", errors="replace").splitlines()
        for number, raw in enumerate(lines, 1):
            body = raw.split("#", 1)[0].strip()
            if not body or "::" not in body:
                continue
            word = body.split()[0]
            if (lpath, number, word) not in ledger_imported:
                errors.append(
                    f"ledger source `{lpath}`:{number}: entry `{word}` is not imported by any entry"
                )

    # Every corpus case must be imported.
    real_case_ids = {cid for cid in corpus if not (dialect == "mysql" and cid.startswith("mysql/"))}
    for cid in sorted(real_case_ids):
        if cid not in imported_cases:
            errors.append(f"corpus case `{cid}` is not imported by any entry (add to a leaf or an explicit zero-case gap)")

    stats = {
        "dialect": dialect,
        "path": str(inv_path),
        "schema_version": schema_version,
        "entries": len([e for e in entries if isinstance(e, dict) and e.get("id") in seen_ids]),
        "families": len({e.get("family") for e in entries if isinstance(e, dict)}),
        "profiles": len(profiles),
        "by_family": Counter(e.get("family") for e in entries if isinstance(e, dict)),
        "by_state": Counter(e.get("state") for e in entries if isinstance(e, dict)),
        "by_disposition": Counter(e.get("disposition") for e in entries if isinstance(e, dict)),
        "by_profile": Counter(e.get("profile") for e in entries if isinstance(e, dict)),
        "by_path": Counter(p for e in entries if isinstance(e, dict) for p in e.get("paths", []) if isinstance(p, str)),
        "zero_case_entries": sum(1 for e in entries if isinstance(e, dict) and e.get("zero_case") is True),
        "evidence_objects": sum(len(e.get("evidence", [])) for e in entries if isinstance(e, dict) and isinstance(e.get("evidence"), list)),
        "source_surfaces": len(surfaces),
        "ledger_refs": sum(len(e.get("ledger_refs", [])) for e in entries if isinstance(e, dict) and isinstance(e.get("ledger_refs"), list)),
        "corpus_cases": len(real_case_ids),
    }
    return errors, stats


def resolve_options(args) -> tuple[Path, Path, Path, list[Path]]:
    root = Path(args.root).resolve() if args.root else DEFAULT_ROOT
    inventory_dir = root / "crates/trixdb-difftest/inventory"
    schema = Path(args.schema).resolve() if args.schema else inventory_dir / "schema.json"
    corpus = Path(args.corpus).resolve() if args.corpus else root / "crates/trixdb-difftest/corpus"
    files: list[Path] = []
    dialect_filter = args.dialect
    if args.inventory:
        files = [Path(p).resolve() for p in args.inventory]
    else:
        candidates = []
        if dialect_filter in ("all", "oracle"):
            candidates.append(inventory_dir / "oracle.json")
        if dialect_filter in ("all", "mysql"):
            candidates.append(inventory_dir / "mysql.json")
        if dialect_filter in ("oracle", "mysql"):
            expected = inventory_dir / f"{dialect_filter}.json"
            if not expected.is_file():
                raise SystemExit(f"inventory file not found: {expected}")
            files = [expected]
        else:
            # Integrated mode: keep both expected record locations even when
            # absent so the check reports every missing production record.
            files = candidates
    return root, schema, corpus, files


def describe_stats(stats: dict) -> list[str]:
    lines = [
        f"  entries: {stats['entries']} across {stats['families']} families and {stats['profiles']} profiles",
        "  states: " + ", ".join(f"{k}={v}" for k, v in sorted(stats["by_state"].items())),
        "  dispositions: " + ", ".join(f"{k}={v}" for k, v in sorted(stats["by_disposition"].items())),
        "  profiles: " + ", ".join(f"{k}={v}" for k, v in sorted(stats["by_profile"].items())),
        "  paths: " + ", ".join(f"{k}={v}" for k, v in sorted(stats["by_path"].items())),
        f"  zero-case entries: {stats['zero_case_entries']}; evidence objects: {stats['evidence_objects']}; "
        f"source surfaces: {stats['source_surfaces']}; ledger refs: {stats['ledger_refs']}; "
        f"corpus cases: {stats['corpus_cases']}",
    ]
    return lines


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("command", choices=["check", "report"])
    parser.add_argument("--root", help="repository root (default: derived from this script)")
    parser.add_argument("--dialect", choices=["all", "oracle", "mysql"], default="all")
    parser.add_argument("--inventory", action="append", help="inventory JSON file (repeatable)")
    parser.add_argument("--schema", help="schema.json path")
    parser.add_argument("--corpus", help="corpus directory")
    parser.add_argument("--json", action="store_true", help="JSON report")
    args = parser.parse_args(argv)

    root, schema, corpus, files = resolve_options(args)
    if args.dialect in ("oracle", "mysql"):
        for f in files:
            try:
                declared = json.loads(f.read_text(encoding="utf-8")).get("dialect")
            except Exception:
                declared = None
            if declared != args.dialect:
                print(f"FAIL {f}: selected dialect {args.dialect} but file declares {declared!r}", file=sys.stderr)
                return 1

    integrated = args.dialect == "all" and not args.inventory
    reports = []
    failed = False
    for path in files:
        if not path.is_file():
            missing = (
                f"required inventory record `{path.name}` is missing from "
                f"{path.parent} (integrated check requires both oracle.json and mysql.json)"
            )
            reports.append((path, [missing], {}))
            failed = True
            continue
        errors, stats = validate_inventory(path, schema, root, corpus)
        reports.append((path, errors, stats))
        if errors:
            failed = True

    if args.command == "check":
        for path, errors, stats in reports:
            if errors:
                print(f"FAIL {path}: {len(errors)} error(s)")
                for err in errors:
                    if str(path) not in err and not err.startswith(("entry ", "source surface ", "ledger source ", "corpus case ")):
                        err = f"{path}: {err}"
                    print(f"  ERROR: {err}")
            else:
                print(f"OK {path} ({stats['dialect']}, schema {stats['schema_version']})")
                for line in describe_stats(stats):
                    print(line)
        return 1 if failed else 0

    # report
    if args.json:
        payload = []
        for path, errors, stats in reports:
            payload.append({
                "path": str(path),
                "errors": errors,
                "stats": {
                    **{k: v for k, v in stats.items() if not isinstance(v, Counter)},
                    **{k: dict(sorted(v.items())) for k, v in stats.items() if isinstance(v, Counter)},
                },
            })
        print(json.dumps(payload, indent=2, sort_keys=True))
    else:
        for path, errors, stats in reports:
            if stats:
                print(f"{path} ({stats.get('dialect')})")
                for line in describe_stats(stats):
                    print(line)
                print("  families: " + ", ".join(f"{k}={v}" for k, v in sorted(stats["by_family"].items())))
            else:
                print(f"{path} (missing record)")
            if errors:
                print(f"  FAILURES: {len(errors)}")
                for err in errors:
                    print(f"  ERROR: {err}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())

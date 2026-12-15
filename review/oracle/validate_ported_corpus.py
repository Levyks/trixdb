#!/usr/bin/env python3
"""Validate the ported TrixDB corpus data files and manifest.

This validator implements the sybil corpus text-format rules needed by the
port: one nonempty SQL body and exactly one expectation per case, unique case
names per file, provenance comments, and manifest reconciliation.
"""
from __future__ import annotations

import json
import re
import sys
from pathlib import Path

TRIXDB = Path(r"C:\Users\Levyks\dev\libs\trixdb")
DST = TRIXDB / "crates" / "trixdb-sql" / "tests" / "corpus"
SRC = Path(r"C:\Users\Levyks\dev\libs\sybil\tests\corpus")

DIRECTIVE_KEYS = (
    "-- case:", "-- fixture:", "-- setup:", "-- setup?:", "-- concurrent:",
    "-- teardown:", "-- bind:", "-- tag:", "-- verify:", "-- expect:",
    "-- expect-regex:", "-- rows:", "-- rowcount:", "-- error:", "-- ok", "-- end",
)


def is_directive(line: str) -> bool:
    return any(line == key or line.startswith(key) for key in DIRECTIVE_KEYS)


def parse_group(path: Path, errors: list[str]) -> dict:
    lines = path.read_text(encoding="utf-8").splitlines()
    fixtures: list[str] = []
    cases: list[dict] = []
    names: set[str] = set()
    i = 0
    while i < len(lines):
        raw = lines[i]
        line = raw.strip()
        if not line or line.startswith("#") or (line.startswith("--") and not is_directive(line)):
            i += 1
            continue
        if line.startswith("-- fixture:"):
            fixtures.append(line.split(":", 1)[1].strip())
            i += 1
            continue
        if not line.startswith("-- case:"):
            errors.append(f"{path.name}:{i+1}: unexpected line outside a case: {raw!r}")
            i += 1
            continue

        case_line_no = i + 1
        name = line.split(":", 1)[1].strip()
        if not name:
            errors.append(f"{path.name}:{case_line_no}: empty case name")
        if name in names:
            errors.append(f"{path.name}:{case_line_no}: duplicate case name {name!r}")
        names.add(name)
        i += 1
        start = i
        sql_lines: list[str] = []
        expectation_count = 0
        expectation_kinds: list[str] = []
        end_seen = False
        provenance = None
        concurrent = False
        version_notes: list[str] = []
        tags: list[str] = []

        while i < len(lines):
            raw_inner = lines[i]
            l = raw_inner.strip()
            if l.startswith("-- case:") or l.startswith("-- fixture:"):
                if not end_seen:
                    errors.append(f"{path.name}:{case_line_no}: case {name!r} terminates without -- end")
                break
            i += 1
            if l.startswith("# source:"):
                provenance = l[len("# source:"):].strip()
                continue
            if l.startswith("# version-note:"):
                version_notes.append(l)
                continue
            if not l or l.startswith("#") or (l.startswith("--") and not is_directive(l)):
                continue
            if l == "-- end":
                end_seen = True
                break
            if l == "-- expect:":
                expectation_count += 1
                expectation_kinds.append("expect")
                # In the source format, row goldens run through the closing -- end.
                while i < len(lines):
                    row = lines[i].rstrip()
                    i += 1
                    if row.strip() == "-- end":
                        end_seen = True
                        break
                continue
            if l.startswith("-- expect-regex:"):
                expectation_count += 1
                expectation_kinds.append("expect-regex")
                continue
            if l.startswith("-- rows:"):
                expectation_count += 1
                expectation_kinds.append("rows")
                continue
            if l.startswith("-- rowcount:"):
                expectation_count += 1
                expectation_kinds.append("rowcount")
                continue
            if l.startswith("-- error:"):
                expectation_count += 1
                expectation_kinds.append("error")
                continue
            if l == "-- ok":
                expectation_count += 1
                expectation_kinds.append("ok")
                continue
            if l.startswith("-- concurrent:"):
                concurrent = True
                continue
            if l.startswith("-- tag:"):
                tags.append(l.split(":", 1)[1].strip())
                continue
            if any(l.startswith(prefix) for prefix in ("-- setup:", "-- setup?:", "-- teardown:", "-- bind:", "-- verify:")):
                continue
            if l.startswith("--") and is_directive(l):
                errors.append(f"{path.name}:{i}: case {name!r}: unknown/directly misplaced directive {l!r}")
                continue
            sql_lines.append(raw_inner.rstrip())

        if not end_seen:
            errors.append(f"{path.name}:{case_line_no}: case {name!r}: missing -- end")
        if expectation_count != 1:
            errors.append(f"{path.name}:{case_line_no}: case {name!r}: expected exactly one expectation, found {expectation_count}")
        if not "\n".join(sql_lines).strip().strip(";"):
            errors.append(f"{path.name}:{case_line_no}: case {name!r}: empty SQL body")
        expected_ref = f"sybil:{path.stem}::{name}"
        if provenance != expected_ref:
            errors.append(f"{path.name}:{case_line_no}: case {name!r}: provenance {provenance!r}, expected {expected_ref!r}")
        cases.append({
            "name": name,
            "line": case_line_no,
            "expectation_count": expectation_count,
            "expectation_kind": expectation_kinds[0] if len(expectation_kinds) == 1 else None,
            "provenance": provenance,
            "concurrent": concurrent,
            "version_notes": version_notes,
            "tags": tags,
        })
    return {"path": path, "fixtures": fixtures, "cases": cases}


def directive_sqls(path: Path) -> list[tuple[int, str, str]]:
    """Return (line, directive, sql) for single-line SQL-bearing directives."""
    out = []
    for no, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
        m = re.match(r"^(-- (?:fixture|setup\?|setup|teardown|verify|concurrent):\s*)(.*)$", line.strip())
        if m:
            out.append((no, m.group(1).strip(), m.group(2)))
    return out


def validate() -> tuple[bool, list[str], dict]:
    errors: list[str] = []
    if not DST.exists():
        return False, [f"destination directory does not exist: {DST}"], {}

    manifest_path = DST / "manifest.json"
    if not manifest_path.exists():
        errors.append("manifest.json is missing")
        return False, errors, {}
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))

    sql_files = sorted(p for p in DST.glob("*.sql") if p.name != "_fixture.sql")
    groups = [parse_group(p, errors) for p in sql_files]
    output_refs: dict[str, tuple[str, str]] = {}
    total_output_cases = 0
    for group in groups:
        total_output_cases += len(group["cases"])
        for case in group["cases"]:
            ref = case["provenance"] or f"<missing>:{case['name']}"
            if ref in output_refs:
                errors.append(f"duplicate provenance key across output files: {ref}")
            output_refs[ref] = (group["path"].name, case["name"])

    # Fixture/scaffolding directives must not retain the PostgreSQL-only shapes
    # that the conversion was required to neutralize. Comments are ignored.
    forbidden = [
        (re.compile(r"\bIF\s+NOT\s+EXISTS\b", re.I), "IF NOT EXISTS"),
        (re.compile(r"\bgenerate_series\b", re.I), "generate_series"),
        (re.compile(r"\bpg_sleep\b|\bpg_catalog\b", re.I), "pg_catalog/pg_sleep"),
        (re.compile(r"\bCREATE\s+SCHEMA\b", re.I), "CREATE SCHEMA"),
        (re.compile(r"\bpublic\.corpus_shared_ref\b", re.I), "public.corpus_shared_ref"),
        (re.compile(r"\bREFRESH\s+MATERIALIZED\s+VIEW\b", re.I), "PostgreSQL REFRESH MATERIALIZED VIEW"),
        (re.compile(r"\btimestamptz\b", re.I), "timestamptz"),
        (re.compile(r"\bTEXT\b", re.I), "TEXT type"),
        (re.compile(r"\bBYTEA\b|\bBIGINT\b", re.I), "BYTEA/BIGINT"),
    ]
    for path in sql_files:
        for no, directive, sql in directive_sqls(path):
            # Type-name checks apply to SQL syntax, not to string payloads such
            # as 'long text body'. Blank out single-quoted literals first.
            scan_sql = re.sub(r"'(?:''|[^'])*'", "''", sql)
            for rx, label in forbidden:
                if rx.search(scan_sql):
                    errors.append(f"{path.name}:{no}: {directive} retains forbidden PostgreSQL construct {label}: {sql}")

    baseline = DST / "_fixture.sql"
    if not baseline.exists():
        errors.append("_fixture.sql is missing")
    else:
        b = baseline.read_text(encoding="utf-8")
        required_baseline = [
            "CREATE TABLE teams (id NUMBER PRIMARY KEY, name VARCHAR2(255) NOT NULL);",
            "INSERT INTO teams (id, name) VALUES (1, 'Engineering');",
            "INSERT INTO teams (id, name) VALUES (2, 'Sales');",
            "INSERT INTO teams (id, name) VALUES (3, 'Marketing');",
            "INSERT INTO people (id, name, team_id) VALUES (1, 'Ada', 1);",
            "INSERT INTO people (id, name, team_id) VALUES (2, 'Grace', 1);",
            "INSERT INTO people (id, name, team_id) VALUES (3, 'Linus', 2);",
            "INSERT INTO people (id, name, team_id) VALUES (4, 'Margaret', NULL);",
        ]
        for needle in required_baseline:
            if needle not in b:
                errors.append(f"_fixture.sql missing baseline statement: {needle}")

    cases = manifest.get("cases", [])
    totals = manifest.get("totals", {})
    if len(cases) != 729:
        errors.append(f"manifest has {len(cases)} case entries, expected 729")
    if totals.get("source_cases") != 729:
        errors.append(f"manifest source_cases is {totals.get('source_cases')}, expected 729")
    ported_entries = [c for c in cases if c.get("ported")]
    excluded_entries = [c for c in cases if c.get("disposition") == "excluded"]
    corrected_entries = [c for c in cases if c.get("disposition") == "corrected"]
    as_authored_entries = [c for c in cases if c.get("disposition") == "ported"]
    if totals.get("ported_cases_in_destination") != len(ported_entries):
        errors.append("manifest ported_cases_in_destination does not match case entries")
    if totals.get("excluded_cases_omitted_from_destination") != len(excluded_entries):
        errors.append("manifest excluded count does not match case entries")
    if totals.get("corrected_cases_in_destination") != len(corrected_entries):
        errors.append("manifest corrected count does not match case entries")
    if totals.get("ported_as_authored_cases") != len(as_authored_entries):
        errors.append("manifest as-authored count does not match case entries")
    if len(ported_entries) + len(excluded_entries) != 729:
        errors.append(f"ported+excluded is {len(ported_entries) + len(excluded_entries)}, expected 729")
    if not totals.get("reconciles_to_source_cases"):
        errors.append("manifest reconciles_to_source_cases is false")
    if len(ported_entries) != total_output_cases:
        errors.append(f"output contains {total_output_cases} cases but manifest marks {len(ported_entries)} ported")

    manifest_refs = {c.get("source_ref") for c in ported_entries}
    output_ref_set = set(output_refs)
    missing_in_output = sorted(manifest_refs - output_ref_set)
    extra_in_output = sorted(output_ref_set - manifest_refs)
    if missing_in_output:
        errors.append(f"manifest marks cases ported but output is missing them: {missing_in_output[:8]}")
    if extra_in_output:
        errors.append(f"output has cases not marked ported in manifest: {extra_in_output[:8]}")

    source_case_count = sum(p.read_text(encoding="utf-8").count("-- case:") for p in SRC.glob("*.sql"))
    if source_case_count != 729:
        errors.append(f"source corpus count changed/unreadable: {source_case_count}, expected 729")

    for c in cases:
        ref = c.get("source_ref", "<missing ref>")
        if c.get("disposition") == "excluded" and not c.get("exclusion_reason"):
            errors.append(f"{ref}: excluded without a reason")
        if c.get("disposition") == "corrected" and not c.get("corrections"):
            errors.append(f"{ref}: corrected without correction notes")
        if c.get("disposition") not in {"ported", "corrected", "excluded"}:
            errors.append(f"{ref}: invalid disposition {c.get('disposition')!r}")

    # The source fixture inventory is 68 directives. The manifest additionally
    # records removal of the one # requires-pg marker as a conversion note.
    actual_fixture_records = [f for f in manifest.get("fixture_conversions", []) if not f.get("source", "").startswith("# requires-pg:")]
    if len(actual_fixture_records) != 68:
        errors.append(f"manifest has {len(actual_fixture_records)} fixture conversion records, expected 68")

    stats = {
        "sql_files": len(sql_files),
        "output_cases": total_output_cases,
        "manifest_cases": len(cases),
        "ported": len(ported_entries),
        "ported_as_authored": len(as_authored_entries),
        "corrected": len(corrected_entries),
        "excluded": len(excluded_entries),
        "fixture_records": len(actual_fixture_records),
    }
    return not errors, errors, stats


if __name__ == "__main__":
    ok, errors, stats = validate()
    print("corpus validator statistics:")
    for k, v in stats.items():
        print(f"  {k}: {v}")
    if ok:
        print("PASS: all ported cases parse structurally; provenance, fixture conversion, and manifest totals reconcile")
        sys.exit(0)
    print(f"FAIL: {len(errors)} validation error(s)")
    for error in errors[:100]:
        print("  " + error)
    if len(errors) > 100:
        print(f"  ... {len(errors) - 100} more")
    sys.exit(1)

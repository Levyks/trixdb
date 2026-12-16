#!/usr/bin/env python3
"""Self-test for review/roadmap/inventory.py and the shared fixtures.

Runs the validator on the positive fixture, both required negative fixture
directories, and a set of in-memory mutations covering every mandatory
validation rule (duplicates, missing families/sections, missing cases,
unreachable source surfaces, empty/forged evidence, revision mismatch,
disposition justification and profile mismatch).
"""
from __future__ import annotations

import copy
import json
import subprocess
import sys
import tempfile
from pathlib import Path

sys.dont_write_bytecode = True

ROOT = Path(__file__).resolve().parents[2]
VALIDATOR = Path(__file__).resolve().parent / "inventory.py"
SCHEMA = ROOT / "crates/trixdb-difftest/inventory/schema.json"
FIXTURES = ROOT / "review/roadmap/fixtures/inventory"
POSITIVE = FIXTURES / "positive"


def invoke(root: Path, inventory: Path, corpus: Path) -> tuple[int, str]:
    cmd = [
        sys.executable, "-B", str(VALIDATOR), "check",
        "--root", str(root),
        "--schema", str(SCHEMA),
        "--corpus", str(corpus),
        "--inventory", str(inventory),
    ]
    proc = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", errors="replace")
    return proc.returncode, proc.stdout + proc.stderr


def invoke_root(root: Path) -> tuple[int, str]:
    """Run the integrated default check for a root-layout fixture."""
    cmd = [
        sys.executable, "-B", str(VALIDATOR), "check",
        "--root", str(root),
        "--schema", str(SCHEMA),
    ]
    proc = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8", errors="replace")
    return proc.returncode, proc.stdout + proc.stderr


def load_positive() -> dict:
    return json.loads((POSITIVE / "inventory.json").read_text(encoding="utf-8"))


def run_mutation(label: str, mutate, expected: str) -> bool:
    data = load_positive()
    mutate(data)
    with tempfile.TemporaryDirectory(prefix="trixdb-inventory-selftest-") as td:
        path = Path(td) / "inventory.json"
        path.write_text(json.dumps(data, indent=2), encoding="utf-8")
        code, output = invoke(POSITIVE, path, POSITIVE / "corpus")
    if code == 0:
        print(f"FAIL selftest::{label}: validator unexpectedly passed")
        return False
    if expected not in output:
        print(f"FAIL selftest::{label}: expected error containing {expected!r}, got:\n{output}")
        return False
    print(f"ok   selftest::{label}: rejected ({expected})")
    return True


def remove_family(data: dict, family: str) -> None:
    removed = {e["id"] for e in data["entries"] if e["family"] == family}
    data["entries"] = [e for e in data["entries"] if e["family"] != family]
    for surface in data["source_inventory"]:
        surface["entry_ids"] = [i for i in surface["entry_ids"] if i not in removed]
    first = data["entries"][0]["id"]
    for surface in data["source_inventory"]:
        if not surface["entry_ids"]:
            surface["entry_ids"] = [first]


def main() -> int:
    checks: list[bool] = []

    # Positive fixture must pass.
    code, out = invoke(POSITIVE, POSITIVE / "inventory.json", POSITIVE / "corpus")
    if code == 0 and "OK" in out:
        print("ok   fixture::positive passes")
        checks.append(True)
    else:
        print(f"FAIL fixture::positive did not pass:\n{out}")
        checks.append(False)

    # Required on-disk negative fixtures must fail.
    for name, expected in [
        ("negative_removed_feature", "corpus case `probe_fixture::feature` is not imported"),
        ("negative_ignored_clause", "parsed_ignored"),
        ("negative_missing_family", "missing family `OR13`"),
        ("negative_missing_profile", "required profile `oracle-23free` is missing"),
    ]:
        fixture = FIXTURES / name
        code, out = invoke(fixture, fixture / "inventory.json", fixture / "corpus")
        if code != 0 and expected in out:
            print(f"ok   fixture::{name} fails ({expected})")
            checks.append(True)
        else:
            print(f"FAIL fixture::{name}: code={code}, expected {expected!r}:\n{out}")
            checks.append(False)

    # Integrated default check requires both production records.
    code, out = invoke_root(FIXTURES / "positive_integrated")
    if code == 0 and "OK" in out and "oracle.json" in out and "mysql.json" in out:
        print("ok   fixture::positive_integrated passes both records")
        checks.append(True)
    else:
        print(f"FAIL fixture::positive_integrated did not pass:\n{out}")
        checks.append(False)
    for name, expected in [
        ("integrated_missing_mysql", "required inventory record `mysql.json` is missing"),
        ("integrated_missing_oracle", "required inventory record `oracle.json` is missing"),
    ]:
        fixture = FIXTURES / name
        code, out = invoke_root(fixture)
        if code != 0 and expected in out:
            print(f"ok   fixture::{name} fails ({expected})")
            checks.append(True)
        else:
            print(f"FAIL fixture::{name}: code={code}, expected {expected!r}:\n{out}")
            checks.append(False)

    # Mutation rules beyond the two fixture directories.
    checks.append(run_mutation(
        "duplicate_id",
        lambda d: d["entries"][1].__setitem__("id", d["entries"][0]["id"]),
        "duplicate entry id",
    ))
    checks.append(run_mutation(
        "removed_family",
        lambda d: remove_family(d, "OR30"),
        "missing family `OR30`",
    ))
    checks.append(run_mutation(
        "unassigned_manual_section",
        lambda d: d["manual_sections"].append({
            "id": "oracle-11g/unassigned",
            "profile": "oracle-11g",
            "title": "Unassigned section",
            "url": "https://example.invalid/unassigned",
        }),
        "manual section `oracle-11g/unassigned` is unassigned",
    ))
    checks.append(run_mutation(
        "missing_case_id",
        lambda d: d["entries"][1]["case_ids"].append("probe_fixture::does_not_exist"),
        "does not exist in the oracle corpus",
    ))
    checks.append(run_mutation(
        "zero_case_flag_mismatch",
        lambda d: d["entries"][1].__setitem__("case_ids", []),
        "zero_case=False",
    ))
    checks.append(run_mutation(
        "missing_source_symbol",
        lambda d: d["entries"][1]["implementation_trace"][0].__setitem__(
            "ref", "src/fixture.rs#missing_symbol"
        ),
        "is not present in src/fixture.rs",
    ))

    def ref_verified(d: dict) -> dict:
        return next(e for e in d["entries"] if e["state"] == "Reference verified")

    checks.append(run_mutation(
        "reference_verified_zero_observations",
        lambda d: ref_verified(d)["evidence"][0].__setitem__("observations", []),
        "zero observations",
    ))
    checks.append(run_mutation(
        "incompatible_evidence_revision",
        lambda d: ref_verified(d)["evidence"][0].__setitem__(
            "implementation_revision", "some-other-binary"
        ),
        "incompatible evidence revision",
    ))
    checks.append(run_mutation(
        "incompatible_manifest_revision",
        lambda d: ref_verified(d)["evidence"][0].__setitem__(
            "evidence_manifest_revision", "some-other-manifest"
        ),
        "incompatible evidence manifest revision",
    ))
    checks.append(run_mutation(
        "checksum_mismatch",
        lambda d: ref_verified(d)["evidence"][0].__setitem__(
            "checksum", "sha256:" + "0" * 64
        ),
        "checksum does not match artifact",
    ))
    checks.append(run_mutation(
        "reference_verified_without_live_profile",
        lambda d: d["profiles"]["oracle-23free"]["reference"].update({
            "status": "unavailable",
            "blockers": ["no live reference"],
        }),
        "profile `oracle-23free` reference status is 'unavailable'",
    ))
    checks.append(run_mutation(
        "claimed_implemented_no_consumer_no_case",
        lambda d: d["entries"][1].update({
            "state": "Implemented",
            "case_ids": [],
            "zero_case": True,
            "implementation_trace": [
                {"kind": "parser", "ref": "src/fixture.rs#main", "note": "parsed"}
            ],
        }),
        "requires a reachable `callsite` trace item",
    ))
    checks.append(run_mutation(
        "parsed_clause_ignored_claimed_implemented",
        lambda d: d["entries"][1].update({
            "state": "Implemented",
            "implementation_trace": [
                {"kind": "callsite", "ref": "src/fixture.rs#main", "note": "consumer"},
                {"kind": "parsed_ignored", "ref": "src/fixture.rs#main", "note": "ignored clause"},
            ],
        }),
        "incompatible with open trace `parsed_ignored`",
    ))
    checks.append(run_mutation(
        "unreachable_advertised_capability",
        lambda d: [s.__setitem__("reachable", False) for s in d["source_inventory"]],
        "unreachable advertised capability",
    ))
    checks.append(run_mutation(
        "disposition_without_justification",
        lambda d: d["entries"][1].__setitem__("disposition", "outside_boundary"),
        "requires disposition_justification",
    ))

    def bad_justification(d: dict) -> None:
        d["entries"][1]["disposition"] = "approved_divergence"
        d["entries"][1]["disposition_justification"] = {
            "reason": "fixture",
            "reference": "fixture",
            "user_visible_behavior": "fixture",
            "approval": "fixture",
            "rejection_tests": [],
        }

    checks.append(run_mutation(
        "disposition_empty_rejection_tests",
        bad_justification,
        "rejection_tests must be a non-empty string list",
    ))
    checks.append(run_mutation(
        "profile_mismatch",
        lambda d: d["entries"][1].__setitem__("profile", "mysql-8.4"),
        "profile 'mysql-8.4' is not declared",
    ))
    checks.append(run_mutation(
        "manual_section_profile_mismatch",
        lambda d: d["entries"][1].__setitem__("manual_section", "oracle-11g/manual"),
        "profile mismatch",
    ))
    checks.append(run_mutation(
        "missing_in_scope_family_disposition",
        lambda d: [e.__setitem__("disposition", "outside_boundary") for e in d["entries"]
                   if e["family"] == "OR30"],
        "has no in_scope entry",
    ))
    checks.append(run_mutation(
        "ledger_ref_undeclared",
        lambda d: d["entries"][1].__setitem__("ledger_refs", [{
            "file": "unknown.txt", "line": 1, "case_id": "probe_fixture::one"
        }]),
        "ledger source `unknown.txt` is not declared",
    ))

    passed = sum(checks)
    print(f"inventory selftest: {passed}/{len(checks)} checks passed")
    return 0 if all(checks) else 1


if __name__ == "__main__":
    sys.exit(main())

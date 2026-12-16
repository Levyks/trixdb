"""Mandatory ratchet baseline for graph-exceptions.json.

Default baseline = the committed history of the exceptions file (first-parent).
Every consecutive pair of committed versions, and the working tree against the
newest committed version, must satisfy the identity ratchet: no exception added,
no ceiling raised, no site growth.  This is robust for local linear commits: a
loosening commit cannot hide behind later commits, and nothing is trusted from
the working tree.  The only escape is an explicit, loudly printed reset: a
version whose `epoch` is higher than its predecessor's must carry a matching
`resets` entry with a reason (used once for the corrected-rules regeneration).
"""
from __future__ import annotations

import json
import subprocess
from pathlib import Path

from . import enforce


# Highest baseline epoch this code accepts. Raising it is a reviewed code change:
# a file that carries a higher epoch fails, whatever reason it gives.
# Epoch 5 was the hand-edited G08.C closure reset; epoch 6 reconciled the
# rules and exception set with the post-refactor workspace after that reset was
# deliberately reopened in 6adc06f. Epoch 7 records the consolidation of the
# legacy trixdb-sql package into trixdb-engine and the resulting exception path
# updates.
PERMITTED_EPOCH = 7

# Historical commits that deliberately lowered the epoch to reopen a ratchet.
# They are named explicitly so an ordinary epoch regression still fails.
HISTORICAL_REOPENS = {
    "6adc06f693c3f9c4236d39011c7b463a531ac093":
        "Restore the dependency-exception ratchet and reopen G08.C after the hand-edited epoch-5 file",
}


class BaselineError(Exception):
    pass


def _git(repo: Path, *args: str) -> str:
    try:
        p = subprocess.run(["git", "-C", str(repo), *args], capture_output=True, text=True, encoding="utf-8")
    except OSError as err:
        raise BaselineError(f"git unavailable: {err}")
    if p.returncode != 0:
        raise BaselineError(f"git {' '.join(args)} failed: {p.stderr.strip()[:300]}")
    return p.stdout


def _parse(text: str, what: str) -> dict:
    try:
        doc = json.loads(text)
        doc["exceptions"]
        return doc
    except (ValueError, KeyError, TypeError) as err:
        raise BaselineError(f"baseline {what} is not a valid exceptions document: {err}")


def at_ref(repo: Path, ref: str, rel: str) -> dict:
    return _parse(_git(repo, "show", f"{ref}:{rel}"), f"{ref}:{rel}")


def history(repo: Path, rel: str) -> list[tuple[str, dict]]:
    shas = _git(repo, "log", "--first-parent", "--reverse", "--format=%H", "--", rel).split()
    if not shas:
        raise BaselineError(f"{rel} has no committed history: commit it first (a baseline is mandatory)")
    return [(s, _parse(_git(repo, "show", f"{s}:{rel}"), f"{s}:{rel}")) for s in shas]


def check_chain(versions: list[tuple[str, dict]], working: dict, cats: set[str]) -> tuple[list[str], list[str]]:
    errors: list[str] = []
    notes: list[str] = []
    chain = versions + [("working-tree", working)]
    for sv, doc in chain:
        if doc.get("epoch", 1) > PERMITTED_EPOCH:
            errors.append(f"EPOCH {doc['epoch']} at {sv[:10]} exceeds the permitted epoch {PERMITTED_EPOCH}: "
                          "raising PERMITTED_EPOCH in review/roadmap/depgraph/baseline.py needs a reviewed code change")
    for (sa, a), (sb, b) in zip(chain, chain[1:]):
        if b.get("epoch", 1) < a.get("epoch", 1):
            reason = HISTORICAL_REOPENS.get(sb)
            if reason:
                notes.append(f"reviewed historical ratchet reopen at {sb[:10]}: {reason}")
                continue
            errors.append(f"BASELINE EPOCH REGRESSION from {a.get('epoch', 1)} to {b.get('epoch', 1)} at {sb[:10]}")
            continue
        if b.get("epoch", 1) > a.get("epoch", 1):
            reason = next((r.get("reason") for r in b.get("resets", []) if r.get("epoch") == b["epoch"]), None)
            if not reason:
                errors.append(f"BASELINE RESET to epoch {b['epoch']} at {sb[:10]} has no reason in `resets`")
            else:
                notes.append(f"baseline reset to epoch {b['epoch']} at {sb[:10]}: {reason}")
            continue
        if sb == "working-tree" and a == b:
            continue
        for err in enforce.ratchet_errors(b, a, cats):
            errors.append(f"{err} (step {sa[:10]} -> {sb[:10]})")
    return errors, notes

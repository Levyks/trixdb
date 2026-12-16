"""Read-only implementation audit for the post-f96a9e6 source pass. No Cargo."""

from functools import lru_cache
from pathlib import Path
import re
import subprocess
import sys
import tomllib

from audit_progress import RESULTS, audit


ROOT = RESULTS.parents[2]
BASE = "f96a9e629dd350f586443f253d62c4a8c6ee783b"
RECORDS = ("RECOVERY-G04.md", "THROUGH-G20.md")
CONSUMERS = ("trixdb", "trixdb-server-mysql", "trixdb-server-tns")
OWNERS = {"trixdb-" + name for name in (
    "engine", "dialect-oracle", "dialect-mysql", "planner", "executor", "rowstore",
    "catalog", "ir",
)}


@lru_cache(maxsize=None)
def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT, encoding="utf-8")


def snapshot(revision):
    return [git("show", f"{revision}:review/architecture-v2/results/{name}") for name in RECORDS]


def structural_gaps():
    """A conservative inventory of local manifest edges and source references."""
    paths = git("ls-tree", "-r", "--name-only", "HEAD", "--", "crates").splitlines()
    graph = {}
    for manifest in paths:
        if not re.fullmatch(r"crates/[^/]+/Cargo.toml", manifest):
            continue
        doc = tomllib.loads(git("show", "HEAD:" + manifest))
        owner = doc["package"]["name"]
        deps = doc.get("dependencies", {})
        graph[owner] = set()
        for alias, spec in deps.items():
            target = spec.get("package", alias) if isinstance(spec, dict) else alias
            if target not in OWNERS:
                continue
            # Screen out manifest-only dependencies and simple forwarding exports.
            pattern = r"(^|[^[:alnum:]_])" + alias.replace("-", "_") + r"::"
            result = subprocess.run(
                ["git", "grep", "-q", "-E", "-e", pattern, "--and", "--not", "-e",
                 r"^[[:space:]]*(//|pub[[:space:]]+use[[:space:]])",
                 "HEAD", "--", manifest.removesuffix("Cargo.toml") + "src/"],
                cwd=ROOT, check=False,
            )
            if result.returncode == 0:
                graph[owner].add(target)
            elif result.returncode != 1:
                raise RuntimeError("git grep failed for " + target)
    for root in CONSUMERS:
        if "trixdb-engine" not in graph.get(root, ()):
            yield f"{root} lacks a direct engine dependency with a source reference"
    seen = set()
    work = ["trixdb-engine"]
    while work:
        node = work.pop()
        if node not in seen and node in graph:
            seen.add(node)
            work.extend(graph[node])
    if OWNERS - seen:
        yield "Unreached from engine: " + ", ".join(sorted(OWNERS - seen))


def source_claims(text, ids):
    issues = []
    seen = {}
    changed = set(git("diff", "--name-only", "--no-renames", "--diff-filter=AM",
                      BASE, "HEAD", "--", "crates", "bench").splitlines())
    commits = git("rev-list", BASE + "..HEAD").splitlines()
    for block in re.split(r"(?m)(?=^- \[)", text):
        key = re.match(r"^- \[x\] \*\*([^*]+)\*\*", block, re.I)
        if not key or key[1] not in ids:
            continue
        for field in ("Path", "Previous", "Witness"):
            line = re.search(r"(?m)^  - " + field + r" (.+)$", block)
            if line:
                detail = (field, line[1].strip())
                other = seen.setdefault(detail, key[1])
                if other != key[1]:
                    issues.append(f"{key[1]} repeats {field} from {other}")
        claim = re.search(
            r"(?m)^  - Review ([0-9a-f]{7,40}) SOURCE "
            r"((?:crates/[\w-]+|bench)/src/[\w./-]+\.rs) ([A-Za-z_]\w*)$", block)
        if not claim:
            issues.append(key[1] + " needs a SOURCE review line")
            continue
        sha, path, symbol = claim.groups()
        revisions = [rev for rev in commits if rev.startswith(sha)]
        if len(revisions) != 1 or path not in changed:
            issues.append(key[1] + " needs an integrated revision and changed production file")
            continue
        if path not in git("diff", "--name-only", "--no-renames", BASE, revisions[0],
                           "--", path).splitlines():
            issues.append(key[1] + " cites a revision before the file changed")
            continue
        if not re.search(r"\b" + symbol + r"\b", git("show", "HEAD:" + path)):
            issues.append(key[1] + " missing current symbol " + symbol + " in " + path)
    return issues


def main():
    if not (RESULTS / "THROUGH-G20.md").is_file():
        raise SystemExit("This audit reads retired work records. Use the complete tree at a7c570c.")
    original = set(audit(*snapshot(BASE))[0])
    records = [(RESULTS / name).read_text(encoding="utf-8") for name in RECORDS]
    accepted, remaining, rounds, issues = audit(*records)
    if len(original) != 18:
        raise ValueError("Unexpected baseline. Check the handoff revision.")
    new = set(accepted) - original
    issues.extend(source_claims("\n".join(records), new))
    gaps = list(structural_gaps())
    print(f"{len(accepted)}/70 recorded ({len(new)} new). Static screen only.")
    if remaining:
        print("Open:", " ".join(remaining))
    if rounds:
        print("Deferred to stabilization:", " ".join(rounds))
    for issue in issues + gaps:
        print(issue)
    if issues:
        return 2
    return int(bool(remaining or gaps))


if __name__ == "__main__":
    sys.exit(main())

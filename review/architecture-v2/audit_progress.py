"""Read the two Markdown work records. No builds, network or writes."""

from collections import Counter
from pathlib import Path
import re
import sys


RESULTS = Path(__file__).resolve().parent / "results"
OPENING = ["R1", *("3" + c for c in "ABCD"), *("4" + c for c in "ABCDE")]
GOALS = [
    f"G{goal:02}.{letter}"
    for goal, count in enumerate((3, 4, 4, 3, 3, 3, 4, 4, 3, 4, 3, 4, 4, 3, 4, 3), 5)
    for letter in "ABCD"[:count]
]
FINAL = ["F1", "F2", "F3", "F4"]
ROUNDS = ["G05", "G17", "G20"]
BOX = re.compile(r"^- \[([ xX])\] \*\*([^*]+)\*\* (.+)$")


def audit(opening, work):
    issues, remaining, accepted = [], [], []
    for text, expected in ((opening, OPENING), (work, GOALS + FINAL)):
        found = Counter()
        lines = text.splitlines()
        for i, line in enumerate(lines):
            if not line.startswith("- ["):
                continue
            match = BOX.fullmatch(line)
            if not match:
                issues.append(f"Malformed task: {line}")
                continue
            state, key, _ = match.groups()
            found[key] += 1
            if state == " ":
                remaining.append(key)
                continue
            evidence = []
            for detail in lines[i + 1:]:
                if not detail.startswith("  - "):
                    break
                evidence.append(detail[4:])
            missing = []
            for field in ("Path", "Previous", "Witness", "Review"):
                entries = [s[len(field) + 1:].strip() for s in evidence
                           if s.startswith(field + " ")]
                if len(entries) != 1 or not entries[0] or re.match(
                    r"(?i)^(?:pending|todo|tbd|\.\.\.|<)", entries[0]
                ):
                    missing.append(field)
                elif field == "Review" and not re.match(r"[0-9a-f]{7,40} .+", entries[0]):
                    missing.append("reviewed commit and reviewer")
            if missing:
                issues.append(f"{key} lacks {', '.join(missing)}")
            else:
                accepted.append(key)
        for key in sorted(set(expected) | found.keys()):
            if found[key] != int(key in expected):
                issues.append(f"Unexpected count for {key}: {found[key]}")
    pending = []
    for name in ROUNDS:
        rows = [s for s in work.splitlines() if s.startswith(f"- Run {name} ")]
        if len(rows) != 1:
            issues.append(f"Expected one run record for {name}")
        elif not re.fullmatch(r"- Run G\d\d PASS [0-9a-f]{7,40} .+", rows[0]):
            pending.append(name)
    return accepted, remaining, pending, issues


def main():
    if not (RESULTS / "THROUGH-G20.md").is_file():
        raise SystemExit("This audit reads retired work records. Use the complete tree at a7c570c.")
    accepted, remaining, pending, issues = audit(*(
        (RESULTS / name).read_text(encoding="utf-8")
        for name in ("RECOVERY-G04.md", "THROUGH-G20.md")
    ))
    print(f"{len(accepted)}/70 recorded with evidence. This checks documentation only.")
    if remaining:
        print("Open:", " ".join(remaining))
    if pending:
        print("Focused rounds still due:", " ".join(pending))
    for issue in issues:
        print(issue)
    if issues:
        return 2
    return 1 if remaining or pending else 0


if __name__ == "__main__":
    sys.exit(main())

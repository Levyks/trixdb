import json
import re
import sys
from pathlib import Path

root, inventory = Path(sys.argv[1]), Path(sys.argv[2])
data = json.loads(inventory.read_text(encoding="utf-8"))
for assembly in ("Microsoft.EntityFrameworkCore.Specification.Tests", "Microsoft.EntityFrameworkCore.Relational.Specification.Tests"):
    folder = "EFCore.Relational.Specification.Tests" if "Relational" in assembly else "EFCore.Specification.Tests"
    sources = list((root / "test" / folder).rglob("*.cs"))
    names = set()
    attributes = 0
    for source in sources:
        text = source.read_text(encoding="utf-8-sig")
        names.update(re.findall(r"\bclass\s+(\w+)", text))
        attributes += len(re.findall(r"\[(?:Fact|Theory|ConditionalFact|ConditionalTheory)\b", text))
    rows = [r for r in data["upstreamTypes"] if r["assembly"] == assembly]
    missing = [r["type"] for r in rows if re.split(r"[.+]", r["type"])[-1].split(chr(96))[0] not in names]
    print(json.dumps(dict(assembly=assembly, sourceFiles=len(sources), sourceTestAttributeOccurrences=attributes,
        reflectedTypes=len(rows), reflectedDeclaredMethods=sum(r["declaredTestMethods"] for r in rows),
        reflectedNamesMissingFromSource=missing)))
    if missing:
        sys.exit(1)

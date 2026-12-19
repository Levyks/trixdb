"""Generate provider fixtures from EF Core 10.0.4's MIT-licensed SQLite type fixtures.

Only fixture values are reused. The test classes inherit the original relational
specification tests without SQLite-specific test overrides.
"""
from pathlib import Path
import re
import subprocess
import sys

root = Path(sys.argv[1])
assert subprocess.check_output(["git", "-C", str(root), "rev-parse", "HEAD"], text=True).strip() == "9dae88ee8afe88ac03286758b568d628fe05e5c6"
blocks = []
for path in sorted((root / "test/EFCore.Sqlite.FunctionalTests/Types").glob("*Test.cs")):
    source = path.read_text(encoding="utf-8-sig")
    ns = re.search(r"namespace\s+([\w.]+);", source)
    if not ns:
        continue
    pattern = (r"public class (\w+)\((\w+)\.(\w+) fixture\)\s*:\s*"
               r"RelationalTypeTestBase<([^,]+),\s*\2\.\3>")
    for match in re.finditer(pattern, source):
        test, owner, fixture, clr = match.groups()
        assert test == owner
        start = re.search(r"public class " + fixture + r"\s*:\s*RelationalTypeFixtureBase<", source[match.end():])
        if not start:
            raise RuntimeError(f"Missing fixture: {fixture}")
        begin = match.end() + start.start()
        opening = source.index("{", begin)
        depth, end = 1, opening + 1
        while depth:
            depth += (source[end] == "{") - (source[end] == "}")
            end += 1
        declaration = source[begin:end].replace("SqliteTestStoreFactory.Instance", "TrixDB.SpecificationTests.TrixTestStoreFactory.Instance")
        blocks.append(f"namespace {ns[1]} {{\npublic class {test}({test}.{fixture} fixture) : RelationalTypeTestBase<{clr}, {test}.{fixture}>(fixture)\n{{\n    {declaration}\n}}\n}}")

if not blocks:
    raise RuntimeError("No type fixtures found")
Path(__file__).with_name("TypeSuites.g.cs").write_text(
    "// Generated from EF Core 10.0.4 type fixtures (MIT). See generate-type-suites.py.\n" + "\n".join(blocks) + "\n", encoding="utf-8")

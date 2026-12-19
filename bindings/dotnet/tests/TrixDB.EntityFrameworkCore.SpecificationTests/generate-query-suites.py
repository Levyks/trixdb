from pathlib import Path
import os, re, sys, subprocess
root=Path(sys.argv[1])
expected="9dae88ee8afe88ac03286758b568d628fe05e5c6"
assert subprocess.check_output(["git","-C",str(root),"rev-parse","HEAD"],text=True).strip()==expected
out=Path(os.environ.get("TRIXDB_GENERATED_OUT", Path(__file__).parent))
out.mkdir(parents=True, exist_ok=True)
sqlite=root/"test/EFCore.Sqlite.FunctionalTests/Query"
specs=[root/"test/EFCore.Relational.Specification.Tests",root/"test/EFCore.Specification.Tests"]
bases={}
for spec in specs:
    for f in spec.rglob("*.cs"):
        t=f.read_text(encoding="utf-8-sig")
        for m in re.finditer(r'\bclass\s+(\w+)(?:<[^>{}]+>)?\s*[:(;{]',t): bases[m[1]]=True
fixtures={}
pending=[]
for f in sqlite.rglob("*.cs"):
    t=f.read_text(encoding="utf-8-sig")
    m=re.search(r'^( *)(?:public class) (\w*Sqlite\w*Fixture)(<[^>]+>)?\s*:\s*([\w]+)(<[^>{;]+>)?(?:\s*,\s*([\w]+))?',t,re.M)
    if not m: continue
    # Other provider-specific overrides need an explicit implementation.
    body=t[m.end():]
    end=re.search(r'^'+m[1]+r'}',body,re.M)
    body=body[:end.start()] if end else body
    overrides=re.findall(r'(?:protected|public) override\s+[\w<>?]+\s+(\w+)',body)
    # Do not copy SQLite's model exclusions. Test the full shared model.
    if set(overrides)-{"TestStoreFactory","ContextType","OnModelCreating"}: continue
    if "ContextType" in overrides and not m[2].startswith("NorthwindQuery"): continue
    ns=re.search(r'namespace\s+([\w.]+);',t)
    if not ns: continue
    name=m[2]; generic=m[3] or ""; base=m[4]+(m[5] or "")
    iface=m[6]
    if iface and iface!="ITestSqlLoggerFactory": continue
    pending.append((name,ns[1],generic,base,iface,m[4],"TestStoreFactory" in overrides))
while pending:
    remaining=[]
    for name,ns,generic,base,iface,parent,owns_factory in pending:
        if owns_factory or parent in fixtures:
            fixtures[name]=(ns,generic,base,iface)
        else:
            remaining.append((name,ns,generic,base,iface,parent,owns_factory))
    if len(remaining)==len(pending): break
    pending=remaining
def ren(s): return s.replace("Sqlite","Trix")
blocks=[]
for name,(ns,generic,base,iface) in sorted(fixtures.items()):
    nested={"FunkyDataQueryFixtureBase":"FunkyDataQueryTestBase", "Ef6GroupByFixtureBase":"Ef6GroupByTestBase",
            "NullKeysFixtureBase":"NullKeysTestBase", "OneToOneQueryFixtureBase":"IncludeOneToOneTestBase"}
    if base in nested:
        base=f"{nested[base]}<{ren(name)}>.{base}"
    impl=" , ITestSqlLoggerFactory" if iface else ""
    prop="\n    public TestSqlLoggerFactory TestSqlLoggerFactory => (TestSqlLoggerFactory)ListLoggerFactory;" if iface else ""
    blocks.append(f"namespace {ns} {{\npublic class {ren(name)}{generic} : {ren(base)}{impl}\n" + ("    where TModelCustomizer : ITestModelCustomizer, new()\n" if generic=="<TModelCustomizer>" else "") + "{\n    protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;"+prop+"\n}\n}")
(out/"QueryFixtures.g.cs").write_text("// Generated from the EF Core 10.0.4 SQLite fixture declarations (MIT). See generate-query-suites.py.\n"+"\n".join(blocks)+"\n")
tests={}
for f in sqlite.rglob("*Test.cs"):
    t=f.read_text(encoding="utf-8-sig")
    ns=re.search(r'namespace\s+([\w.]+);',t)
    if not ns: continue
    for m in re.finditer(r'^public class (\w+SqliteTest)\s*(?:\([^{}\n]*\))?\s*:\s*(\w+)(<[^;{}]+?>)?(?:\([^{}\n]*\))?\s*(?=[{;])',t,re.M):
        name,base,args=m.groups(); args=args or ""
        # These suites require provider-specific seed hooks. Keep them visible as
        # unwired in the inventory until their seed implementations exist.
        if base in {"AdHocJsonQueryRelationalTestBase", "AdHocMiscellaneousQueryRelationalTestBase",
                    "AdHocQuerySplittingQueryTestBase", "NonSharedPrimitiveCollectionsQueryRelationalTestBase"}: continue
        # SQLite nests some fixtures in the test class. Our generated fixtures
        # are top-level and retain the same fixture type.
        args=re.sub(r'\b\w+SqliteTest\.(?=\w+SqliteFixture)', '', args)
        if "." in args: continue
        if args and not any(re.search(r'\b'+re.escape(x)+r'\b',args) for x in fixtures) and "NonSharedFixture" not in args: continue
        if not args and base not in bases: continue
        # Only single fixture generic arguments; test-specific nested fixtures are excluded.
        fixture=ren(args[1:-1]) if args else ""
        head=t[m.start():m.start()+1600]
        constructor=re.search(r'(?:\bbase|\w+Base(?:<[^;{}]+>)?)\((fixture(?:,\s*testOutputHelper)?)\)',head)
        needs_output=bool(constructor and "testOutputHelper" in constructor[1])
        if not fixture and constructor: fixture="NonSharedFixture"
        ctor=(f"({fixture} fixture" + (", ITestOutputHelper testOutputHelper" if needs_output else "") + ")") if fixture else ""
        call=("(fixture, testOutputHelper)" if needs_output else "(fixture)") if fixture else ""
        body = ""
        if re.search(r'^    protected override ITestStoreFactory TestStoreFactory',t,re.M):
            body += "protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;"
        elif base in ("AdHocPrecompiledQueryRelationalTestBase", "EntitySplittingQueryTestBase", "OperatorsProceduralQueryTestBase"):
            body += "protected override ITestStoreFactory TestStoreFactory => TrixDB.SpecificationTests.TrixTestStoreFactory.Instance;"
        if base == "AdHocPrecompiledQueryRelationalTestBase":
            body += "protected override PrecompiledQueryTestHelpers PrecompiledQueryTestHelpers => TrixDB.SpecificationTests.TrixPrecompiledQueryHelpers.Instance;"
        if base in ("FromSqlQueryTestBase", "NorthwindSqlQueryTestBase", "SqlQueryTestBase"):
            body += "protected override DbParameter CreateDbParameter(string name, object value) => new TrixDB.TrixDbParameter { ParameterName = name, Value = value };"
        if base == "NorthwindDbFunctionsQueryRelationalTestBase":
            body += 'protected override string CaseInsensitiveCollation => "utf8mb4_general_ci"; protected override string CaseSensitiveCollation => "utf8mb4_bin";'
        if base == "NullSemanticsQueryTestBase":
            body += """protected override Microsoft.EntityFrameworkCore.TestModels.NullSemanticsModel.NullSemanticsContext CreateContext(bool useRelationalNulls = false) {
                var options = new DbContextOptionsBuilder(Fixture.CreateOptions());
                if (useRelationalNulls) {
                    var extension = options.Options.FindExtension<TrixDB.EntityFrameworkCore.TrixDbOptionsExtension>();
                    ((IDbContextOptionsBuilderInfrastructure)options).AddOrUpdateExtension((TrixDB.EntityFrameworkCore.TrixDbOptionsExtension)extension.WithUseRelationalNulls(true));
                }
                var context = new Microsoft.EntityFrameworkCore.TestModels.NullSemanticsModel.NullSemanticsContext(options.Options);
                context.ChangeTracker.QueryTrackingBehavior = QueryTrackingBehavior.NoTracking;
                return context;
            }"""
        tests[(ns[1],name)]=f"namespace {ns[1]} {{ public class {ren(name)}{ctor} : {base}{ren(args)}{call} {{ {body} }} }}"
(out/"QuerySuites.g.cs").write_text("// Generated from EF Core 10.0.4 SQLite suite declarations (MIT). No SQL assertions are copied.\n"+"\n".join(tests.values())+"\n")
print(f"Generated {len(fixtures)} fixtures and {len(tests)} query suites")



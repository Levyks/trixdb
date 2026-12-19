using System.Reflection;
using System.Text.Json;
using Microsoft.EntityFrameworkCore;
using Microsoft.EntityFrameworkCore.TestUtilities;
using TrixDB.SpecificationTests;
using Xunit;

static Type Definition(Type t) => t.IsGenericType ? t.GetGenericTypeDefinition() : t;
static bool IsTest(MethodInfo m) => m.GetCustomAttributes(inherit: true).Any(a => a is FactAttribute);
static IEnumerable<Type> Ancestors(Type t)
{
    for (Type? c = t.BaseType; c != null; c = c.BaseType) yield return Definition(c);
}
static string MethodKey(MethodInfo method)
{
    var definition = method.GetBaseDefinition();
    return $"{definition.Module.ModuleVersionId}:{definition.MetadataToken}";
}

var assemblies = new[] { typeof(DbContext).Assembly, typeof(RelationalTestStore).Assembly,
    typeof(SharedStoreFixtureBase<>).Assembly };
var specAssemblies = assemblies.Where(a => a.GetName().Name!.EndsWith("Specification.Tests")).Distinct();
var provider = typeof(TrixTestStore).Assembly;
var wired = provider.GetExportedTypes().Where(t => t.IsClass && !t.IsAbstract && t.Name.EndsWith("Test") && t.GetMethods(BindingFlags.Public | BindingFlags.Instance).Any(IsTest))
    .Select(t => (Type: t, Bases: Ancestors(t).ToHashSet())).Where(t => t.Bases.Any(b => specAssemblies.Contains(b.Assembly))).ToArray();
var rows = new List<object>();
var totalDeclared = 0;
var upstreamMethods = new Dictionary<string, MethodInfo>();
foreach (var assembly in specAssemblies)
foreach (var t in assembly.GetExportedTypes().Where(t => t.IsClass).OrderBy(t => t.FullName))
{
    var declared = t.GetMethods(BindingFlags.Public | BindingFlags.Instance | BindingFlags.DeclaredOnly).Where(IsTest).ToArray();
    var inherited = t.GetMethods(BindingFlags.Public | BindingFlags.Instance).Where(IsTest).ToArray();
    if (inherited.Length == 0) continue;
    foreach (var method in inherited)
        upstreamMethods.TryAdd(MethodKey(method), method.GetBaseDefinition());
    totalDeclared += declared.Length;
    var bindings = wired.Where(w => w.Bases.Contains(Definition(t))).Select(w => w.Type.FullName).Order().ToArray();
    rows.Add(new { assembly = assembly.GetName().Name, type = t.FullName, abstractType = t.IsAbstract,
        generic = t.ContainsGenericParameters, declaredTestMethods = declared.Length,
        inheritedTestMethods = inherited.Length, bindings });
}
var suites = wired.Select(w => new { type = w.Type.FullName,
    testMethods = w.Type.GetMethods(BindingFlags.Public | BindingFlags.Instance).Count(IsTest),
    specificationBases = w.Bases.Where(b => specAssemblies.Contains(b.Assembly)).Select(b => b.FullName).Order() }).OrderBy(w => w.type);
var coveredMethods = wired.SelectMany(w => w.Type.GetMethods(BindingFlags.Public | BindingFlags.Instance))
    .Where(IsTest).Select(MethodKey).ToHashSet();
var uncoveredMethods = upstreamMethods.Where(p => !coveredMethods.Contains(p.Key))
    .GroupBy(p => Definition(p.Value.DeclaringType!).FullName)
    .Select(g => new { type = g.Key, methods = g.Select(p => p.Value.Name).Order() }).OrderBy(g => g.type).ToArray();
var report = new { version = "10.0.4", note = "Method counts are reflection counts, not xUnit test-case counts. Base types overlap by inheritance.",
    upstreamTypesWithTests = rows.Count, upstreamDeclaredTestMethods = totalDeclared, providerBindings = wired.Length,
    uniqueUpstreamTestMethods = upstreamMethods.Count, coveredUniqueTestMethods = upstreamMethods.Keys.Count(coveredMethods.Contains),
    uncoveredMethods,
    upstreamTypes = rows, bindings = suites };
var json = JsonSerializer.Serialize(report, new JsonSerializerOptions { WriteIndented = true });
if (args.Length == 1) File.WriteAllText(args[0], json); else Console.WriteLine(json);

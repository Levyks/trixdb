using Microsoft.CodeAnalysis;
using TrixDB.EntityFrameworkCore;

namespace TrixDB.SpecificationTests;

public sealed class TrixPrecompiledQueryHelpers : PrecompiledQueryTestHelpers
{
    public static TrixPrecompiledQueryHelpers Instance { get; } = new();
    protected override IEnumerable<MetadataReference> BuildProviderMetadataReferences()
    {
        yield return MetadataReference.CreateFromFile(typeof(TrixDbOptionsExtension).Assembly.Location);
        yield return MetadataReference.CreateFromFile(typeof(TrixPrecompiledQueryHelpers).Assembly.Location);
    }
}

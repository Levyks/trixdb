using TrixDB.SpecificationTests;

namespace Microsoft.EntityFrameworkCore.ModelBuilding;

// Inherit the relational specifications for both generic and non-generic builders.
public class TrixModelBuilderSuites : RelationalModelBuilderTest
{
    public class TrixModelBuilderFixture : RelationalModelBuilderFixture
    {
        public override TestHelpers TestHelpers => TrixTestHelpers.Instance;
    }

    public class NonRelationshipTrixTest(TrixModelBuilderFixture fixture)
        : RelationalNonRelationshipTestBase(fixture), IClassFixture<TrixModelBuilderFixture>
    {
        protected override TestModelBuilder CreateModelBuilder(Action<ModelConfigurationBuilder>? configure)
            => new NonGenericTestModelBuilder(Fixture, configure);
    }
    public class ComplexTypeTrixTest(TrixModelBuilderFixture fixture)
        : RelationalComplexTypeTestBase(fixture), IClassFixture<TrixModelBuilderFixture>
    {
        protected override TestModelBuilder CreateModelBuilder(Action<ModelConfigurationBuilder>? configure)
            => new NonGenericTestModelBuilder(Fixture, configure);
    }
    public class ComplexCollectionTrixTest(TrixModelBuilderFixture fixture)
        : RelationalComplexCollectionTestBase(fixture), IClassFixture<TrixModelBuilderFixture>
    {
        protected override TestModelBuilder CreateModelBuilder(Action<ModelConfigurationBuilder>? configure)
            => new NonGenericTestModelBuilder(Fixture, configure);
    }
    public class InheritanceTrixTest(TrixModelBuilderFixture fixture)
        : RelationalInheritanceTestBase(fixture), IClassFixture<TrixModelBuilderFixture>
    {
        protected override TestModelBuilder CreateModelBuilder(Action<ModelConfigurationBuilder>? configure)
            => new NonGenericTestModelBuilder(Fixture, configure);
    }
    public class OneToManyTrixTest(TrixModelBuilderFixture fixture)
        : RelationalOneToManyTestBase(fixture), IClassFixture<TrixModelBuilderFixture>
    {
        protected override TestModelBuilder CreateModelBuilder(Action<ModelConfigurationBuilder>? configure)
            => new NonGenericTestModelBuilder(Fixture, configure);
    }
    public class ManyToOneTrixTest(TrixModelBuilderFixture fixture)
        : RelationalManyToOneTestBase(fixture), IClassFixture<TrixModelBuilderFixture>
    {
        protected override TestModelBuilder CreateModelBuilder(Action<ModelConfigurationBuilder>? configure)
            => new NonGenericTestModelBuilder(Fixture, configure);
    }
    public class OneToOneTrixTest(TrixModelBuilderFixture fixture)
        : RelationalOneToOneTestBase(fixture), IClassFixture<TrixModelBuilderFixture>
    {
        protected override TestModelBuilder CreateModelBuilder(Action<ModelConfigurationBuilder>? configure)
            => new NonGenericTestModelBuilder(Fixture, configure);
    }
    public class ManyToManyTrixTest(TrixModelBuilderFixture fixture)
        : RelationalManyToManyTestBase(fixture), IClassFixture<TrixModelBuilderFixture>
    {
        protected override TestModelBuilder CreateModelBuilder(Action<ModelConfigurationBuilder>? configure)
            => new NonGenericTestModelBuilder(Fixture, configure);
    }
    public class OwnedTypesTrixTest(TrixModelBuilderFixture fixture)
        : RelationalOwnedTypesTestBase(fixture), IClassFixture<TrixModelBuilderFixture>
    {
        protected override TestModelBuilder CreateModelBuilder(Action<ModelConfigurationBuilder>? configure)
            => new NonGenericTestModelBuilder(Fixture, configure);
    }
}

public class TrixGenericModelBuilderSuites : ModelBuilderTest
{
    public class NonRelationshipGenericTrixTest(TrixModelBuilderSuites.TrixModelBuilderFixture fixture)
        : TrixModelBuilderSuites.NonRelationshipTrixTest(fixture)
    {
        protected override TestModelBuilder CreateModelBuilder(Action<ModelConfigurationBuilder>? configure)
            => new GenericTestModelBuilder(Fixture, configure);
    }
    public class ComplexTypeGenericTrixTest(TrixModelBuilderSuites.TrixModelBuilderFixture fixture)
        : TrixModelBuilderSuites.ComplexTypeTrixTest(fixture)
    {
        protected override TestModelBuilder CreateModelBuilder(Action<ModelConfigurationBuilder>? configure)
            => new GenericTestModelBuilder(Fixture, configure);
    }
    public class ComplexCollectionGenericTrixTest(TrixModelBuilderSuites.TrixModelBuilderFixture fixture)
        : TrixModelBuilderSuites.ComplexCollectionTrixTest(fixture)
    {
        protected override TestModelBuilder CreateModelBuilder(Action<ModelConfigurationBuilder>? configure)
            => new GenericTestModelBuilder(Fixture, configure);
    }
    public class InheritanceGenericTrixTest(TrixModelBuilderSuites.TrixModelBuilderFixture fixture)
        : TrixModelBuilderSuites.InheritanceTrixTest(fixture)
    {
        protected override TestModelBuilder CreateModelBuilder(Action<ModelConfigurationBuilder>? configure)
            => new GenericTestModelBuilder(Fixture, configure);
    }
    public class OneToManyGenericTrixTest(TrixModelBuilderSuites.TrixModelBuilderFixture fixture)
        : TrixModelBuilderSuites.OneToManyTrixTest(fixture)
    {
        protected override TestModelBuilder CreateModelBuilder(Action<ModelConfigurationBuilder>? configure)
            => new GenericTestModelBuilder(Fixture, configure);
    }
    public class ManyToOneGenericTrixTest(TrixModelBuilderSuites.TrixModelBuilderFixture fixture)
        : TrixModelBuilderSuites.ManyToOneTrixTest(fixture)
    {
        protected override TestModelBuilder CreateModelBuilder(Action<ModelConfigurationBuilder>? configure)
            => new GenericTestModelBuilder(Fixture, configure);
    }
    public class OneToOneGenericTrixTest(TrixModelBuilderSuites.TrixModelBuilderFixture fixture)
        : TrixModelBuilderSuites.OneToOneTrixTest(fixture)
    {
        protected override TestModelBuilder CreateModelBuilder(Action<ModelConfigurationBuilder>? configure)
            => new GenericTestModelBuilder(Fixture, configure);
    }
    public class ManyToManyGenericTrixTest(TrixModelBuilderSuites.TrixModelBuilderFixture fixture)
        : TrixModelBuilderSuites.ManyToManyTrixTest(fixture)
    {
        protected override TestModelBuilder CreateModelBuilder(Action<ModelConfigurationBuilder>? configure)
            => new GenericTestModelBuilder(Fixture, configure);
    }
    public class OwnedTypesGenericTrixTest(TrixModelBuilderSuites.TrixModelBuilderFixture fixture)
        : TrixModelBuilderSuites.OwnedTypesTrixTest(fixture)
    {
        protected override TestModelBuilder CreateModelBuilder(Action<ModelConfigurationBuilder>? configure)
            => new GenericTestModelBuilder(Fixture, configure);
    }
}

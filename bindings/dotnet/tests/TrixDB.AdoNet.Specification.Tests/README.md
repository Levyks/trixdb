# ADO.NET API compatibility tests

This test-only project inherits the unmodified xUnit test bases from
[AdoNet.Specification.Tests 3.0.0-beta.1](https://www.nuget.org/packages/AdoNet.Specification.Tests/3.0.0-beta.1).
The [MIT-licensed upstream project](https://github.com/mysql-net/AdoNetApiTest)
is maintained by the community. It describes common provider behavior and has
no formal Microsoft ADO.NET provider specification behind it. Microsoft's
[System.Data.Common tests](https://github.com/dotnet/runtime/tree/v10.0.0/src/libraries/System.Data.Common/tests/System/Data/Common)
exercise framework classes, often with test doubles.

The fixtures use actual TrixDB connections and separate named memory databases
for each dialect. Conversion tests select one representative per distinct
native type. Other `DbType` values are skipped by the upstream base when absent
from `SupportedDbTypes`; this includes narrower integer types collapsed to the
engine's signed integer representation. MySQL time and unsigned values and
Oracle timestamp-with-zone values are exercised where applicable. Skips are
unqualified coverage.

Run with a matching native library from `bindings/dotnet`.

```sh
dotnet test tests/TrixDB.AdoNet.Specification.Tests -p:TrixDbNativePath=<absolute-native-library> --logger trx
```

On Windows x64 the 3,866-case run had 2,178 passes, 311 failures and 1,377 skips.
The failures include unsupported command builders and adapters, serializable
transactions, multiple statements, and upstream SQL that assumes `@` named
parameters. TrixDB uses native dialect bind markers. Reader conversions also
expose differences in numeric coercion and native type representation. The
suite is a compatibility diagnostic and currently exits unsuccessfully.

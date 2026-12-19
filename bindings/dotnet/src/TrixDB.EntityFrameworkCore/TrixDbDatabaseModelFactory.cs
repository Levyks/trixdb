using System.Data;
using Microsoft.EntityFrameworkCore.Metadata;
using Microsoft.EntityFrameworkCore.Migrations;
using Microsoft.EntityFrameworkCore.Scaffolding;
using Microsoft.EntityFrameworkCore.Scaffolding.Metadata;
using TrixDB;

namespace TrixDB.EntityFrameworkCore;

public sealed class TrixDbDatabaseModelFactory : DatabaseModelFactory
{
    public override DatabaseModel Create(string connectionString, DatabaseModelFactoryOptions options)
    {
        using var source = TrixDbDataSource.Create(connectionString);
        using var connection = source.CreateConnection();
        return Create(connection, options);
    }

    public override DatabaseModel Create(System.Data.Common.DbConnection connection, DatabaseModelFactoryOptions options)
    {
        var trix = connection as TrixDbConnection ?? throw new ArgumentException("Expected TrixDbConnection.");
        bool close = connection.State != ConnectionState.Open;
        if (close) connection.Open();
        try
        {
            string S(object? x) => x is null or DBNull ? "" : Convert.ToString(x, System.Globalization.CultureInfo.InvariantCulture) ?? "";
            var result = new DatabaseModel { DatabaseName = connection.Database };
            var tables = new Dictionary<(string, string), DatabaseTable>();
            var tableRows = trix.GetSchema("Tables");
            foreach (DataRow r in tableRows.Rows)
            {
                if (tableRows.Columns.Contains("TABLE_TYPE") && S(r["TABLE_TYPE"]) != "BASE TABLE") continue;
                var schema = S(r["TABLE_SCHEMA"]);
                var name = S(r["TABLE_NAME"]);
                if (options.Schemas.Any() && !options.Schemas.Contains(schema, StringComparer.OrdinalIgnoreCase)) continue;
                if (!options.Schemas.Any() && !schema.Equals("DEFAULT", StringComparison.OrdinalIgnoreCase)) continue;
                if (options.Tables.Any() && !options.Tables.Contains(name) && !options.Tables.Contains(schema + "." + name)) continue;
                var table = new DatabaseTable { Database = result, Name = name, Schema = trix.Dialect == TrixDbDialect.Oracle && !schema.Equals("DEFAULT", StringComparison.OrdinalIgnoreCase) ? schema : null };
                tables[(schema, name)] = table;
                result.Tables.Add(table);
            }
            var columnRows = trix.GetSchema("Columns");
            foreach (DataRow r in columnRows.Rows.Cast<DataRow>().OrderBy(r => Convert.ToInt64(r["ORDINAL_POSITION"])))
            {
                if (!tables.TryGetValue((S(r["TABLE_SCHEMA"]), S(r["TABLE_NAME"])), out var t)) continue;
                bool generated = columnRows.Columns.Contains("IS_IDENTITY") && S(r["IS_IDENTITY"]) == "YES"
                    || columnRows.Columns.Contains("EXTRA") && S(r["EXTRA"]).Contains("auto_increment", StringComparison.OrdinalIgnoreCase);
                string storeType = S(r["DATA_TYPE"]);
                if (trix.Dialect == TrixDbDialect.Oracle)
                {
                    if (storeType == "NUMBER" && r["DATA_PRECISION"] is not DBNull)
                        storeType += $"({S(r["DATA_PRECISION"])}{(r["DATA_SCALE"] is not DBNull ? "," + S(r["DATA_SCALE"]) : "")})";
                    else if (storeType is "VARCHAR2" or "CHAR" or "NVARCHAR2" or "NCHAR" && r["CHAR_LENGTH"] is not DBNull)
                        storeType += $"({S(r["CHAR_LENGTH"])})";
                }
                t.Columns.Add(new DatabaseColumn
                {
                    Table = t, Name = S(r["COLUMN_NAME"]), StoreType = storeType,
                    IsNullable = S(r["IS_NULLABLE"]) is "YES" or "Y",
                    DefaultValueSql = generated || r["COLUMN_DEFAULT"] is DBNull ? null : S(r["COLUMN_DEFAULT"]),
                    ValueGenerated = generated ? ValueGenerated.OnAdd : null
                });
            }
            foreach (DataRow r in trix.GetSchema("PrimaryKeys").Rows)
            {
                if (!tables.TryGetValue((S(r["TABLE_SCHEMA"]), S(r["TABLE_NAME"])), out var t)) continue;
                t.PrimaryKey ??= new DatabasePrimaryKey { Table = t, Name = S(r["CONSTRAINT_NAME"]) };
                t.PrimaryKey.Columns.Add(t.Columns.Single(c => c.Name == S(r["COLUMN_NAME"])));
            }
            var indexes = trix.GetSchema("Indexes");
            foreach (DataRow r in trix.GetSchema("IndexColumns").Rows)
            {
                if (!tables.TryGetValue((S(r["TABLE_SCHEMA"]), S(r["TABLE_NAME"])), out var t)) continue;
                var name = S(r["INDEX_NAME"]);
                if (name == t.PrimaryKey?.Name || name == "PRIMARY") continue;
                var index = t.Indexes.FirstOrDefault(i => i.Name == name);
                if (index == null)
                {
                    var row = indexes.Rows.Cast<DataRow>().First(i => S(i["TABLE_SCHEMA"]) == S(r["TABLE_SCHEMA"])
                        && S(i["TABLE_NAME"]) == S(r["TABLE_NAME"]) && S(i["INDEX_NAME"]) == name);
                    index = new DatabaseIndex { Table = t, Name = name, IsUnique = indexes.Columns.Contains("UNIQUENESS")
                        ? S(row["UNIQUENESS"]) == "UNIQUE" : S(row["NON_UNIQUE"]) == "0" };
                    t.Indexes.Add(index);
                }
                index.Columns.Add(t.Columns.Single(c => c.Name == S(r["COLUMN_NAME"])));
            }
            var foreignKeys = trix.GetSchema("ForeignKeys");
            foreach (DataRow r in foreignKeys.Rows)
            {
                if (!tables.TryGetValue((S(r["TABLE_SCHEMA"]), S(r["TABLE_NAME"])), out var t)
                    || !tables.TryGetValue((S(r["REFERENCED_TABLE_SCHEMA"]), S(r["REFERENCED_TABLE_NAME"])), out var principal)) continue;
                var fk = t.ForeignKeys.FirstOrDefault(f => f.Name == S(r["CONSTRAINT_NAME"]));
                if (fk == null)
                {
                    var rule = foreignKeys.Columns.Contains("DELETE_RULE") ? S(r["DELETE_RULE"]) : "";
                    fk = new DatabaseForeignKey { Table = t, PrincipalTable = principal, Name = S(r["CONSTRAINT_NAME"]),
                        OnDelete = rule == "CASCADE" ? ReferentialAction.Cascade : rule == "SET NULL" ? ReferentialAction.SetNull : ReferentialAction.NoAction };
                    t.ForeignKeys.Add(fk);
                }
                fk.Columns.Add(t.Columns.Single(c => c.Name == S(r["COLUMN_NAME"])));
                fk.PrincipalColumns.Add(principal.Columns.Single(c => c.Name == S(r["REFERENCED_COLUMN_NAME"])));
            }
            return result;
        }
        finally { if (close) connection.Close(); }
    }
}


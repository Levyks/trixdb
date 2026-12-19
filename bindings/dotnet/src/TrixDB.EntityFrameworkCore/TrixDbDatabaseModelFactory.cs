using System.Data;
using System.Data.Common;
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

    public override DatabaseModel Create(DbConnection connection, DatabaseModelFactoryOptions options)
    {
        bool close = connection.State != ConnectionState.Open;
        if (close) connection.Open();
        try
        {
            var oracle = ((TrixDbConnection)connection).Dialect == TrixDbDialect.Oracle;
            var result = new DatabaseModel { DatabaseName = connection.Database };
            List<object?[]> Read(string sql)
            {
                using var cmd = connection.CreateCommand();
                cmd.CommandText = sql;
                using var reader = cmd.ExecuteReader();
                var rows = new List<object?[]>();
                while (reader.Read())
                {
                    var values = new object[reader.FieldCount];
                    reader.GetValues(values);
                    rows.Add(values.Select(v => v is DBNull ? null : v).ToArray());
                }
                return rows;
            }
            string S(object? x) => Convert.ToString(x, System.Globalization.CultureInfo.InvariantCulture) ?? "";
            var tables = new Dictionary<(string, string), DatabaseTable>();
            var tableSql = oracle ? "SELECT OWNER, TABLE_NAME FROM ALL_TABLES" :
                "SELECT TABLE_SCHEMA, TABLE_NAME FROM INFORMATION_SCHEMA.TABLES WHERE TABLE_SCHEMA = DATABASE() AND TABLE_TYPE = 'BASE TABLE'";
            foreach (var row in Read(tableSql))
            {
                var schema = S(row[0]);
                var name = S(row[1]);
                if (options.Schemas.Any() && !options.Schemas.Contains(schema)) continue;
                if (options.Tables.Any() && !options.Tables.Contains(name) && !options.Tables.Contains(schema + "." + name)) continue;
                var table = new DatabaseTable { Database = result, Name = name, Schema = oracle ? schema : null };
                tables[(schema, name)] = table;
                result.Tables.Add(table);
            }
            var columnSql = oracle
                ? "SELECT OWNER, TABLE_NAME, COLUMN_NAME, DATA_TYPE, NULLABLE, DATA_DEFAULT, IDENTITY_COLUMN FROM ALL_TAB_COLS WHERE USER_GENERATED = 'YES' ORDER BY OWNER, TABLE_NAME, COLUMN_ID"
                : "SELECT TABLE_SCHEMA, TABLE_NAME, COLUMN_NAME, COLUMN_TYPE, IS_NULLABLE, COLUMN_DEFAULT, EXTRA FROM INFORMATION_SCHEMA.COLUMNS WHERE TABLE_SCHEMA = DATABASE() ORDER BY TABLE_NAME, ORDINAL_POSITION";
            foreach (var r in Read(columnSql))
            {
                if (!tables.TryGetValue((S(r[0]), S(r[1])), out var t)) continue;
                t.Columns.Add(new DatabaseColumn
                {
                    Table = t, Name = S(r[2]), StoreType = S(r[3]), IsNullable = S(r[4]) is "YES" or "Y",
                    DefaultValueSql = r[5] == null ? null : S(r[5]),
                    ValueGenerated = S(r[6]).Equals("YES", StringComparison.OrdinalIgnoreCase)
                        || S(r[6]).Contains("auto_increment", StringComparison.OrdinalIgnoreCase) ? ValueGenerated.OnAdd : null
                });
            }
            var pkSql = oracle
                ? "SELECT c.OWNER, c.TABLE_NAME, c.CONSTRAINT_NAME, cc.COLUMN_NAME FROM ALL_CONSTRAINTS c JOIN ALL_CONS_COLUMNS cc ON c.OWNER = cc.OWNER AND c.CONSTRAINT_NAME = cc.CONSTRAINT_NAME AND c.TABLE_NAME = cc.TABLE_NAME WHERE c.CONSTRAINT_TYPE = 'P' ORDER BY c.OWNER, c.TABLE_NAME, cc.POSITION"
                : "SELECT TABLE_SCHEMA, TABLE_NAME, CONSTRAINT_NAME, COLUMN_NAME FROM INFORMATION_SCHEMA.KEY_COLUMN_USAGE WHERE CONSTRAINT_NAME = 'PRIMARY' AND TABLE_SCHEMA = DATABASE() ORDER BY TABLE_NAME, ORDINAL_POSITION";
            foreach (var r in Read(pkSql))
            {
                if (!tables.TryGetValue((S(r[0]), S(r[1])), out var t)) continue;
                t.PrimaryKey ??= new DatabasePrimaryKey { Table = t, Name = S(r[2]) };
                t.PrimaryKey.Columns.Add(t.Columns.Single(c => c.Name == S(r[3])));
            }
            var indexSql = oracle
                ? "SELECT i.OWNER, i.TABLE_NAME, i.INDEX_NAME, i.UNIQUENESS, ic.COLUMN_NAME FROM ALL_INDEXES i JOIN ALL_IND_COLUMNS ic ON ic.INDEX_OWNER = i.OWNER AND ic.INDEX_NAME = i.INDEX_NAME AND ic.TABLE_NAME = i.TABLE_NAME ORDER BY i.OWNER, i.TABLE_NAME, i.INDEX_NAME, ic.COLUMN_POSITION"
                : "SELECT TABLE_SCHEMA, TABLE_NAME, INDEX_NAME, NON_UNIQUE, COLUMN_NAME FROM INFORMATION_SCHEMA.STATISTICS WHERE TABLE_SCHEMA = DATABASE() ORDER BY TABLE_NAME, INDEX_NAME, SEQ_IN_INDEX";
            foreach (var r in Read(indexSql))
            {
                if (!tables.TryGetValue((S(r[0]), S(r[1])), out var t)) continue;
                var name = S(r[2]);
                if (name == t.PrimaryKey?.Name || name == "PRIMARY") continue;
                var index = t.Indexes.FirstOrDefault(i => i.Name == name);
                if (index == null)
                {
                    index = new DatabaseIndex { Table = t, Name = name, IsUnique = oracle ? S(r[3]) == "UNIQUE" : S(r[3]) == "0" };
                    t.Indexes.Add(index);
                }
                index.Columns.Add(t.Columns.Single(c => c.Name == S(r[4])));
            }
            var fkSql = oracle
                ? "SELECT c.OWNER, c.TABLE_NAME, c.CONSTRAINT_NAME, cc.COLUMN_NAME, pc.OWNER, pc.TABLE_NAME, pcc.COLUMN_NAME, c.DELETE_RULE FROM ALL_CONSTRAINTS c JOIN ALL_CONS_COLUMNS cc ON cc.OWNER = c.OWNER AND cc.CONSTRAINT_NAME = c.CONSTRAINT_NAME JOIN ALL_CONSTRAINTS pc ON pc.OWNER = c.R_OWNER AND pc.CONSTRAINT_NAME = c.R_CONSTRAINT_NAME JOIN ALL_CONS_COLUMNS pcc ON pcc.OWNER = pc.OWNER AND pcc.CONSTRAINT_NAME = pc.CONSTRAINT_NAME AND pcc.POSITION = cc.POSITION WHERE c.CONSTRAINT_TYPE = 'R' ORDER BY c.OWNER, c.TABLE_NAME, c.CONSTRAINT_NAME, cc.POSITION"
                : "SELECT TABLE_SCHEMA, TABLE_NAME, CONSTRAINT_NAME, COLUMN_NAME, REFERENCED_TABLE_SCHEMA, REFERENCED_TABLE_NAME, REFERENCED_COLUMN_NAME, NULL FROM INFORMATION_SCHEMA.KEY_COLUMN_USAGE WHERE REFERENCED_TABLE_NAME IS NOT NULL AND TABLE_SCHEMA = DATABASE() ORDER BY TABLE_NAME, CONSTRAINT_NAME, ORDINAL_POSITION";
            foreach (var r in Read(fkSql))
            {
                if (!tables.TryGetValue((S(r[0]), S(r[1])), out var t)
                    || !tables.TryGetValue((S(r[4]), S(r[5])), out var principal)) continue;
                var fk = t.ForeignKeys.FirstOrDefault(f => f.Name == S(r[2]));
                if (fk == null)
                {
                    fk = new DatabaseForeignKey { Table = t, PrincipalTable = principal, Name = S(r[2]),
                        OnDelete = S(r[7]) == "CASCADE" ? ReferentialAction.Cascade :
                            S(r[7]) == "SET NULL" ? ReferentialAction.SetNull : ReferentialAction.NoAction };
                    t.ForeignKeys.Add(fk);
                }
                fk.Columns.Add(t.Columns.Single(c => c.Name == S(r[3])));
                fk.PrincipalColumns.Add(principal.Columns.Single(c => c.Name == S(r[6])));
            }
            return result;
        }
        finally { if (close) connection.Close(); }
    }
}

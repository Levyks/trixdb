using System.Data;
using System.Data.Common;

namespace TrixDB;

public sealed partial class TrixDbConnection
{
    public new TrixDbCommand CreateCommand() => (TrixDbCommand)base.CreateCommand();
    public new TrixDbTransaction BeginTransaction() => (TrixDbTransaction)base.BeginTransaction();
    public new TrixDbTransaction BeginTransaction(IsolationLevel isolationLevel) =>
        (TrixDbTransaction)base.BeginTransaction(isolationLevel);

    private static readonly string[] Collections =
        ["Tables", "Columns", "PrimaryKeys", "ForeignKeys", "Indexes", "IndexColumns", "Schemas"];
    public override DataTable GetSchema() => GetSchema("MetaDataCollections");
    public override DataTable GetSchema(string collectionName) => GetSchema(collectionName, null);
    public override DataTable GetSchema(string collectionName, string?[]? restrictionValues)
    {
        RequireSession();
        if (collectionName.Equals("MetaDataCollections", StringComparison.OrdinalIgnoreCase))
        {
            var meta = new DataTable("MetaDataCollections");
            meta.Columns.Add("CollectionName", typeof(string));
            meta.Columns.Add("NumberOfRestrictions", typeof(int));
            meta.Columns.Add("NumberOfIdentifierParts", typeof(int));
            foreach (var name in Collections) meta.Rows.Add(name, 0, 0);
            return meta;
        }
        string collection = Collections.FirstOrDefault(x => x.Equals(collectionName, StringComparison.OrdinalIgnoreCase))
            ?? throw new ArgumentException($"Unknown schema collection {collectionName}.");
        if (restrictionValues?.Any(x => x is not null) == true)
            throw new NotSupportedException("Schema restrictions are not yet supported.");
        bool oracle = Dialect == TrixDbDialect.Oracle;
        if (collection is "PrimaryKeys" or "ForeignKeys") return KeyMetadata(collection, oracle);
        string sql = (collection, oracle) switch
        {
            ("Tables", true) => "SELECT OWNER, TABLE_NAME FROM ALL_TABLES",
            ("Tables", false) => "SELECT TABLE_SCHEMA, TABLE_NAME, TABLE_TYPE FROM information_schema.TABLES",
            ("Columns", true) => "SELECT OWNER, TABLE_NAME, COLUMN_NAME, DATA_TYPE, COLUMN_ID, NULLABLE, DATA_LENGTH, DATA_PRECISION, DATA_SCALE, DATA_DEFAULT, IDENTITY_COLUMN, CHAR_LENGTH FROM ALL_TAB_COLS WHERE USER_GENERATED = 'YES'",
            ("Columns", false) => "SELECT TABLE_SCHEMA, TABLE_NAME, COLUMN_NAME, COLUMN_TYPE, ORDINAL_POSITION, IS_NULLABLE, CHARACTER_MAXIMUM_LENGTH, NUMERIC_PRECISION, NUMERIC_SCALE, COLUMN_DEFAULT, EXTRA FROM information_schema.COLUMNS",
            ("Indexes", true) => "SELECT TABLE_OWNER, TABLE_NAME, INDEX_NAME, UNIQUENESS FROM ALL_INDEXES",
            ("Indexes", false) => "SELECT TABLE_SCHEMA, TABLE_NAME, INDEX_NAME, NON_UNIQUE FROM information_schema.STATISTICS ORDER BY TABLE_SCHEMA, TABLE_NAME, INDEX_NAME, SEQ_IN_INDEX",
            ("IndexColumns", true) => "SELECT TABLE_OWNER, TABLE_NAME, INDEX_NAME, COLUMN_NAME, COLUMN_POSITION FROM ALL_IND_COLUMNS ORDER BY TABLE_OWNER, TABLE_NAME, INDEX_NAME, COLUMN_POSITION",
            ("IndexColumns", false) => "SELECT TABLE_SCHEMA, TABLE_NAME, INDEX_NAME, COLUMN_NAME, SEQ_IN_INDEX FROM information_schema.STATISTICS ORDER BY TABLE_SCHEMA, TABLE_NAME, INDEX_NAME, SEQ_IN_INDEX",
            ("PrimaryKeys", true) => "SELECT OWNER, TABLE_NAME, CONSTRAINT_NAME, CONSTRAINT_TYPE, R_CONSTRAINT_NAME, R_OWNER FROM ALL_CONSTRAINTS",
            ("ForeignKeys", true) => "SELECT OWNER, TABLE_NAME, CONSTRAINT_NAME, CONSTRAINT_TYPE, R_CONSTRAINT_NAME, R_OWNER FROM ALL_CONSTRAINTS",
            ("PrimaryKeys", false) => "SELECT TABLE_SCHEMA, TABLE_NAME, CONSTRAINT_NAME, CONSTRAINT_TYPE FROM information_schema.TABLE_CONSTRAINTS",
            ("ForeignKeys", false) => "SELECT TABLE_SCHEMA, TABLE_NAME, CONSTRAINT_NAME, CONSTRAINT_TYPE FROM information_schema.TABLE_CONSTRAINTS",
            ("Schemas", true) => "SELECT USERNAME FROM ALL_USERS",
            ("Schemas", false) => "SELECT SCHEMA_NAME FROM information_schema.SCHEMATA",
            _ => throw new NotSupportedException()
        };
        using var command = CreateCommand();
        command.CommandText = sql;
        command.Transaction = Transaction;
        using var reader = command.ExecuteReader();
        var table = new DataTable(collection);
        for (int i = 0; i < reader.FieldCount; i++)
            table.Columns.Add(reader.GetName(i), reader.GetFieldType(i));
        while (reader.Read())
        {
            var values = new object[reader.FieldCount];
            reader.GetValues(values);
            table.Rows.Add(values);
        }
        // Normalize the first column to the standard schema identifier.
        if (table.Columns.Count > 0) table.Columns[0].ColumnName = collection == "Schemas" ? "SCHEMA_NAME" : "TABLE_SCHEMA";
        if (collection == "Columns")
        {
            foreach (var (from, to) in new[] { ("COLUMN_TYPE", "DATA_TYPE"), ("COLUMN_ID", "ORDINAL_POSITION"),
                ("NULLABLE", "IS_NULLABLE"), ("DATA_DEFAULT", "COLUMN_DEFAULT"), ("IDENTITY_COLUMN", "IS_IDENTITY") })
                if (table.Columns.Contains(from)) table.Columns[from]!.ColumnName = to;
        }
        if (collection is "PrimaryKeys" or "ForeignKeys")
        {
            string kind = oracle ? (collection == "PrimaryKeys" ? "P" : "R")
                : (collection == "PrimaryKeys" ? "PRIMARY KEY" : "FOREIGN KEY");
            foreach (DataRow row in table.Rows.Cast<DataRow>().ToArray())
                if (!string.Equals(Convert.ToString(row["CONSTRAINT_TYPE"]), kind, StringComparison.OrdinalIgnoreCase))
                    table.Rows.Remove(row);
        }
        return table;
    }
}







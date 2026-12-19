using System.Data;

namespace TrixDB;

public sealed partial class TrixDbConnection
{
    private DataTable QueryMetadata(string sql, string name)
    {
        using var command = CreateCommand();
        command.CommandText = sql;
        command.Transaction = Transaction;
        using var reader = command.ExecuteReader();
        var table = new DataTable(name);
        for (int i = 0; i < reader.FieldCount; i++)
            table.Columns.Add(reader.GetName(i), reader.GetFieldType(i));
        while (reader.Read())
        {
            var values = new object[reader.FieldCount];
            reader.GetValues(values);
            table.Rows.Add(values);
        }
        return table;
    }

    private DataTable KeyMetadata(string collection, bool oracle)
    {
        if (!oracle)
        {
            var keys = QueryMetadata(
                "SELECT TABLE_SCHEMA, TABLE_NAME, CONSTRAINT_NAME, COLUMN_NAME, ORDINAL_POSITION, " +
                "REFERENCED_TABLE_SCHEMA, REFERENCED_TABLE_NAME, REFERENCED_COLUMN_NAME " +
                "FROM information_schema.KEY_COLUMN_USAGE", collection);
            foreach (DataRow row in keys.Rows.Cast<DataRow>().ToArray())
            {
                bool primary = string.Equals(Convert.ToString(row["CONSTRAINT_NAME"]), "PRIMARY", StringComparison.OrdinalIgnoreCase);
                bool foreign = row["REFERENCED_TABLE_NAME"] is not DBNull;
                if (collection == "PrimaryKeys" ? !primary : !foreign) keys.Rows.Remove(row);
            }
            if (collection == "ForeignKeys")
            {
                var rules = QueryMetadata("SELECT CONSTRAINT_SCHEMA, TABLE_NAME, CONSTRAINT_NAME, DELETE_RULE, UPDATE_RULE FROM information_schema.REFERENTIAL_CONSTRAINTS", "rules");
                keys.Columns.Add("DELETE_RULE", typeof(string));
                keys.Columns.Add("UPDATE_RULE", typeof(string));
                foreach (DataRow key in keys.Rows)
                {
                    var rule = rules.Rows.Cast<DataRow>().FirstOrDefault(r =>
                        Equals(r["CONSTRAINT_SCHEMA"], key["TABLE_SCHEMA"]) && Equals(r["TABLE_NAME"], key["TABLE_NAME"]) &&
                        Equals(r["CONSTRAINT_NAME"], key["CONSTRAINT_NAME"]));
                    key["DELETE_RULE"] = rule?["DELETE_RULE"] ?? DBNull.Value;
                    key["UPDATE_RULE"] = rule?["UPDATE_RULE"] ?? DBNull.Value;
                }
            }
            keys.DefaultView.Sort = "TABLE_SCHEMA, TABLE_NAME, CONSTRAINT_NAME, ORDINAL_POSITION";
            return keys.DefaultView.ToTable();
        }
        var constraints = QueryMetadata(
            "SELECT OWNER, TABLE_NAME, CONSTRAINT_NAME, CONSTRAINT_TYPE, R_OWNER, R_CONSTRAINT_NAME, DELETE_RULE FROM ALL_CONSTRAINTS", collection);
        var columns = QueryMetadata("SELECT OWNER, TABLE_NAME, CONSTRAINT_NAME, COLUMN_NAME, POSITION FROM ALL_CONS_COLUMNS", "columns");
        var result = new DataTable(collection);
        foreach (string name in new[] { "TABLE_SCHEMA", "TABLE_NAME", "CONSTRAINT_NAME", "COLUMN_NAME",
                     "ORDINAL_POSITION", "REFERENCED_TABLE_SCHEMA", "REFERENCED_TABLE_NAME", "REFERENCED_COLUMN_NAME", "DELETE_RULE" })
            result.Columns.Add(name, name == "ORDINAL_POSITION" ? typeof(long) : typeof(string));
        string Text(DataRow row, string field) => Convert.ToString(row[field]) ?? "";
        string type = collection == "PrimaryKeys" ? "P" : "R";
        foreach (DataRow constraint in constraints.Rows)
        {
            if (Text(constraint, "CONSTRAINT_TYPE") != type) continue;
            string owner = Text(constraint, "OWNER"), name = Text(constraint, "CONSTRAINT_NAME");
            columns.DefaultView.Sort = "OWNER, CONSTRAINT_NAME, POSITION";
            foreach (DataRowView columnView in columns.DefaultView)
            {
                var column = columnView.Row;
                if (Text(column, "OWNER") != owner || Text(column, "CONSTRAINT_NAME") != name) continue;
                DataRow? referenced = null;
                if (type == "R")
                    referenced = columns.Rows.Cast<DataRow>().FirstOrDefault(c =>
                        Text(c, "OWNER") == Text(constraint, "R_OWNER") &&
                        Text(c, "CONSTRAINT_NAME") == Text(constraint, "R_CONSTRAINT_NAME") &&
                        Equals(c["POSITION"], column["POSITION"]));
                result.Rows.Add(owner, column["TABLE_NAME"], name, column["COLUMN_NAME"],
                    column["POSITION"], referenced?["OWNER"] ?? DBNull.Value,
                    referenced?["TABLE_NAME"] ?? DBNull.Value, referenced?["COLUMN_NAME"] ?? DBNull.Value, constraint["DELETE_RULE"]);
            }
        }
        return result;
    }
}





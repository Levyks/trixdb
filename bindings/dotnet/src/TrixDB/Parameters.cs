using System.Diagnostics.CodeAnalysis;
using System.Collections;
using System.Data;
using System.Data.Common;

namespace TrixDB;

public sealed class TrixDbParameter : DbParameter
{
    public TrixDbParameter() { }
    public TrixDbParameter(string name, object? value) { ParameterName = name; Value = value; }
    private DbType dbType = DbType.String;
    internal bool HasExplicitDbType { get; private set; }
    public override DbType DbType { get => dbType; set { dbType = value; HasExplicitDbType = true; } }
    public override ParameterDirection Direction
    {
        get => ParameterDirection.Input;
        set { if (value != ParameterDirection.Input) throw new NotSupportedException("Only input parameters are supported."); }
    }
    public override bool IsNullable { get; set; }
    private string parameterName = "", sourceColumn = "";
    [AllowNull]
    public override string ParameterName { get => parameterName; set => parameterName = value ?? ""; }
    [AllowNull]
    public override string SourceColumn { get => sourceColumn; set => sourceColumn = value ?? ""; }
    public override object? Value { get; set; }
    public override bool SourceColumnNullMapping { get; set; }
    public override int Size { get; set; }
    public override DataRowVersion SourceVersion { get; set; } = DataRowVersion.Current;
    public override void ResetDbType() { dbType = DbType.String; HasExplicitDbType = false; }
}

internal sealed class TrixDbParameterCollection : DbParameterCollection
{
    private readonly List<TrixDbParameter> items = [];
    private static TrixDbParameter Require(object value) => value is null ? throw new ArgumentNullException(nameof(value))
        : value as TrixDbParameter ?? throw new ArgumentException("Expected TrixDbParameter.");
    private static string Normalize(string? name) => (name ?? "").TrimStart('@', ':', '?');
    public override int Count => items.Count;
    public override object SyncRoot => ((ICollection)items).SyncRoot;
    public override int Add(object value) { items.Add(Require(value)); return items.Count - 1; }
    public override void AddRange(Array values) { foreach (var v in values) Add(v!); }
    public override void Clear() => items.Clear();
    public override bool Contains(object value) => value is TrixDbParameter p && items.Contains(p);
    public override bool Contains(string value) => IndexOf(value) >= 0;
    public override void CopyTo(Array array, int index) => ((ICollection)items).CopyTo(array, index);
    public override IEnumerator GetEnumerator() => items.GetEnumerator();
    public override int IndexOf(object value) => value is TrixDbParameter p ? items.IndexOf(p) : -1;
    public override int IndexOf(string parameterName) => parameterName is null ? -1 : items.FindIndex(p =>
        string.Equals(Normalize(p.ParameterName), Normalize(parameterName), StringComparison.OrdinalIgnoreCase));
    public override void Insert(int index, object value) => items.Insert(index, Require(value));
    public override void Remove(object value) { ArgumentNullException.ThrowIfNull(value); if (value is TrixDbParameter p) items.Remove(p); }
    public override void RemoveAt(int index) => items.RemoveAt(index);
    public override void RemoveAt(string parameterName) => RemoveAt(IndexOf(parameterName));
    protected override DbParameter GetParameter(int index) => items[index];
    protected override DbParameter GetParameter(string parameterName) => items[IndexOf(parameterName)];
    protected override void SetParameter(int index, DbParameter value) => items[index] = Require(value);
    protected override void SetParameter(string parameterName, DbParameter value)
    {
        var i = IndexOf(parameterName);
        if (i < 0) Add(value); else SetParameter(i, value);
    }
}


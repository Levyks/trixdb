using System.Diagnostics.CodeAnalysis;
using System.Collections;
using System.Data;
using System.Data.Common;

namespace TrixDB;

public sealed class TrixDbParameter : DbParameter
{
    public TrixDbParameter() { }
    public TrixDbParameter(string name, object? value) { ParameterName = name; Value = value; }
    public override DbType DbType { get; set; } = DbType.Object;
    public override ParameterDirection Direction
    {
        get => ParameterDirection.Input;
        set { if (value != ParameterDirection.Input) throw new NotSupportedException("Only input parameters are supported."); }
    }
    public override bool IsNullable { get; set; } = true;
    [AllowNull]
    public override string ParameterName { get; set; } = "";
    [AllowNull]
    public override string SourceColumn { get; set; } = "";
    public override object? Value { get; set; }
    public override bool SourceColumnNullMapping { get; set; }
    public override int Size { get; set; }
    public override void ResetDbType() => DbType = DbType.Object;
}

internal sealed class TrixDbParameterCollection : DbParameterCollection
{
    private readonly List<TrixDbParameter> items = [];
    private static TrixDbParameter Require(object value) => value as TrixDbParameter
        ?? throw new ArgumentException("Expected TrixDbParameter.");
    private static string Normalize(string name) => name.TrimStart('@', ':', '?');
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
    public override int IndexOf(string parameterName) => items.FindIndex(p =>
        string.Equals(Normalize(p.ParameterName), Normalize(parameterName), StringComparison.OrdinalIgnoreCase));
    public override void Insert(int index, object value) => items.Insert(index, Require(value));
    public override void Remove(object value) { if (value is TrixDbParameter p) items.Remove(p); }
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


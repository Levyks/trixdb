using System.Data.Common;
using TrixDB.Native;

namespace TrixDB;

public sealed class TrixDbException : DbException
{
    public ErrorCode ErrorCode { get; }
    public ErrorPhase Phase { get; }
    public RetryKind Retry { get; }
    public override string? SqlState { get; }
    private TrixDbException(TrixErrorException e) : base(e.Message, e)
    {
        ErrorCode = e.Error.Code;
        Phase = e.Error.Phase;
        Retry = e.Error.Retry;
        SqlState = e.Error.SqlState;
        HResult = e.Error.VendorCode;
    }
    internal static TrixDbException From(TrixErrorException e) => new(e);
}

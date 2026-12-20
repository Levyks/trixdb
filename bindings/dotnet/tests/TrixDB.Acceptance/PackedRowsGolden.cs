using TrixDB;

internal static class PackedRowsGolden
{
    internal static void Check()
    {
        byte[] bytes = Convert.FromHexString(File.ReadAllText(Path.Combine(AppContext.BaseDirectory, "packed-v1.hex")).Trim());
        var p = new PackedRows(bytes);
        static void Assert(bool condition) { if (!condition) throw new Exception("Packed golden mismatch."); }
        Assert(p.Rows == 1 && p.Columns == 15 && p.Eof);
        Assert(p.Value(0, 0) is DBNull);
        Assert(p.Value(0, 1) is true);
        Assert(p.Value(0, 2) is -2L);
        Assert(p.Value(0, 3) is 1.5d);
        Assert(p.Value(0, 4) is 123.45m);
        Assert(p.Value(0, 5) is "héllo");
        Assert(p.Value(0, 6) is DateTime d && d == DateTime.UnixEpoch.AddTicks(-1000));
        Assert(p.Value(0, 7) is byte[] b && b.SequenceEqual(new byte[] { 0, 255 }));
        Assert(p.Value(0, 8) is DateTimeOffset z && z.Offset == TimeSpan.FromMinutes(-60));
        Assert(p.Value(0, 9) is TimeSpan t && t.Ticks == 4560);
        Assert(p.Value(0, 10) is TrixDbYearMonthInterval ym && ym.Months == -12);
        Assert(p.Value(0, 11) is TimeSpan ds && ds.Ticks == -7890);
        Assert(p.Value(0, 12) is Guid g && g == new Guid(Enumerable.Range(0, 16).Select(i => (byte)i).ToArray(), bigEndian: true));
        Assert(p.TryInt64(0, 2, out long n) && n == -2);
        try { _ = new PackedRows(new byte[3]); throw new Exception("Accepted truncated batch."); }
        catch (InvalidOperationException) { }
        byte[] bad = (byte[])bytes.Clone(); bad[24] = 99;
        try { _ = new PackedRows(bad); throw new Exception("Accepted invalid tag."); }
        catch (InvalidOperationException) { }
        bad = (byte[])bytes.Clone(); bad[24 + 15 * 16 + 6] = 255;
        var invalidText = new PackedRows(bad);
        try { _ = invalidText.Value(0, 5); throw new Exception("Accepted invalid UTF-8."); }
        catch (System.Text.DecoderFallbackException) { }
    }
}

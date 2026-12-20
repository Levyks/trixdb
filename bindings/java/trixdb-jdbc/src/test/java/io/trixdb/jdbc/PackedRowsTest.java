package io.trixdb.jdbc;

import io.trixdb.nativeffi.FfiValue;
import org.junit.jupiter.api.Test;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.HexFormat;
import static org.junit.jupiter.api.Assertions.*;

class PackedRowsTest {
    @Test
    void sharedGoldenAndMalformedBatches() throws Exception {
        String hex = Files.readString(Path.of("../../../crates/trixdb-ffi/tests/data/packed-v1.hex")).trim();
        byte[] bytes = HexFormat.of().parseHex(hex);
        PackedRows p = new PackedRows(bytes);
        assertEquals(1, p.rows);
        assertEquals(15, p.columns);
        assertEquals(123, p.logicalBytes);
        assertTrue(p.eof);
        assertEquals(FfiValue.Null.INSTANCE, p.value(0, 0));
        assertEquals(new FfiValue.Bool(true), p.value(0, 1));
        assertEquals(new FfiValue.Int64(-2), p.value(0, 2));
        assertEquals(new FfiValue.Float64(1.5), p.value(0, 3));
        assertEquals(new FfiValue.Decimal("123.45"), p.value(0, 4));
        assertEquals(new FfiValue.Varchar("héllo"), p.value(0, 5));
        assertEquals(new FfiValue.Timestamp(-100), p.value(0, 6));
        assertEquals(new FfiValue.Bytes(new byte[]{0, -1}), p.value(0, 7));
        assertEquals(new FfiValue.TimestampTz(-123, (short)-60), p.value(0, 8));
        assertEquals(new FfiValue.Time(456), p.value(0, 9));
        assertEquals(new FfiValue.IntervalYm(-12), p.value(0, 10));
        assertEquals(new FfiValue.IntervalDs(-789), p.value(0, 11));
        byte[] uuid = new byte[16];
        for (int i = 0; i < 16; i++) uuid[i] = (byte)i;
        assertEquals(new FfiValue.Uuid(uuid), p.value(0, 12));
        assertEquals(new FfiValue.Lob(42, 70000, true), p.value(0, 13));
        assertEquals(new FfiValue.Lob(43, 90000, false), p.value(0, 14));
        assertThrows(java.sql.SQLException.class, () -> new PackedRows(new byte[3]));
        byte[] badTag = bytes.clone(); badTag[24] = 99;
        assertThrows(java.sql.SQLException.class, () -> new PackedRows(badTag));
        byte[] badOffset = bytes.clone(); badOffset[24 + 4 * 16 + 15] = 127;
        assertThrows(java.sql.SQLException.class, () -> new PackedRows(badOffset));
        byte[] badText = bytes.clone(); badText[24 + 15 * 16 + 6] = (byte)0xff;
        PackedRows invalidText = new PackedRows(badText);
        assertThrows(java.sql.SQLException.class, () -> invalidText.value(0, 5));
    }
}

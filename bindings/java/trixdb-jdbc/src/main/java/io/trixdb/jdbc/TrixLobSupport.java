package io.trixdb.jdbc;

import javax.sql.rowset.serial.SerialBlob;
import javax.sql.rowset.serial.SerialClob;
import java.io.IOException;
import java.io.InputStream;
import java.io.InputStreamReader;
import java.io.OutputStream;
import java.io.Reader;
import java.io.Writer;
import java.nio.charset.StandardCharsets;
import java.sql.Blob;
import java.sql.Clob;
import java.sql.NClob;
import java.sql.SQLException;
import java.util.Objects;

final class TrixLobSupport {
    static final int CHUNK_BYTES = 64 * 1024;

    private TrixLobSupport() {}

    interface Source {
        long byteLength();
        void checkOpen() throws SQLException;
        byte[] read(long offset, int bytes) throws SQLException;
    }

    static byte[] materialize(Source source) throws SQLException {
        if (source.byteLength() > Integer.MAX_VALUE - 8) {
            throw new SQLException("LOB is too large for a Java array", "22001");
        }
        return readBytes(source, 0, (int) source.byteLength());
    }

    private static byte[] readBytes(Source source, long offset, int bytes) throws SQLException {
        try (InputStream input = stream(source, offset, bytes)) {
            return input.readNBytes(bytes);
        } catch (IOException e) {
            throw sqlFailure(e);
        }
    }

    static InputStream stream(Source source, long offset, long bytes) throws SQLException {
        source.checkOpen();
        return new InputStream() {
            private long consumed;
            private byte[] chunk = new byte[0];
            private int index;
            private boolean closed;

            @Override
            public int read() throws IOException {
                if (!availableChunk()) {
                    return -1;
                }
                consumed++;
                return Byte.toUnsignedInt(chunk[index++]);
            }

            @Override
            public int read(byte[] target, int start, int length) throws IOException {
                Objects.checkFromIndexSize(start, length, target.length);
                if (length == 0) {
                    return 0;
                }
                if (!availableChunk()) {
                    return -1;
                }
                int count = Math.min(length, chunk.length - index);
                System.arraycopy(chunk, index, target, start, count);
                index += count;
                consumed += count;
                return count;
            }

            private boolean availableChunk() throws IOException {
                if (closed) {
                    throw new IOException("LOB stream is closed");
                }
                try {
                    source.checkOpen();
                    if (consumed == bytes) {
                        return false;
                    }
                    if (index == chunk.length) {
                        int size = (int) Math.min(CHUNK_BYTES, bytes - consumed);
                        chunk = source.read(offset + consumed, size);
                        index = 0;
                        if (chunk.length == 0 || chunk.length > size) {
                            throw new IOException("Unexpected native LOB chunk size");
                        }
                    }
                    return true;
                } catch (SQLException e) {
                    throw new IOException(e);
                }
            }

            @Override
            public void close() {
                closed = true;
                chunk = new byte[0];
            }
        };
    }

    static Reader reader(Source source) throws SQLException {
        Reader decoded = new InputStreamReader(stream(source, 0, source.byteLength()), StandardCharsets.UTF_8);
        return new Reader() {
            @Override
            public int read(char[] target, int offset, int length) throws IOException {
                try {
                    source.checkOpen();
                } catch (SQLException e) {
                    throw new IOException(e);
                }
                return decoded.read(target, offset, length);
            }

            @Override
            public void close() throws IOException {
                decoded.close();
            }
        };
    }

    static InputStream asciiStream(Reader reader) {
        return new InputStream() {
            private int pending = -1;

            @Override
            public int read() throws IOException {
                int ch = pending >= 0 ? pending : reader.read();
                pending = -1;
                if (ch < 128) {
                    return ch;
                }
                if (Character.isHighSurrogate((char) ch)) {
                    int next = reader.read();
                    if (next >= 0 && !Character.isLowSurrogate((char) next)) {
                        pending = next;
                    }
                }
                return '?';
            }

            @Override
            public void close() throws IOException {
                pending = -1;
                reader.close();
            }
        };
    }

    private static SQLException sqlFailure(IOException error) {
        if (error.getCause() instanceof SQLException sqlError) {
            return sqlError;
        }
        return new SQLException("Could not read LOB", "HY000", error);
    }

    private abstract static class ReadOnlyLob implements Source {
        private final Source source;
        private boolean freed;

        ReadOnlyLob(Source source) {
            this.source = source;
        }

        @Override
        public void checkOpen() throws SQLException {
            if (freed) {
                throw TrixErrorMapper.closed("LOB");
            }
            source.checkOpen();
        }

        @Override
        public byte[] read(long offset, int bytes) throws SQLException {
            checkOpen();
            return source.read(offset, bytes);
        }

        @Override
        public long byteLength() {
            return source.byteLength();
        }

        public void free() {
            freed = true;
        }

        public void truncate(long length) throws SQLException {
            throw TrixErrorMapper.unsupported("read-only LOB");
        }
    }

    static Blob blob(Source source) {
        return new NativeBlob(source);
    }

    private static final class NativeBlob extends ReadOnlyLob implements Blob {
        NativeBlob(Source source) {
            super(source);
        }

        @Override
        public long length() throws SQLException {
            checkOpen();
            return byteLength();
        }

        @Override
        public byte[] getBytes(long position, int length) throws SQLException {
            long available = availableFrom(position, length());
            if (length < 0) {
                throw new SQLException("Negative BLOB read length", "22023");
            }
            return readBytes(this, position - 1, (int) Math.min(length, available));
        }

        @Override
        public InputStream getBinaryStream() throws SQLException {
            return stream(this, 0, length());
        }

        @Override
        public InputStream getBinaryStream(long position, long length) throws SQLException {
            long available = availableFrom(position, length());
            if (length < 0 || length > available) {
                throw new SQLException("BLOB range exceeds value length", "22023");
            }
            return stream(this, position - 1, length);
        }

        @Override public long position(byte[] pattern, long start) throws SQLException {
            throw TrixErrorMapper.unsupported("BLOB pattern search");
        }
        @Override public long position(Blob pattern, long start) throws SQLException {
            throw TrixErrorMapper.unsupported("BLOB pattern search");
        }
        @Override public int setBytes(long position, byte[] bytes) throws SQLException {
            throw TrixErrorMapper.unsupported("read-only BLOB");
        }
        @Override public int setBytes(long position, byte[] bytes, int offset, int length) throws SQLException {
            throw TrixErrorMapper.unsupported("read-only BLOB");
        }
        @Override public OutputStream setBinaryStream(long position) throws SQLException {
            throw TrixErrorMapper.unsupported("read-only BLOB");
        }
    }

    static NClob nclob(Source source) {
        return new NativeClob(source);
    }

    private static final class NativeClob extends ReadOnlyLob implements NClob {
        private long charLength = -1;

        NativeClob(Source source) {
            super(source);
        }

        @Override
        public long length() throws SQLException {
            checkOpen();
            if (charLength < 0) {
                try (Reader reader = getCharacterStream()) {
                    long count = 0;
                    char[] buffer = new char[8192];
                    int read;
                    while ((read = reader.read(buffer)) >= 0) {
                        count += read;
                    }
                    charLength = count;
                } catch (IOException e) {
                    throw sqlFailure(e);
                }
            }
            return charLength;
        }

        @Override
        public String getSubString(long position, int length) throws SQLException {
            if (length < 0) {
                throw new SQLException("Negative CLOB read length", "22023");
            }
            try (Reader range = readerAt(position)) {
                StringBuilder text = new StringBuilder();
                char[] buffer = new char[Math.min(length, 8192)];
                int read;
                while (length > 0 && (read = range.read(buffer, 0, Math.min(length, buffer.length))) >= 0) {
                    text.append(buffer, 0, read);
                    length -= read;
                }
                return text.toString();
            } catch (IOException e) {
                throw sqlFailure(e);
            }
        }

        @Override
        public Reader getCharacterStream() throws SQLException {
            return reader(this);
        }

        @Override
        public InputStream getAsciiStream() throws SQLException {
            return asciiStream(getCharacterStream());
        }

        @Override
        public Reader getCharacterStream(long position, long length) throws SQLException {
            if (length < 0 || length > availableFrom(position, length())) {
                throw new SQLException("CLOB range exceeds value length", "22023");
            }
            Reader reader = readerAt(position);
            return new Reader() {
                private long remaining = length;

                @Override
                public int read(char[] buffer, int offset, int size) throws IOException {
                    Objects.checkFromIndexSize(offset, size, buffer.length);
                    if (size == 0) {
                        return 0;
                    }
                    if (remaining == 0) {
                        return -1;
                    }
                    int count = reader.read(buffer, offset, (int) Math.min(remaining, size));
                    if (count >= 0) {
                        remaining -= count;
                    }
                    return count;
                }

                @Override
                public void close() throws IOException {
                    reader.close();
                }
            };
        }

        private Reader readerAt(long position) throws SQLException {
            if (position < 1) {
                throw new SQLException("Invalid CLOB position", "22023");
            }
            Reader reader = getCharacterStream();
            boolean positioned = false;
            try {
                if (reader.skip(position - 1) != position - 1) {
                    throw new SQLException("Invalid CLOB position", "22023");
                }
                positioned = true;
                return reader;
            } catch (IOException e) {
                throw sqlFailure(e);
            } finally {
                if (!positioned) {
                    try {
                        reader.close();
                    } catch (IOException ignored) {
                        // Preserve the original positioning error.
                    }
                }
            }
        }

        @Override public long position(String pattern, long start) throws SQLException {
            throw TrixErrorMapper.unsupported("CLOB pattern search");
        }
        @Override public long position(Clob pattern, long start) throws SQLException {
            throw TrixErrorMapper.unsupported("CLOB pattern search");
        }
        @Override public int setString(long position, String text) throws SQLException {
            throw TrixErrorMapper.unsupported("read-only CLOB");
        }
        @Override public int setString(long position, String text, int offset, int length) throws SQLException {
            throw TrixErrorMapper.unsupported("read-only CLOB");
        }
        @Override public OutputStream setAsciiStream(long position) throws SQLException {
            throw TrixErrorMapper.unsupported("read-only CLOB");
        }
        @Override public Writer setCharacterStream(long position) throws SQLException {
            throw TrixErrorMapper.unsupported("read-only CLOB");
        }
    }

    private static long availableFrom(long position, long length) throws SQLException {
        if (position < 1 || position - 1 > length) {
            throw new SQLException("Invalid LOB position", "22023");
        }
        return length - (position - 1);
    }

    static Clob clob(String text) throws SQLException {
        return new SerialClob(text.toCharArray());
    }

    static NClob nclob(String text) throws SQLException {
        return new SerialClobNClob(text.toCharArray());
    }

    static Blob blob(byte[] bytes) throws SQLException {
        return new SerialBlob(bytes);
    }

    static Clob emptyClob() throws SQLException {
        return new SerialClob(new char[0]);
    }

    static NClob emptyNClob() throws SQLException {
        return new SerialClobNClob(new char[0]);
    }

    static Blob emptyBlob() throws SQLException {
        return new SerialBlob(new byte[0]);
    }

    private static final class SerialClobNClob extends SerialClob implements NClob {
        SerialClobNClob(char[] data) throws SQLException {
            super(data);
        }
    }
}

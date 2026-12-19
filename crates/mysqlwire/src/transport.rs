use futures_util::io::{AsyncRead, AsyncReadExt};
use std::io;

/// Read a logical message into reusable storage. Validate each header before
/// allocating its declared payload. A cancelled read must close the stream.
pub async fn read_message<R: AsyncRead + Unpin>(
    reader: &mut R,
    data: &mut Vec<u8>,
    mut sequence: u8,
    limit: usize,
) -> io::Result<u8> {
    data.clear();
    loop {
        let mut header = [0; 4];
        reader.read_exact(&mut header).await?;
        if header[3] != sequence {
            return Err(io::ErrorKind::InvalidData.into());
        }
        sequence = sequence.wrapping_add(1);
        let size =
            usize::from(header[0]) | usize::from(header[1]) << 8 | usize::from(header[2]) << 16;
        let end = data
            .len()
            .checked_add(size)
            .ok_or(io::ErrorKind::InvalidData)?;
        if end > limit {
            return Err(io::ErrorKind::InvalidData.into());
        }
        let start = data.len();
        data.resize(end, 0);
        reader.read_exact(&mut data[start..]).await?;
        if size < crate::MAX_PAYLOAD {
            return Ok(sequence);
        }
    }
}

/// Write a message without copying its payload. Buffer the underlying stream
/// when many small packets are sent.
pub async fn write_message<W: futures_util::io::AsyncWrite + Unpin>(
    writer: &mut W,
    mut payload: &[u8],
    sequence: &mut u8,
) -> io::Result<()> {
    use futures_util::io::AsyncWriteExt;
    loop {
        let size = payload.len().min(crate::MAX_PAYLOAD);
        let mut header = [0; 4];
        header[..3].copy_from_slice(&(size as u32).to_le_bytes()[..3]);
        header[3] = *sequence;
        *sequence = sequence.wrapping_add(1);
        writer.write_all(&header).await?;
        writer.write_all(&payload[..size]).await?;
        payload = &payload[size..];
        if size < crate::MAX_PAYLOAD {
            return Ok(());
        }
    }
}

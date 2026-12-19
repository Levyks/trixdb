use std::io;

use futures_util::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// Buffered classic-protocol transport over any futures-io stream. A command
/// is borrowed until the next read; pipelined bytes remain in the buffer.
pub struct Transport<S> {
    stream: S,
    input: Vec<u8>,
    consumed: usize,
    continuation: Vec<u8>,
    output: Vec<u8>,
    limit: usize,
    written: usize,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Transport<S> {
    pub fn new(stream: S, limit: usize) -> Self {
        Self {
            stream,
            input: Vec::with_capacity(8192),
            consumed: 0,
            continuation: Vec::new(),
            output: Vec::with_capacity(8192),
            limit,
            written: 0,
        }
    }

    /// Read one complete message, preserving any following packets.
    pub async fn read(&mut self, sequence: u8) -> io::Result<(&[u8], u8)> {

        loop {
            let complete = crate::decode(&self.input[self.consumed..], &mut self.continuation, sequence, self.limit)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{e:?}")))?
                .is_some();
            if complete {
                let message = crate::decode(&self.input[self.consumed..], &mut self.continuation, sequence, self.limit)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{e:?}")))?
                    .expect("validated complete message");
                self.consumed += message.consumed;
                return Ok((message.payload, message.next_sequence));
            }
            if self.consumed != 0 {
                self.input.drain(..self.consumed);
                self.consumed = 0;
            }
            // Read into stack storage so cancellation cannot leave unreceived
            // bytes in the persistent input buffer.
            let mut chunk = [0; 8192];
            let n = self.stream.read(&mut chunk).await?;
            if n == 0 { return Err(io::ErrorKind::UnexpectedEof.into()); }
            self.input.extend_from_slice(&chunk[..n]);
        }
    }

    pub fn packet<'a>(&'a mut self, sequence: &'a mut u8) -> crate::output::Packet<'a>
    {
        crate::output::Packet::new(&mut self.output, sequence)
    }

    pub async fn flush(&mut self) -> io::Result<()> {
        while self.written < self.output.len() {
            let n = self.stream.write(&self.output[self.written..]).await?;
            if n == 0 { return Err(io::ErrorKind::WriteZero.into()); }
            self.written += n;
        }
        self.stream.flush().await?;
        self.output.clear();
        self.written = 0;
        Ok(())
    }

    pub fn into_inner(self) -> S { self.stream }
}



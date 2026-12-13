import sys
sys.stdout.reconfigure(encoding='utf-8', errors='replace')
p = '../tnswire/src/tns.rs'
s = open(p, encoding='utf-8').read()

# ---- replace read_exact with the fill-based decoder primitives ----
start = s.find('    async fn read_exact(&mut self, buf: &mut [u8]) -> Result<()> {')
end = s.find('    /// Read one complete TTC request.')
assert start > 0 and end > start

new_primitives = '''    /// Top up the decoder buffer with one socket read. Cancellation-safe:
    /// either the read completes and the bytes are owned by the persistent
    /// buffer, or the future is dropped having consumed nothing. Never reads
    /// more than one socket segment — anything already sent by the peer for
    /// subsequent messages simply waits in the buffer.
    async fn fill_incoming(&mut self) -> Result<()> {
        const READ_CHUNK: usize = 16 * 1024;
        let read = async {
            self.incoming.reserve(READ_CHUNK);
            let spare = self.incoming.spare_capacity_mut();
            let buf = unsafe {
                // spare_capacity_mut exposes uninitialized memory; read()
                // writes at most n bytes and we only advance past those.
                core::slice::from_raw_parts_mut(spare.as_ptr() as *mut u8, spare.len().min(READ_CHUNK))
            };
            let n = match &mut self.inner {
                TnsInner::Plain(s) => AsyncReadExt::read(s, buf).await?,
                TnsInner::Tls(s) => AsyncReadExt::read(&mut **s, buf).await?,
            };
            if n == 0 {
                return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "eof"));
            }
            unsafe { self.incoming.advance_mut(n) };
            Ok(())
        };
        match self.idle_timeout {
            Some(idle_timeout) => match timeout(idle_timeout, read).await {
                Ok(Ok(())) => Ok(()),
                Ok(Err(error)) => Err(error.into()),
                Err(_) => Err(Error::Protocol(format!(
                    "TNS peer was idle for {} seconds while a packet was incomplete",
                    idle_timeout.as_secs()
                ))),
            },
            None => {
                read.await?;
                Ok(())
            }
        }
    }

    /// Does the buffer already hold bytes of a further packet?
    fn buffered_bytes_pending(&self) -> bool {
        !self.incoming.is_empty()
    }

    /// Probe whether more bytes arrive within `wait`, leaving whatever
    /// arrives inside the decoder buffer. `false` on timeout or EOF.
    async fn probe_incoming(&mut self, wait: Duration) -> Result<bool> {
        if self.buffered_bytes_pending() {
            return Ok(true);
        }
        match timeout(wait, self.fill_incoming()).await {
            Ok(Ok(())) => Ok(true),
            // A timeout is inconclusive rather than fatal; EOF means no
            // continuation can ever arrive, which the caller treats as none.
            Ok(Err(Error::Io(e))) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(false),
            Ok(Err(e)) => Err(e),
            Err(_) => Ok(false),
        }
    }

'''
s = s[:start] + new_primitives + s[end:]
open(p, 'w', encoding='utf-8').write(s)
print('primitives written')

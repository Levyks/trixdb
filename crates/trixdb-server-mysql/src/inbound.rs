//! Bounds what one client can make the server buffer (G20.A).
//!
//! `opensrv-mysql` reassembles multi-packet commands and accumulates
//! `COM_STMT_SEND_LONG_DATA` chunks without a ceiling. This meter watches the
//! raw byte stream on its way in, follows the packet framing and refuses the
//! connection once either a single command or the pending long data passes the
//! budget.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use std::collections::HashMap;
use std::io;

const HEADER: usize = 4;
const FULL_PACKET: usize = 0x00ff_ffff;
const COM_STMT_EXECUTE: u8 = 0x17;
const COM_STMT_SEND_LONG_DATA: u8 = 0x18;
const COM_STMT_CLOSE: u8 = 0x19;
const COM_STMT_RESET: u8 = 0x1a;
/// Command byte plus the statement id that follows it.
const PREFIX: usize = 5;

pub(crate) struct InboundMeter {
    budget: usize,
    header: [u8; HEADER],
    header_len: usize,
    /// Payload bytes of the current packet still to come.
    remaining: usize,
    /// Declared payload bytes of the current command across its packets.
    command_len: usize,
    continued: bool,
    /// Set while the current packet starts a client command (sequence 0).
    starts_command: bool,
    prefix: [u8; PREFIX],
    prefix_len: usize,
    /// Long data waiting for an execute, per statement id.
    long_data: HashMap<u32, usize>,
    long_total: usize,
}

impl InboundMeter {
    pub(crate) fn new(budget: usize) -> Self {
        Self {
            budget,
            header: [0; HEADER],
            header_len: 0,
            remaining: 0,
            command_len: 0,
            continued: false,
            starts_command: false,
            prefix: [0; PREFIX],
            prefix_len: 0,
            long_data: HashMap::new(),
            long_total: 0,
        }
    }

    fn over(&self, what: &str) -> io::Error {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "mysql {what} exceeds the {} byte inbound budget",
                self.budget
            ),
        )
    }

    pub(crate) fn observe(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            if self.remaining == 0 {
                let take = (HEADER - self.header_len).min(bytes.len());
                self.header[self.header_len..self.header_len + take]
                    .copy_from_slice(&bytes[..take]);
                self.header_len += take;
                bytes = &bytes[take..];
                if self.header_len < HEADER {
                    break;
                }
                self.header_len = 0;
                let len = usize::from(self.header[0])
                    | usize::from(self.header[1]) << 8
                    | usize::from(self.header[2]) << 16;
                if !self.continued {
                    self.command_len = 0;
                    self.prefix_len = 0;
                    self.starts_command = self.header[3] == 0;
                }
                self.continued = len == FULL_PACKET;
                self.command_len = self.command_len.saturating_add(len);
                if self.command_len > self.budget {
                    return Err(self.over("command"));
                }
                self.remaining = len;
                if len == 0 && !self.continued {
                    self.finish_command()?;
                }
                continue;
            }
            let take = self.remaining.min(bytes.len());
            let copy = (PREFIX - self.prefix_len).min(take);
            self.prefix[self.prefix_len..self.prefix_len + copy].copy_from_slice(&bytes[..copy]);
            self.prefix_len += copy;
            bytes = &bytes[take..];
            self.remaining -= take;
            if self.remaining == 0 && !self.continued {
                self.finish_command()?;
            }
        }
        Ok(())
    }

    fn finish_command(&mut self) -> io::Result<()> {
        if !self.starts_command || self.prefix_len < PREFIX {
            return Ok(());
        }
        let [command, a, b, c, d] = self.prefix;
        let statement = u32::from_le_bytes([a, b, c, d]);
        match command {
            COM_STMT_SEND_LONG_DATA => {
                // Command byte, statement id and parameter index are framing.
                let data = self.command_len.saturating_sub(PREFIX + 2);
                let entry = self.long_data.entry(statement).or_default();
                *entry = entry.saturating_add(data);
                self.long_total = self.long_total.saturating_add(data);
                if self.long_total > self.budget {
                    return Err(self.over("pending long data"));
                }
            }
            COM_STMT_EXECUTE | COM_STMT_CLOSE | COM_STMT_RESET => {
                if let Some(released) = self.long_data.remove(&statement) {
                    self.long_total = self.long_total.saturating_sub(released);
                }
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(seq: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = (payload.len() as u32).to_le_bytes()[..3].to_vec();
        out.push(seq);
        out.extend_from_slice(payload);
        out
    }

    fn command(code: u8, statement: u32, extra: usize) -> Vec<u8> {
        let mut payload = vec![code];
        payload.extend_from_slice(&statement.to_le_bytes());
        payload.resize(PREFIX + extra, 0);
        packet(0, &payload)
    }

    #[test]
    fn an_oversized_command_is_refused_before_its_body_arrives() {
        let mut meter = InboundMeter::new(64);
        meter.observe(&packet(0, &[3; 64])).unwrap();
        assert!(meter.observe(&packet(0, &[3; 65])[..HEADER]).is_err());
    }

    #[test]
    fn long_data_accumulates_per_statement_until_that_statement_executes() {
        let mut meter = InboundMeter::new(100);
        // 2 bytes of parameter index plus 40 of data, delivered one byte at a time.
        for byte in command(COM_STMT_SEND_LONG_DATA, 1, 42) {
            meter.observe(&[byte]).unwrap();
        }
        meter
            .observe(&command(COM_STMT_SEND_LONG_DATA, 1, 42))
            .unwrap();
        // Executing another statement releases nothing of statement 1.
        meter.observe(&command(COM_STMT_EXECUTE, 2, 0)).unwrap();
        assert!(
            meter
                .observe(&command(COM_STMT_SEND_LONG_DATA, 1, 42))
                .is_err()
        );

        let mut meter = InboundMeter::new(100);
        for _ in 0..10 {
            meter
                .observe(&command(COM_STMT_SEND_LONG_DATA, 1, 92))
                .unwrap();
            meter.observe(&command(COM_STMT_EXECUTE, 1, 0)).unwrap();
        }
    }

    /// Fixed-seed malformed frame streams: arbitrary header bytes, lying
    /// lengths, fragmented delivery and zero-length packets must never panic
    /// and may only fail as an inbound-budget `InvalidData` error.
    #[test]
    fn inbound_meter_never_panics_on_fuzzed_frame_streams() {
        const SEED: u64 = 0x510e_527f_ade6_82d1;
        let mut state = SEED;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for case in 0..2000 {
            let budget = 1 + (next() as usize % 512);
            let mut meter = InboundMeter::new(budget);
            let mut stream = Vec::new();
            let pieces = 1 + (next() as usize % 8);
            for _ in 0..pieces {
                if next() & 1 == 0 {
                    // A syntactically plausible packet with a random declared
                    // length and random sequence/payload bytes.
                    let payload_len = (next() as usize) % 96;
                    let declared = if next() % 7 == 0 {
                        (next() as u32) & 0x00ff_ffff
                    } else {
                        payload_len as u32
                    };
                    stream.extend_from_slice(&declared.to_le_bytes()[..3]);
                    stream.push((next() >> 24) as u8);
                    let actual = ((next() as usize) % 128).min(payload_len + 16);
                    for _ in 0..actual {
                        stream.push((next() >> 32) as u8);
                    }
                } else {
                    let len = (next() as usize) % 48;
                    for _ in 0..len {
                        stream.push((next() >> 40) as u8);
                    }
                }
            }
            let mut offset = 0;
            while offset < stream.len() {
                let chunk = (1 + (next() as usize % 17)).min(stream.len() - offset);
                let result = meter.observe(&stream[offset..offset + chunk]);
                if let Err(error) = result {
                    assert_eq!(
                        error.kind(),
                        io::ErrorKind::InvalidData,
                        "case {case}: budget rejection must be InvalidData"
                    );
                    break;
                }
                offset += chunk;
            }
        }
    }
}

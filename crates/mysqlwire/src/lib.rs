#![forbid(unsafe_code)]

//! MySQL classic protocol framing. The caller owns the receive buffer and
//! reusable continuation storage, so a contiguous message needs no copy.

pub const MAX_PAYLOAD: usize = 0x00ff_ffff;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameError {
    Sequence { expected: u8, actual: u8 },
    Limit,
}

/// A complete logical message. `consumed` includes all packet headers.
pub struct Message<'a> {
    pub payload: &'a [u8],
    pub consumed: usize,
    pub next_sequence: u8,
}

/// Decode without consuming input. Incomplete input returns None. The caller
/// may append more bytes and retry. Continuations use caller-owned scratch.
pub fn decode<'a>(
    input: &'a [u8],
    scratch: &'a mut Vec<u8>,
    sequence: u8,
    limit: usize,
) -> Result<Option<Message<'a>>, FrameError> {
    let mut offset = 0;
    let mut total = 0usize;
    let mut expected = sequence;
    loop {
        let Some(header) = input.get(offset..offset + 4) else {
            return Ok(None);
        };
        let len =
            usize::from(header[0]) | usize::from(header[1]) << 8 | usize::from(header[2]) << 16;
        if header[3] != expected {
            return Err(FrameError::Sequence {
                expected,
                actual: header[3],
            });
        }
        total = total.checked_add(len).ok_or(FrameError::Limit)?;
        if total > limit {
            return Err(FrameError::Limit);
        }
        let start = offset + 4;
        let end = start.checked_add(len).ok_or(FrameError::Limit)?;
        let Some(payload) = input.get(start..end) else {
            return Ok(None);
        };
        expected = expected.wrapping_add(1);
        if offset == 0 && len < MAX_PAYLOAD {
            return Ok(Some(Message {
                payload,
                consumed: end,
                next_sequence: expected,
            }));
        }
        offset = end;
        if len < MAX_PAYLOAD {
            // Copy only after the entire message has been validated.
            scratch.clear();
            scratch.reserve(total);
            let mut pos = 0;
            while pos < offset {
                let h = &input[pos..pos + 4];
                let n = usize::from(h[0]) | usize::from(h[1]) << 8 | usize::from(h[2]) << 16;
                scratch.extend_from_slice(&input[pos + 4..pos + 4 + n]);
                pos += 4 + n;
            }
            return Ok(Some(Message {
                payload: scratch,
                consumed: offset,
                next_sequence: expected,
            }));
        }
    }
}

/// Append a logical message to a reusable output buffer. Exact multiples of
/// the packet maximum require a final empty packet.
pub fn encode(payload: &[u8], sequence: &mut u8, out: &mut Vec<u8>) {
    let mut rest = payload;
    loop {
        let n = rest.len().min(MAX_PAYLOAD);
        out.extend_from_slice(&(n as u32).to_le_bytes()[..3]);
        out.push(*sequence);
        *sequence = sequence.wrapping_add(1);
        out.extend_from_slice(&rest[..n]);
        rest = &rest[n..];
        if n < MAX_PAYLOAD {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fragmented_and_coalesced() {
        let input = [3, 0, 0, 255, 3, b'a', b'b', 1, 0, 0, 0, 1];
        let mut scratch = Vec::new();
        for n in 0..7 {
            assert!(decode(&input[..n], &mut scratch, 255, 3).unwrap().is_none());
        }
        let msg = decode(&input, &mut scratch, 255, 3).unwrap().unwrap();
        assert_eq!(msg.payload, &[3, b'a', b'b']);
        assert_eq!(msg.next_sequence, 0);
        assert_eq!(msg.consumed, 7);
        assert_eq!(
            decode(&input[7..], &mut scratch, 0, 3)
                .unwrap()
                .unwrap()
                .payload,
            &[1]
        );
    }

    #[test]
    fn rejects_header_before_body() {
        let mut scratch = Vec::new();
        assert!(matches!(
            decode(&[4, 0, 0, 0], &mut scratch, 0, 3),
            Err(FrameError::Limit)
        ));
        assert!(matches!(
            decode(&[4, 0, 0, 2], &mut scratch, 0, 9),
            Err(FrameError::Sequence { .. })
        ));
    }

    #[test]
    fn exact_maximum_has_empty_terminator() {
        let data = vec![42; MAX_PAYLOAD];
        let mut bytes = Vec::new();
        let mut seq = 254;
        encode(&data, &mut seq, &mut bytes);
        assert_eq!(&bytes[bytes.len() - 4..], &[0, 0, 0, 255]);
        assert_eq!(seq, 0);
        let mut scratch = Vec::new();
        assert!(
            decode(&bytes[..bytes.len() - 4], &mut scratch, 254, MAX_PAYLOAD)
                .unwrap()
                .is_none()
        );
        let msg = decode(&bytes, &mut scratch, 254, MAX_PAYLOAD)
            .unwrap()
            .unwrap();
        assert_eq!(msg.payload, data);
        assert_eq!(msg.next_sequence, 0);
    }
}

pub mod command;
pub mod handshake;
pub mod output;
pub mod params;

#[cfg(feature = "transport")]
pub mod transport;

#[cfg(feature = "tokio")]
pub use tokio_util::compat::{TokioAsyncReadCompatExt, TokioAsyncWriteCompatExt};
pub mod resultset;

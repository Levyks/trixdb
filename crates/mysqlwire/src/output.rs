use crate::MAX_PAYLOAD;

/// Append a length-encoded integer.
pub fn length(out: &mut Vec<u8>, value: u64) {
    match value {
        0..=250 => out.push(value as u8),
        251..=0xffff => {
            out.push(0xfc);
            out.extend_from_slice(&(value as u16).to_le_bytes());
        }
        0x1_0000..=0xff_ffff => {
            out.push(0xfd);
            out.extend_from_slice(&value.to_le_bytes()[..3]);
        }
        _ => {
            out.push(0xfe);
            out.extend_from_slice(&value.to_le_bytes());
        }
    }
}

pub fn bytes(out: &mut Vec<u8>, value: &[u8]) {
    length(out, value.len() as u64);
    out.extend_from_slice(value);
}

/// Build a packet directly in the output buffer. Dropping an unfinished
/// packet rolls back the appended bytes. Sequence advances only on finish.
pub struct Packet<'a> {
    out: &'a mut Vec<u8>,
    sequence: &'a mut u8,
    start: usize,
    finished: bool,
}

impl<'a> Packet<'a> {
    pub fn new(out: &'a mut Vec<u8>, sequence: &'a mut u8) -> Self {
        let start = out.len();
        out.extend_from_slice(&[0; 4]);
        Self {
            out,
            sequence,
            start,
            finished: false,
        }
    }

    pub fn payload(&mut self) -> &mut Vec<u8> {
        self.out
    }

    pub fn finish(mut self) {
        let size = self.out.len() - self.start - 4;
        if size < MAX_PAYLOAD {
            self.out[self.start..self.start + 3].copy_from_slice(&(size as u32).to_le_bytes()[..3]);
            self.out[self.start + 3] = *self.sequence;
            *self.sequence = self.sequence.wrapping_add(1);
        } else {
            // Large packets are uncommon. Reframe in place from the end to
            // avoid another full-sized allocation.
            let count = size / MAX_PAYLOAD + 1;
            let initial = *self.sequence;
            self.out.resize(self.out.len() + (count - 1) * 4, 0);
            for index in (0..count).rev() {
                let source = self.start + 4 + index * MAX_PAYLOAD;
                let n = (size - index * MAX_PAYLOAD).min(MAX_PAYLOAD);
                let dest = source + index * 4;
                self.out.copy_within(source..source + n, dest);
                let header = dest - 4;
                self.out[header..header + 3].copy_from_slice(&(n as u32).to_le_bytes()[..3]);
                self.out[header + 3] = initial.wrapping_add(index as u8);
            }
            *self.sequence = initial.wrapping_add(count as u8);
        }
        self.finished = true;
    }
}

impl Drop for Packet<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.out.truncate(self.start);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn golden_lengths_and_rollback() {
        let mut out = Vec::new();
        let mut seq = 255;
        {
            let mut packet = Packet::new(&mut out, &mut seq);
            bytes(packet.payload(), b"abc");
            packet.finish();
        }
        assert_eq!(out, [4, 0, 0, 255, 3, b'a', b'b', b'c']);
        drop(Packet::new(&mut out, &mut seq));
        assert_eq!(out.len(), 8);
        assert_eq!(seq, 0);
        let mut lengths = Vec::new();
        for n in [250, 251, 65536, 16777216] {
            length(&mut lengths, n);
        }
        assert_eq!(
            lengths,
            [250, 252, 251, 0, 253, 0, 0, 1, 254, 0, 0, 0, 1, 0, 0, 0, 0]
        );
    }

    #[test]
    fn large_packet_matches_framing() {
        let data = vec![42; MAX_PAYLOAD + 17];
        let mut out = Vec::new();
        let mut seq = 254;
        let mut packet = Packet::new(&mut out, &mut seq);
        packet.payload().extend_from_slice(&data);
        packet.finish();
        let mut expected = Vec::new();
        let mut expected_seq = 254;
        crate::encode(&data, &mut expected_seq, &mut expected);
        assert_eq!(out, expected);
        assert_eq!(seq, expected_seq);
    }
}

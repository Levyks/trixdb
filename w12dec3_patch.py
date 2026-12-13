import sys, re
sys.stdout.reconfigure(encoding='utf-8', errors='replace')
p = '../tnswire/src/tns.rs'
s = open(p, encoding='utf-8').read()
NL = chr(10)

# ---- rewrite append_continuation + continuation_pending to probe_incoming ----
start = s.find('    /// Append the next DATA packet\'s payload')
end = s.find('    pub async fn read_packet(&mut self) -> Result<Packet> {')
assert start > 0 and end > start, (start, end)
new_probes = '''    /// Append the next DATA packet's payload (minus its data flags) to
    /// `payload` if one arrives within `wait`; `false` when none does. Used
    /// when a request's content says more bytes are coming (ojdbc sends a
    /// long SQL text in packets after a short header packet).
    pub async fn append_continuation(
        &mut self,
        payload: &mut Vec<u8>,
        wait: Duration,
    ) -> Result<bool> {
        if !self.probe_incoming(wait).await? {
            return Ok(false);
        }
        let next = self.read_packet().await?;
        if next.packet_type != PacketType::Data {
            self.pushback = Some(next);
            return Ok(false);
        }
        payload.extend_from_slice(next.payload.get(2..).unwrap_or_default());
        Ok(true)
    }

    /// Does another packet start within [`CONTINUATION_WAIT`]?
    async fn continuation_pending(&mut self) -> Result<bool> {
        self.probe_incoming(CONTINUATION_WAIT).await
    }

'''
s = s[:start] + new_probes + s[end:]

# ---- rewrite read_packet as the extraction loop ----
start = s.find('    pub async fn read_packet(&mut self) -> Result<Packet> {')
end = s.find('    pub async fn write_packet(')
assert start > 0 and end > start
new_read = '''    /// Extract one complete packet from the persistent decoder buffer,
    /// filling it with cancellation-safe reads as needed. Dropping this
    /// future at any point — including mid-header inside `race_break` —
    /// consumes nothing: bytes leave the buffer only when a whole frame is
    /// present.
    pub async fn read_packet(&mut self) -> Result<Packet> {
        if let Some(p) = self.pushback.take() {
            return Ok(p);
        }
        loop {
            match frame_requirement(&self.incoming, self.mode, self.oci_client)? {
                FrameRequirement::Complete(total) => {
                    let frame = self.incoming.split_to(total);
                    let header: &[u8] = &frame[..8];
                    let (length, used_small_header) = packet_length(
                        header.try_into().expect("8 header bytes"),
                        self.mode,
                    );
                    let packet_type = PacketType::try_from(header[4])?;
                    let flags = header[5];
                    let payload = frame[8..].to_vec();
                    tracing::debug!(
                        ?packet_type,
                        length,
                        used_small_header,
                        payload_len = payload.len(),
                        "TNS packet read"
                    );
                    if std::env::var("TNSWIRE_WIRE_DUMP").is_ok() {
                        eprintln!(
                            "<< {:?} len={} payload={}",
                            packet_type,
                            length,
                            hex_dump(&payload)
                        );
                    }
                    return Ok(Packet {
                        packet_type,
                        flags,
                        wire_len: length,
                        payload: Bytes::from(payload),
                    });
                }
                FrameRequirement::Incomplete => {
                    self.fill_incoming().await?;
                }
            }
        }
    }

'''
s = s[:start] + new_read + s[end:]
open(p, 'w', encoding='utf-8').write(s)
print('read_packet rewritten')

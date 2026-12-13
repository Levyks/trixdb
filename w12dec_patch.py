import sys
sys.stdout.reconfigure(encoding='utf-8', errors='replace')
p = '../tnswire/src/tns.rs'
s = open(p, encoding='utf-8').read()
NL = chr(10)

# ---- 1. TnsStream fields: replace lookahead with the persistent incoming buffer ----
old = """pub struct TnsStream {
    inner: TnsInner,
    mode: SduMode,
    idle_timeout: Option<Duration>,
    /// OCI thick clients frame their Fetch request with the full declared
    /// length and little-endian fixed fields, so the oracle-rs frame-completion
    /// fixup below must be skipped for them.
    oci_client: bool,
    /// A byte already read from the socket while probing for a continuation.
    lookahead: Option<u8>,
    /// A complete non-DATA packet read while probing for a continuation.
    pushback: Option<Packet>,
}"""
new = """pub struct TnsStream {
    inner: TnsInner,
    mode: SduMode,
    idle_timeout: Option<Duration>,
    /// OCI thick clients frame their Fetch request with the full declared
    /// length and little-endian fixed fields, so the oracle-rs frame-completion
    /// fixup below must be skipped for them.
    oci_client: bool,
    /// Persistent per-connection decoder buffer (W1.2). Bytes arrive here in
    /// single cancellation-safe reads and leave only when a complete frame —
    /// header, payload and any frame-completion shortfall — is present, so a
    /// `read_packet` future dropped at any point in its lifecycle consumes
    /// nothing. Subsequent messages already received simply wait in the
    /// buffer.
    incoming: BytesMut,
    /// A complete non-DATA packet read while probing for a continuation.
    pushback: Option<Packet>,
}"""
assert old in s
s = s.replace(old, new, 1)

# constructors
s = s.replace("""            oci_client: false,
            lookahead: None,
            pushback: None,
        }""", """            oci_client: false,
            incoming: BytesMut::new(),
            pushback: None,
        }""")

open(p, 'w', encoding='utf-8').write(s)
print('fields done')

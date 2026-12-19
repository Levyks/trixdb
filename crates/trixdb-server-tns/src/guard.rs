//! Defensive transport guard for the TNS/TTC wire adapter.
//!
//! `tnswire` currently trusts two request counts when it preallocates: the
//! iteration count of an OCI REEXECUTE array bind and the bind count in a thin
//! Execute header. A malformed client frame can turn either into an enormous
//! `Vec::with_capacity` before any payload byte is decoded. The sibling crate
//! is external to this repository, so this module wraps its runtime stream and
//! rejects those unsafe shapes at the packet boundary, before the decoders see
//! them. Valid frames, including fragmented Execute frames, pass unchanged.

#[allow(unused_imports)]
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use futures_io::{AsyncRead, AsyncWrite};
use tnswire::profile::WireProfile;
use tnswire::runtime::{AsyncRuntime, AsyncTcpListener};
use tnswire::wire::{self, ProtocolRequest};

/// Maximum TNS packet size accepted by the wire crate.
const MAX_TNS_PACKET_SIZE: usize = 64 * 1024 * 1024;
/// Prefix retained from each DATA packet for structural validation.
const CAPTURE_LIMIT: usize = 64 * 1024;
/// Maximum prefix copied into normalized TTC validation (all guarded fields
/// live in the first 64 bytes).
const VALIDATION_PREFIX: usize = 256;
/// Maximum array iterations accepted for OCI REEXECUTE, matching the bound
/// already enforced by `tnswire::wire::parse_execute_request_oci`.
const MAX_ARRAY_ITERS: u32 = 1_000_000;
/// Oracle's per-statement bind limit (ORA-01745 above it), matching the limit
/// `tnswire::wire` enforces only after preallocating the vector.
const MAX_BINDS: usize = 65_535;
/// Server-side continuation wait for fragmented thin Execute frames.
const CONTINUATION_WAIT: Duration = Duration::from_secs(5);
/// Maximum raw prefix retained while stitching a fragmented thin Execute.
const PENDING_PREFIX_LIMIT: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SduMode {
    Small,
    Large,
}

/// Runtime wrapper that routes every accepted connection through `GuardedStream`.
#[derive(Clone)]
pub(crate) struct GuardedRuntime<R> {
    inner: R,
}

impl<R: AsyncRuntime> GuardedRuntime<R> {
    pub(crate) fn new(inner: R) -> Self {
        Self { inner }
    }
}

pub(crate) struct GuardedListener<R: AsyncRuntime> {
    inner: R::Listener,
}

impl<R: AsyncRuntime> GuardedListener<R> {
    pub(crate) fn new(inner: R::Listener) -> Self {
        Self { inner }
    }
}

impl<R: AsyncRuntime> AsyncTcpListener for GuardedListener<R> {
    type Stream = GuardedStream<R::Stream>;

    async fn accept(&self) -> io::Result<(Self::Stream, SocketAddr)> {
        let (stream, addr) = self.inner.accept().await?;
        Ok((GuardedStream::new(stream), addr))
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.inner.local_addr()
    }
}

impl<R: AsyncRuntime> AsyncRuntime for GuardedRuntime<R> {
    type Stream = GuardedStream<R::Stream>;
    type Listener = GuardedListener<R>;
    type JoinHandle<T: Send + 'static> = R::JoinHandle<T>;

    #[allow(clippy::manual_async_fn)]
    fn bind<'a>(
        &'a self,
        addr: &'a str,
    ) -> impl Future<Output = io::Result<Self::Listener>> + Send + 'a {
        async move {
            let inner = self.inner.bind(addr).await?;
            Ok(GuardedListener { inner })
        }
    }

    fn spawn<F>(&self, future: F) -> Self::JoinHandle<F::Output>
    where
        F: Future + Send + 'static,
        F::Output: Send + 'static,
    {
        self.inner.spawn(future)
    }

    fn sleep(&self, duration: Duration) -> impl Future<Output = ()> + Send + 'static {
        self.inner.sleep(duration)
    }

    fn spawn_blocking<F, T>(&self, f: F) -> Self::JoinHandle<T>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        self.inner.spawn_blocking(f)
    }

    fn set_keepalive(&self, stream: &Self::Stream, keepalive: bool) -> io::Result<()> {
        self.inner.set_keepalive(&stream.inner, keepalive)
    }

    fn send_out_of_band(&self, stream: &Self::Stream, byte: u8) -> io::Result<usize> {
        self.inner.send_out_of_band(&stream.inner, byte)
    }
}

/// Bidirectional byte stream wrapper that validates inbound TNS packets before
/// releasing them to the protocol decoder.
pub(crate) struct GuardedStream<S> {
    inner: S,
    guard: TnsGuard,
    out_header: [u8; 8],
    out_header_len: usize,
    out_remaining: usize,
}

impl<S> GuardedStream<S> {
    pub(crate) fn new(inner: S) -> Self {
        Self {
            inner,
            guard: TnsGuard::new(),
            out_header: [0; 8],
            out_header_len: 0,
            out_remaining: 0,
        }
    }

    /// Observe bytes written by the server to detect the ACCEPT packet, after
    /// which the TNS framing switches from the small to the large SDU header.
    fn observe_outbound(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            if self.out_remaining > 0 {
                let take = self.out_remaining.min(bytes.len());
                self.out_remaining -= take;
                bytes = &bytes[take..];
                continue;
            }
            let take = (8 - self.out_header_len).min(bytes.len());
            self.out_header[self.out_header_len..self.out_header_len + take]
                .copy_from_slice(&bytes[..take]);
            self.out_header_len += take;
            bytes = &bytes[take..];
            if self.out_header_len == 8 {
                let header = self.out_header;
                self.out_header_len = 0;
                let length = packet_length(&header, self.guard.mode);
                if (8..=MAX_TNS_PACKET_SIZE).contains(&length) {
                    self.out_remaining = length - 8;
                }
                // PacketType::Accept == 2.
                if header[4] == 2 {
                    self.guard.note_accept();
                }
            }
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for GuardedStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut [u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.as_mut().get_mut();
        match Pin::new(&mut this.inner).poll_read(cx, buf) {
            Poll::Ready(Ok(read)) => {
                if let Err(error) = this.guard.feed(&buf[..read]) {
                    return Poll::Ready(Err(io::Error::new(io::ErrorKind::InvalidData, error)));
                }
                Poll::Ready(Ok(read))
            }
            Poll::Ready(Err(error)) => Poll::Ready(Err(error)),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for GuardedStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.as_mut().get_mut();
        match Pin::new(&mut this.inner).poll_write(cx, buf) {
            Poll::Ready(Ok(written)) => {
                this.observe_outbound(&buf[..written]);
                Poll::Ready(Ok(written))
            }
            other => other,
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.as_mut().get_mut().inner).poll_flush(cx)
    }

    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.as_mut().get_mut().inner).poll_close(cx)
    }
}

enum RawRead<T> {
    Value(T),
    NeedMore,
    Malformed,
}

struct PrefixReader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl PrefixReader<'_> {
    fn byte(&mut self) -> RawRead<u8> {
        match self.bytes.get(self.pos).copied() {
            Some(byte) => {
                self.pos += 1;
                RawRead::Value(byte)
            }
            None => RawRead::NeedMore,
        }
    }

    fn bytes(&mut self, len: usize) -> RawRead<&[u8]> {
        let Some(end) = self.pos.checked_add(len) else {
            return RawRead::Malformed;
        };
        if end > self.bytes.len() {
            return RawRead::NeedMore;
        }
        let slice = &self.bytes[self.pos..end];
        self.pos = end;
        RawRead::Value(slice)
    }

    fn u16_be(&mut self) -> RawRead<u16> {
        match self.bytes(2) {
            RawRead::Value(bytes) => RawRead::Value(u16::from_be_bytes([bytes[0], bytes[1]])),
            RawRead::NeedMore => RawRead::NeedMore,
            RawRead::Malformed => RawRead::Malformed,
        }
    }

    fn ub4(&mut self) -> RawRead<u32> {
        let length = match self.byte() {
            RawRead::Value(byte) => byte & 0x7f,
            RawRead::NeedMore => return RawRead::NeedMore,
            RawRead::Malformed => return RawRead::Malformed,
        };
        match length {
            0 => RawRead::Value(0),
            1 => match self.byte() {
                RawRead::Value(byte) => RawRead::Value(u32::from(byte)),
                other => other.map(u32::from),
            },
            2 => match self.u16_be() {
                RawRead::Value(value) => RawRead::Value(u32::from(value)),
                other => other.map(u32::from),
            },
            3 => match self.bytes(3) {
                RawRead::Value(bytes) => RawRead::Value(
                    (u32::from(bytes[0]) << 16) | (u32::from(bytes[1]) << 8) | u32::from(bytes[2]),
                ),
                other => other.map(|_| 0),
            },
            4 => match self.bytes(4) {
                RawRead::Value(bytes) => {
                    RawRead::Value(u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
                }
                other => other.map(|_| 0),
            },
            _ => RawRead::Malformed,
        }
    }
}

impl<T> RawRead<T> {
    fn map<U>(self, f: impl FnOnce(T) -> U) -> RawRead<U> {
        match self {
            RawRead::Value(value) => RawRead::Value(f(value)),
            RawRead::NeedMore => RawRead::NeedMore,
            RawRead::Malformed => RawRead::Malformed,
        }
    }
}

enum ThinCheck {
    Safe,
    NeedMore,
    Unsafe(String),
}

/// Walk the thin Execute header far enough to read `num_binds`, using the same
/// compact-field layout as `tnswire::wire::parse_execute_strict`. A malformed
/// or short header is left to the decoder's own error path; it errors before
/// reaching the preallocation. Only a successfully decoded excessive count is
/// rejected here.
fn thin_num_binds(prefix: &[u8]) -> ThinCheck {
    let mut reader = PrefixReader {
        bytes: prefix,
        pos: 0,
    };
    macro_rules! read {
        ($call:expr) => {
            match $call {
                RawRead::Value(value) => value,
                RawRead::NeedMore => return ThinCheck::NeedMore,
                RawRead::Malformed => return ThinCheck::Safe,
            }
        };
    }
    let _flags = read!(reader.u16_be());
    let _msg_type = read!(reader.byte());
    let _func = read!(reader.byte());
    let _seq = read!(reader.byte());
    let _exec_opts = read!(reader.ub4());
    let _cursor = read!(reader.ub4());
    let sql_ptr = read!(reader.byte());
    let sql_len = read!(reader.ub4());
    if sql_ptr == 0 || sql_len == 0 {
        return ThinCheck::Safe;
    }
    let _vector_ptr = read!(reader.byte());
    let _array_len = read!(reader.ub4());
    let _al8o4 = read!(reader.byte());
    let _al8o4l = read!(reader.byte());
    let _prefetch_buffer = read!(reader.ub4());
    let _prefetch_rows = read!(reader.ub4());
    let _max_long = read!(reader.ub4());
    let _binds_ptr = read!(reader.byte());
    let num_binds = read!(reader.ub4()) as usize;
    if num_binds > MAX_BINDS {
        ThinCheck::Unsafe(format!(
            "rejected thin Execute with {num_binds} binds (limit {MAX_BINDS})"
        ))
    } else {
        ThinCheck::Safe
    }
}

/// Guard the OCI Execute (`0x5E`) array iteration count that
/// `tnswire::wire::parse_execute_request_oci` reads after the SQL text and
/// uses to preallocate one row vector. The SQL end is located with the same
/// length-prefixed ASCII-run rule the wire crate uses; an oversized or
/// truncated frame that cannot be validated is rejected fail-closed.
fn oci_execute_safe(payload: &[u8], packet_len: usize, full_capture: bool) -> Result<(), String> {
    const KEYWORDS: [&[u8]; 24] = [
        b"SELECT",
        b"INSERT",
        b"UPDATE",
        b"DELETE",
        b"WITH ",
        b"MERGE ",
        b"BEGIN",
        b"DECLARE",
        b"ALTER",
        b"CREATE",
        b"DROP ",
        b"TRUNCATE",
        b"COMMENT",
        b"GRANT ",
        b"REVOKE",
        b"RENAME",
        b"CALL ",
        b"COMMIT",
        b"ROLLBACK",
        b"SAVEPOINT",
        b"SET ",
        b"LOCK ",
        b"REFRESH",
        b"ANALYZE",
    ];
    let graphic_run = |start: usize| -> usize {
        let mut end = start;
        while end < payload.len()
            && (payload[end].is_ascii_graphic()
                || payload[end] == b' '
                || payload[end] == b'\n'
                || payload[end] == b'\t'
                || payload[end] == b'\r'
                || payload[end] >= 0x80)
        {
            end += 1;
        }
        end - start
    };
    let is_keyword = |at: usize| -> bool {
        KEYWORDS.iter().any(|keyword| {
            payload.len().saturating_sub(at) >= keyword.len()
                && payload[at..at + keyword.len()].eq_ignore_ascii_case(keyword)
        })
    };
    let trimmed_run = |at: usize, run: usize| -> usize {
        let mut r = run;
        while r > 0 && (payload[at + r - 1] == b' ' || payload[at + r - 1] == b'\n') {
            r -= 1;
        }
        r
    };
    let mut fallback: Option<usize> = None;
    let mut sql_end: Option<usize> = None;
    for at in 4..payload.len() {
        if !is_keyword(at) {
            continue;
        }
        let run = graphic_run(at);
        let trimmed = trimmed_run(at, run);
        let one = payload[at - 1] as usize;
        let four = u32::from_be_bytes([
            payload[at - 4],
            payload[at - 3],
            payload[at - 2],
            payload[at - 1],
        ]) as usize;
        if trimmed > 0 && (one == trimmed || one == run || four == trimmed || four == run) {
            sql_end = Some(at + trimmed);
            break;
        }
        if fallback.is_none() {
            fallback = Some(at + trimmed.max(1));
        }
    }
    let Some(end) = sql_end.or(fallback) else {
        return if full_capture {
            Ok(())
        } else {
            Err("rejected oversized OCI Execute frame that could not be validated".into())
        };
    };
    let iters = payload
        .get(end + 4..end + 8)
        .map(|bytes| u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
        .unwrap_or(1);
    if iters > MAX_ARRAY_ITERS {
        return Err(format!(
            "rejected OCI Execute with {iters} array iterations (limit {MAX_ARRAY_ITERS})"
        ));
    }
    if iters > 1 {
        let remaining = packet_len.saturating_sub(end);
        if iters as usize > remaining {
            return Err(format!(
                "rejected OCI Execute with {iters} array iterations for {remaining} remaining frame bytes"
            ));
        }
    }
    Ok(())
}

struct HandshakeState {
    did_na: bool,
    proto: ProtocolRequest,
    compile_caps: Vec<u8>,
    runtime_caps: Vec<u8>,
    oci_dialect: bool,
    locked: bool,
}

struct PendingThin {
    prefix: Vec<u8>,
    started: Instant,
}

/// Stateful inbound TNS packet/prefix validator.
pub(crate) struct TnsGuard {
    mode: SduMode,
    header: [u8; 8],
    header_len: usize,
    remaining: usize,
    packet_type: u8,
    packet_payload_len: usize,
    capture: Vec<u8>,
    handshake: HandshakeState,
    pending_thin: Option<PendingThin>,
    /// The payload so far of an oracle-rs fetch request whose length fields
    /// run past its declared length, until where it ends is known.
    fetch_prefix: Option<Vec<u8>>,
    /// Bytes of such a request still to come past its declared length.
    fetch_extra: usize,
}

/// Where a thin fetch request's payload ends: after its two variable-length
/// fields (cursor id and row count) at payload offset 5, `None` until their
/// length bytes are present. oracle-rs counts its request two bytes short,
/// and tnswire's framing reads to this end; the guard must follow it or lose
/// its place in the stream.
fn fetch_payload_end(payload: &[u8]) -> Option<usize> {
    let mut end = 5usize;
    for _ in 0..2 {
        let length = (*payload.get(end)? & 0x7f) as usize;
        end += 1 + length;
    }
    Some(end)
}

/// Whether `payload` is a thin fetch request (TTC function message, fetch).
fn is_fetch(payload: &[u8]) -> bool {
    payload.get(2) == Some(&0x03) && payload.get(3) == Some(&0x05)
}

impl TnsGuard {
    pub(crate) fn new() -> Self {
        Self {
            mode: SduMode::Small,
            header: [0; 8],
            header_len: 0,
            remaining: 0,
            packet_type: 0,
            packet_payload_len: 0,
            capture: Vec::with_capacity(VALIDATION_PREFIX),
            handshake: HandshakeState {
                did_na: false,
                proto: ProtocolRequest::default(),
                compile_caps: Vec::new(),
                runtime_caps: Vec::new(),
                oci_dialect: false,
                locked: false,
            },
            pending_thin: None,
            fetch_prefix: None,
            fetch_extra: 0,
        }
    }

    fn note_accept(&mut self) {
        self.mode = SduMode::Large;
    }

    fn feed(&mut self, mut bytes: &[u8]) -> Result<(), String> {
        while !bytes.is_empty() {
            if self.fetch_extra > 0 {
                let take = self.fetch_extra.min(bytes.len());
                self.fetch_extra -= take;
                bytes = &bytes[take..];
                continue;
            }
            if let Some(prefix) = self.fetch_prefix.as_mut() {
                prefix.push(bytes[0]);
                bytes = &bytes[1..];
                if let Some(end) = fetch_payload_end(prefix) {
                    self.fetch_extra = end.saturating_sub(prefix.len());
                    self.fetch_prefix = None;
                } else if prefix.len() > 64 {
                    return Err("malformed fetch request length fields".into());
                }
                continue;
            }
            if self.remaining == 0 {
                let take = (8 - self.header_len).min(bytes.len());
                self.header[self.header_len..self.header_len + take]
                    .copy_from_slice(&bytes[..take]);
                self.header_len += take;
                bytes = &bytes[take..];
                if self.header_len < 8 {
                    continue;
                }
                self.header_len = 0;
                let header = self.header;
                let length = packet_length(&header, self.mode);
                if !(8..=MAX_TNS_PACKET_SIZE).contains(&length) {
                    return Err(format!("rejected invalid TNS packet length {length}"));
                }
                self.packet_type = header[4];
                self.packet_payload_len = length - 8;
                self.remaining = self.packet_payload_len;
                self.capture.clear();
                if self.remaining == 0 {
                    self.complete_packet()?;
                }
                continue;
            }
            let take = self.remaining.min(bytes.len());
            if self.capture.len() < CAPTURE_LIMIT {
                let copy = take.min(CAPTURE_LIMIT - self.capture.len());
                self.capture.extend_from_slice(&bytes[..copy]);
            }
            self.remaining -= take;
            bytes = &bytes[take..];
            if self.remaining == 0 {
                self.complete_packet()?;
                self.follow_fetch_tail();
            }
        }
        Ok(())
    }

    /// After a thin data packet, continue past its declared length when it is
    /// an oracle-rs fetch request whose fields run beyond it.
    fn follow_fetch_tail(&mut self) {
        const PACKET_DATA: u8 = 6;
        if self.packet_type != PACKET_DATA
            || self.handshake.oci_dialect
            || self.packet_payload_len > CAPTURE_LIMIT
            || !is_fetch(&self.capture)
        {
            return;
        }
        match fetch_payload_end(&self.capture) {
            Some(end) => self.fetch_extra = end.saturating_sub(self.capture.len()),
            None => self.fetch_prefix = Some(self.capture.clone()),
        }
    }

    fn complete_packet(&mut self) -> Result<(), String> {
        const PACKET_DATA: u8 = 6;
        if self.packet_type != PACKET_DATA {
            self.pending_thin = None;
            return Ok(());
        }
        let full_capture = self.packet_payload_len <= CAPTURE_LIMIT;
        let data = self.capture.as_slice();

        if let Some(mut pending) = self.pending_thin.take()
            && pending.started.elapsed() <= CONTINUATION_WAIT
        {
            // The server's append_continuation strips the two data-flag
            // bytes from each continuation packet.
            let continuation = data.get(2..).unwrap_or_default();
            let room = PENDING_PREFIX_LIMIT.saturating_sub(pending.prefix.len());
            pending
                .prefix
                .extend_from_slice(&continuation[..continuation.len().min(room)]);
            match thin_num_binds(&pending.prefix) {
                ThinCheck::Unsafe(reason) => return Err(reason),
                ThinCheck::Safe => return Ok(()),
                ThinCheck::NeedMore => {
                    pending.started = Instant::now();
                    self.pending_thin = Some(pending);
                    return Ok(());
                }
            }
        }
        // A stale pending prefix was dropped: treat this packet as a new message.

        if !self.handshake.locked && self.packet_payload_len <= CAPTURE_LIMIT && data.len() >= 3 {
            if wire::is_ano_negotiation(data) {
                self.handshake.did_na = true;
            } else {
                match data[2] {
                    0x01 => {
                        if let Ok(proto) = wire::parse_protocol_request(data) {
                            self.handshake.proto = proto;
                            self.handshake.oci_dialect = WireProfile::new(
                                self.handshake.did_na,
                                &self.handshake.proto,
                                Vec::new(),
                                Vec::new(),
                            )
                            .probably_oci_at_protocol();
                        }
                    }
                    0x02 => {
                        if let Ok((compile, runtime)) = wire::parse_data_types_caps(data) {
                            self.handshake.compile_caps = compile;
                            self.handshake.runtime_caps = runtime;
                            self.handshake.oci_dialect = WireProfile::new(
                                self.handshake.did_na,
                                &self.handshake.proto,
                                self.handshake.compile_caps.clone(),
                                self.handshake.runtime_caps.clone(),
                            )
                            .oci_dialect();
                        }
                    }
                    0x03 => self.handshake.locked = true,
                    _ => {}
                }
            }
        }

        let had_piggyback = data.get(2) == Some(&0x11);
        // Most packets cannot carry a guarded execute or reexecute. The
        // validation prefix can borrow the capture in the ordinary case.
        if !had_piggyback
            && (data.get(2) != Some(&0x03) || !matches!(data.get(3), Some(0x04 | 0x4e | 0x5e)))
        {
            return Ok(());
        }
        let mut normalized_storage = [0u8; VALIDATION_PREFIX + 2];
        let normalized = if had_piggyback {
            if !full_capture {
                return Err("rejected oversized piggyback request".into());
            }
            match wire::strip_piggyback(data) {
                Some(inner) => {
                    let len = inner.len().min(VALIDATION_PREFIX);
                    normalized_storage[2..2 + len].copy_from_slice(&inner[..len]);
                    &normalized_storage[..2 + len]
                }
                None => &data[..data.len().min(VALIDATION_PREFIX)],
            }
        } else {
            &data[..data.len().min(VALIDATION_PREFIX)]
        };
        if normalized.len() < 4 || normalized[2] != 0x03 {
            return Ok(());
        }
        match normalized[3] {
            0x04 | 0x4e if self.handshake.oci_dialect => {
                if normalized.len() >= 13 {
                    let iters = u32::from_le_bytes([
                        normalized[9],
                        normalized[10],
                        normalized[11],
                        normalized[12],
                    ]);
                    if iters > MAX_ARRAY_ITERS {
                        return Err(format!(
                            "rejected OCI REEXECUTE with {iters} array iterations (limit {MAX_ARRAY_ITERS})"
                        ));
                    }
                }
            }
            0x5e if self.handshake.oci_dialect => {
                let check = if had_piggyback { normalized } else { data };
                oci_execute_safe(check, self.packet_payload_len, full_capture)?;
            }
            0x5e if !self.handshake.oci_dialect => match thin_num_binds(normalized) {
                ThinCheck::Safe => {}
                ThinCheck::Unsafe(reason) => return Err(reason),
                ThinCheck::NeedMore => {
                    if !had_piggyback && wire::execute_declared_sql_len(normalized).is_some() {
                        self.pending_thin = Some(PendingThin {
                            prefix: normalized.to_vec(),
                            started: Instant::now(),
                        });
                    }
                }
            },
            _ => {}
        }
        Ok(())
    }
}

fn packet_length(header: &[u8; 8], mode: SduMode) -> usize {
    match mode {
        SduMode::Small => usize::from(u16::from_be_bytes([header[0], header[1]])),
        SduMode::Large => {
            let small = usize::from(u16::from_be_bytes([header[0], header[1]]));
            if header[2] == 0 && header[3] == 0 && (8..=u16::MAX as usize).contains(&small) {
                small
            } else {
                u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tnswire::buffer::WriteBuffer;

    fn packet(payload: &[u8], large: bool) -> Vec<u8> {
        let mut out = Vec::new();
        let length = 8 + payload.len();
        if large {
            out.extend_from_slice(&(length as u32).to_be_bytes());
        } else {
            out.extend_from_slice(&(length as u16).to_be_bytes());
            out.extend_from_slice(&[0, 0]);
        }
        out.extend_from_slice(&[6, 0, 0, 0]);
        out.extend_from_slice(payload);
        out
    }

    fn data_types_oci_payload() -> Vec<u8> {
        let mut caps = vec![0u8; 50];
        caps[16] = 0xff;
        let mut payload = vec![0, 0, 0x02, 0, 0, 0, 0, 0];
        payload.push(caps.len() as u8);
        payload.extend_from_slice(&caps);
        payload.push(0); // empty runtime caps
        payload
    }

    fn thin_execute_payload(num_binds: u32) -> Vec<u8> {
        let mut buf = WriteBuffer::new();
        buf.write_u16_be(0);
        buf.write_u8(0x03);
        buf.write_u8(0x5e);
        buf.write_u8(0);
        buf.write_ub4(0); // exec options
        buf.write_ub4(0); // cursor id
        buf.write_u8(1); // sql ptr
        buf.write_ub4(5); // sql length
        buf.write_u8(0); // vector ptr
        buf.write_ub4(13); // al8i4 length
        buf.write_u8(0); // al8o4 ptr
        buf.write_u8(0); // al8o4l ptr
        buf.write_ub4(0); // prefetch buffer
        buf.write_ub4(1); // prefetch rows
        buf.write_ub4(0); // max long
        buf.write_u8(1); // binds ptr
        buf.write_ub4(num_binds);
        buf.as_slice().to_vec()
    }

    fn oci_reexecute_payload(iters: u32) -> Vec<u8> {
        let mut payload = vec![0, 0, 0x03, 0x04, 0];
        payload.extend_from_slice(&0u32.to_le_bytes()); // cursor id
        payload.extend_from_slice(&iters.to_le_bytes());
        payload
    }

    #[test]
    fn rejects_excessive_oci_array_iterations() {
        let mut guard = TnsGuard::new();
        guard.note_accept();
        guard
            .feed(&packet(&data_types_oci_payload(), true))
            .unwrap();
        guard.feed(&packet(&[0, 0, 0x03, 0x73, 0], true)).unwrap(); // locks handshake
        let valid = oci_reexecute_payload(2);
        assert!(guard.feed(&packet(&valid, true)).is_ok());
        let hostile = oci_reexecute_payload(0x7fff_ffff);
        let error = guard.feed(&packet(&hostile, true)).unwrap_err();
        assert!(error.contains("array iterations"), "{error}");
    }

    fn oci_execute_payload(iters: u32) -> Vec<u8> {
        let mut payload = vec![0, 0, 0x03, 0x5e, 0, 0, 0, 0, 8];
        payload.extend_from_slice(b"SELECT 1");
        payload.extend_from_slice(&[0, 0, 0, 0]);
        payload.extend_from_slice(&iters.to_le_bytes());
        payload.extend_from_slice(&[0u8; 32]);
        payload
    }

    #[test]
    fn rejects_excessive_oci_execute_iterations_before_decoder_runs() {
        let mut guard = TnsGuard::new();
        guard.note_accept();
        guard
            .feed(&packet(&data_types_oci_payload(), true))
            .unwrap();
        guard.feed(&packet(&[0, 0, 0x03, 0x73, 0], true)).unwrap();
        let valid = oci_execute_payload(2);
        assert!(guard.feed(&packet(&valid, true)).is_ok());
        let hostile = oci_execute_payload(0x7fff_ffff);
        let error = guard.feed(&packet(&hostile, true)).unwrap_err();
        assert!(error.contains("array iterations"), "{error}");
        let impossible_shape = oci_execute_payload(100);
        let mut short = impossible_shape;
        short.truncate(25);
        let error = guard.feed(&packet(&short, true)).unwrap_err();
        assert!(error.contains("remaining frame bytes"), "{error}");
    }

    #[test]
    fn rejects_excessive_thin_binds_before_decoder_runs() {
        let mut guard = TnsGuard::new();
        let valid = packet(&thin_execute_payload(2), false);
        assert!(guard.feed(&valid).is_ok());
        let hostile = packet(&thin_execute_payload(u32::MAX), false);
        let error = guard.feed(&hostile).unwrap_err();
        assert!(error.contains("binds"), "{error}");
    }

    #[test]
    fn validates_fragmented_thin_execute_prefix_and_chunked_packets() {
        let full = thin_execute_payload(u32::MAX);
        // Split inside the header before the bind count; the first packet must
        // look like a fragmented Execute with a declared SQL length.
        let split = 21;
        let mut guard = TnsGuard::new();
        let first = packet(&full[..split], false);
        let second_payload = {
            let mut payload = vec![0, 0];
            payload.extend_from_slice(&full[split..]);
            payload
        };
        let second = packet(&second_payload, false);
        let mut bytes = first;
        bytes.extend_from_slice(&second);
        let mut error = None;
        for chunk in bytes.chunks(3) {
            if let Err(found) = guard.feed(chunk) {
                error = Some(found);
                break;
            }
        }
        let error = error.expect("fragmented hostile bind count must be rejected");
        assert!(error.contains("binds"), "{error}");
    }

    struct MockIo {
        read: std::collections::VecDeque<u8>,
        written: Vec<u8>,
    }

    impl AsyncRead for MockIo {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &mut [u8],
        ) -> Poll<io::Result<usize>> {
            let mut read = 0;
            while read < buf.len() {
                let Some(byte) = self.read.pop_front() else {
                    break;
                };
                buf[read] = byte;
                read += 1;
            }
            Poll::Ready(Ok(read))
        }
    }

    impl AsyncWrite for MockIo {
        fn poll_write(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            self.written.extend_from_slice(buf);
            Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }

        fn poll_close(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[test]
    fn guarded_stream_tracks_accept_mode_and_rejects_hostile_large_frame() {
        // Initial small-SDU handshake packet from the server switches the
        // framing to large SDU once ACCEPT is written.
        let accept = {
            let mut packet = vec![0, 0, 0, 0, 2, 0, 0, 0];
            packet[0..2].copy_from_slice(&(8u16).to_be_bytes());
            packet
        };
        let handshake = packet(&data_types_oci_payload(), false);
        let lock = packet(&[0, 0, 0x03, 0x73, 0], false);
        let hostile = packet(&oci_reexecute_payload(u32::MAX), true);
        let mut bytes: Vec<u8> = handshake.into_iter().chain(lock).chain(hostile).collect();
        let stream = MockIo {
            read: bytes.drain(..).collect(),
            written: Vec::new(),
        };
        let mut guarded = GuardedStream::new(stream);
        let waker = std::task::Waker::noop();
        let mut cx = Context::from_waker(waker);
        let written = match Pin::new(&mut guarded).poll_write(&mut cx, &accept) {
            Poll::Ready(Ok(written)) => written,
            Poll::Ready(Err(error)) => panic!("accept write failed: {error}"),
            Poll::Pending => panic!("mock write should not block"),
        };
        assert_eq!(written, accept.len());
        let mut buf = vec![0u8; 512];
        let error = loop {
            match Pin::new(&mut guarded).poll_read(&mut cx, &mut buf) {
                Poll::Ready(Ok(0)) => panic!("hostile frame was not rejected"),
                Poll::Ready(Ok(_)) => {}
                Poll::Ready(Err(error)) => break error,
                Poll::Pending => panic!("mock stream should not block"),
            }
        };
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn guard_state_machine_never_panics_on_fuzzed_packet_streams() {
        const SEED: u64 = 0x6a09_e667_f3bc_c909;
        let mut state = SEED;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for case in 0..1000 {
            let mut guard = TnsGuard::new();
            if next() & 1 == 0 {
                guard.note_accept();
            }
            let len = (next() as usize) % 96;
            let bytes: Vec<u8> = (0..len).map(|_| (next() >> 24) as u8).collect();
            let mut offset = 0;
            while offset < bytes.len() {
                let take = (1 + (next() as usize % 13)).min(bytes.len() - offset);
                let _ = guard.feed(&bytes[offset..offset + take]);
                offset += take;
            }
            // Also drive handshake-shaped prefixes with hostile counts.
            if case % 4 == 0 {
                let mut guard = TnsGuard::new();
                guard.note_accept();
                let _ = guard.feed(&packet(&data_types_oci_payload(), true));
                let _ = guard.feed(&packet(&[0, 0, 0x03, 0x73, 0], true));
                let mut hostile = oci_reexecute_payload(next() as u32);
                hostile.extend((0..32).map(|_| (next() >> 16) as u8));
                let _ = guard.feed(&packet(&hostile, true));
            }
        }
    }
}

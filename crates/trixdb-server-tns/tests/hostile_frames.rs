#![cfg(feature = "runtime-tokio")]

//! Hostile-frame regression at the TNS adapter boundary.
//!
//! A malformed thin Execute with a huge declared bind count must be rejected
//! before any allocation, close only that connection (never look like a
//! completed row response), and leave the real listener able to accept a
//! second healthy connection.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use std::time::Duration;

use tnswire::buffer::WriteBuffer;
use tnswire::wire;
use trixdb_server_tns::{TnsOptions, serve};
use trixdb_sql::Engine;

fn thin_execute_payload(num_binds: u32) -> Vec<u8> {
    let mut buf = WriteBuffer::new();
    buf.write_u16_be(0);
    buf.write_u8(0x03); // FUNCTION
    buf.write_u8(0x5e); // Execute
    buf.write_u8(1); // sequence
    buf.write_ub4(0); // exec options
    buf.write_ub4(0); // cursor id
    buf.write_u8(1); // sql pointer
    buf.write_ub4(15); // sql length
    buf.write_u8(0); // vector pointer
    buf.write_ub4(13); // al8i4 length
    buf.write_u8(0); // al8o4
    buf.write_u8(0); // al8o4l
    buf.write_ub4(0); // prefetch buffer
    buf.write_ub4(10); // prefetch rows
    buf.write_ub4(0); // max long
    buf.write_u8(1); // binds pointer
    buf.write_ub4(num_binds);
    buf.write_bytes(b"SELECT 1 FROM DUAL"); // 18 bytes; count mismatch is fine for the guard
    buf.freeze().to_vec()
}

fn tns_data_packet(payload: &[u8]) -> Vec<u8> {
    let total = (8 + payload.len()) as u16;
    let mut packet = vec![0u8; 8 + payload.len()];
    packet[0..2].copy_from_slice(&total.to_be_bytes());
    packet[4] = 6; // DATA
    packet[8..].copy_from_slice(payload);
    packet
}

fn build_connect_packet(descriptor: &str) -> Vec<u8> {
    let body_offset: u16 = 58;
    let total_len = body_offset as usize + descriptor.len();
    let mut pkt = vec![0u8; total_len];
    pkt[0..2].copy_from_slice(&(total_len as u16).to_be_bytes());
    pkt[4] = 1; // CONNECT
    pkt[8..10].copy_from_slice(&319u16.to_be_bytes());
    pkt[10..12].copy_from_slice(&300u16.to_be_bytes());
    pkt[24..26].copy_from_slice(&(descriptor.len() as u16).to_be_bytes());
    pkt[26..28].copy_from_slice(&(body_offset - 8).to_be_bytes());
    pkt[body_offset as usize..].copy_from_slice(descriptor.as_bytes());
    pkt
}

#[test]
fn malformed_execute_counts_are_rejected_at_the_decoding_boundary() {
    let hostile = thin_execute_payload(u32::MAX);
    let error = wire::parse_execute_request(&hostile)
        .expect_err("oversized bind count must fail");
    assert!(
        matches!(error, tnswire::error::Error::InvalidCount { .. }),
        "expected typed InvalidCount, got {error}"
    );

    // Within the protocol cap but not encodable in the supplied bytes also
    // fails before allocating a bind vector.
    let impossible = thin_execute_payload(1000);
    assert!(wire::parse_execute_request(&impossible).is_err());

    // The error response is an error message, never a row-header/row-data
    // completion that could be mistaken for a completed result.
    let error_frame = wire::build_error_response_at(
        false,
        false,
        false,
        1008,
        "malformed execute request",
        0,
        1,
    );
    assert_eq!(&error_frame[..2], &[0, 0], "no END_OF_RESPONSE completion flag");
    assert_eq!(error_frame[2], 0x04, "TTC Error message, not RowHeader/RowData");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hostile_frame_closes_only_its_connection_and_listener_keeps_serving() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let engine = Engine::in_memory().unwrap();
    let options = TnsOptions::development_loopback("dev-pw").unwrap();
    let handle = serve(engine, "127.0.0.1:0", options).await.unwrap();
    let addr = handle.local_addr();

    let mut hostile = tokio::net::TcpStream::connect(addr).await.unwrap();
    hostile
        .write_all(&tns_data_packet(&thin_execute_payload(u32::MAX)))
        .await
        .unwrap();
    hostile.flush().await.unwrap();

    let mut buf = [0u8; 64];
    let outcome = tokio::time::timeout(Duration::from_secs(3), hostile.read(&mut buf)).await;
    match outcome {
        Ok(Ok(0)) | Ok(Err(_)) => {} // closed/reset: no response packet at all
        Ok(Ok(n)) => {
            let bytes = &buf[..n];
            assert!(
                n < 5 || bytes[4] != 6,
                "hostile connection received a DATA response that could look like rows: {bytes:02x?}"
            );
        }
        Err(_) => panic!("malformed frame did not terminate its connection promptly"),
    }

    // A second connection is accepted and receives the normal TNS ACCEPT.
    let mut healthy = tokio::net::TcpStream::connect(addr).await.unwrap();
    let connect = build_connect_packet(
        "(DESCRIPTION=(CONNECT_DATA=(SERVICE_NAME=TRIXDB)))",
    );
    healthy.write_all(&connect).await.unwrap();
    healthy.flush().await.unwrap();
    let mut header = [0u8; 8];
    tokio::time::timeout(Duration::from_secs(3), healthy.read_exact(&mut header))
        .await
        .expect("second connection must remain usable")
        .unwrap();
    let len = u16::from_be_bytes([header[0], header[1]]) as usize;
    assert_eq!(header[4], 2, "healthy connection gets TNS ACCEPT");
    let mut body = vec![0u8; len.saturating_sub(8)];
    healthy.read_exact(&mut body).await.unwrap();
    assert_eq!(u16::from_be_bytes([body[0], body[1]]), 319);

    handle.stop().await;
}


use trixdb_sql::EngineExt as _;

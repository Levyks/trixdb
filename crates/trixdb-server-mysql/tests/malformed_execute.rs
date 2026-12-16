//! End-to-end malformed COM_STMT_EXECUTE regression coverage.
//!
//! The vendored `opensrv-mysql` parameter iterator assumes a well-formed
//! execute body and panics on truncated maps, unknown type codes or missing
//! value bytes. `TrixdbShim` catches that boundary and must return a protocol
//! error while keeping the connection and listener healthy.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use std::time::Duration;

use sha1::{Digest, Sha1};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use trixdb_server_mysql::{MysqlOptions, serve};
use trixdb_sql::{Engine, SessionConfig};

#[path = "../../trixdb/tests/support/accounts.rs"]
mod accounts;

const CLIENT_PROTOCOL_41: u32 = 0x0000_0200;
const CLIENT_SECURE_CONNECTION: u32 = 0x0000_8000;
const CLIENT_PLUGIN_AUTH: u32 = 0x0008_0000;

fn provisioned_engine() -> Engine {
    let engine = Engine::in_memory().unwrap();
    let mut owner = engine.session(SessionConfig::oracle());
    accounts::provision_developer(&mut |sql| {
        owner
            .execute(sql, &[])
            .unwrap_or_else(|error| panic!("{sql}: {error}"));
    });
    engine
}

async fn read_packet(stream: &mut TcpStream) -> std::io::Result<Vec<u8>> {
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut header = [0u8; 4];
        stream.read_exact(&mut header).await?;
        let len =
            usize::from(header[0]) | usize::from(header[1]) << 8 | usize::from(header[2]) << 16;
        let mut payload = vec![0u8; len];
        stream.read_exact(&mut payload).await?;
        Ok(payload)
    })
    .await
    .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "mysql packet timeout"))?
}

async fn write_packet(stream: &mut TcpStream, seq: u8, payload: &[u8]) -> std::io::Result<()> {
    let len = payload.len() as u32;
    let mut packet = Vec::with_capacity(4 + payload.len());
    packet.extend_from_slice(&len.to_le_bytes()[..3]);
    packet.push(seq);
    packet.extend_from_slice(payload);
    stream.write_all(&packet).await
}

fn scramble(payload: &[u8]) -> [u8; 20] {
    assert_eq!(payload[0], 10, "protocol 10 handshake");
    let mut pos = 1;
    while payload[pos] != 0 {
        pos += 1;
    }
    pos += 1; // version NUL
    pos += 4; // connection id
    let part1 = &payload[pos..pos + 8];
    pos += 8;
    pos += 1; // NUL
    pos += 2 + 1 + 2 + 2; // caps low, charset, status, caps high
    let auth_len = payload[pos] as usize;
    pos += 1;
    pos += 10; // filler
    assert!(auth_len >= 21, "server sent full scramble");
    let part2 = &payload[pos..pos + 12];
    let mut out = [0u8; 20];
    out[..8].copy_from_slice(part1);
    out[8..].copy_from_slice(part2);
    out
}

fn native_password_response(password: &[u8], scramble: &[u8; 20]) -> Vec<u8> {
    let stage1 = Sha1::digest(password);
    let stage2 = Sha1::digest(stage1);
    let mut hasher = Sha1::new();
    hasher.update(scramble);
    hasher.update(stage2);
    let scrambled = hasher.finalize();
    stage1
        .iter()
        .zip(scrambled.iter())
        .map(|(left, right)| left ^ right)
        .collect()
}

async fn connect_raw(port: u16) -> TcpStream {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let handshake = read_packet(&mut stream).await.unwrap();
    let salt = scramble(&handshake);
    let password = accounts::DEVELOPER_PASSWORD.as_bytes();
    let auth = native_password_response(password, &salt);
    let capabilities = CLIENT_PROTOCOL_41 | CLIENT_SECURE_CONNECTION | CLIENT_PLUGIN_AUTH;
    let mut response = Vec::new();
    response.extend_from_slice(&capabilities.to_le_bytes());
    response.extend_from_slice(&0u32.to_le_bytes()); // max packet
    response.push(33); // utf8_general_ci
    response.extend_from_slice(&[0u8; 23]);
    response.extend_from_slice(accounts::DEVELOPER.as_bytes());
    response.push(0);
    response.push(auth.len() as u8);
    response.extend_from_slice(&auth);
    response.extend_from_slice(b"mysql_native_password");
    response.push(0);
    write_packet(&mut stream, 1, &response).await.unwrap();
    let ok = read_packet(&mut stream).await.unwrap();
    assert_eq!(ok[0], 0x00, "authentication must succeed: {ok:02x?}");
    stream
}

async fn prepare_two_params(stream: &mut TcpStream) -> u32 {
    let mut payload = vec![0x16];
    payload.extend_from_slice(b"SELECT ? + ?");
    write_packet(stream, 0, &payload).await.unwrap();
    let ok = read_packet(stream).await.unwrap();
    assert_eq!(ok[0], 0x00, "prepare must succeed: {ok:02x?}");
    let id = u32::from_le_bytes([ok[1], ok[2], ok[3], ok[4]]);
    let columns = u16::from_le_bytes([ok[5], ok[6]]);
    let params = u16::from_le_bytes([ok[7], ok[8]]);
    assert_eq!(params, 2);
    let mut trailing = usize::from(params) + usize::from(columns);
    if params > 0 {
        trailing += 1;
    }
    if columns > 0 {
        trailing += 1;
    }
    for _ in 0..trailing {
        read_packet(stream).await.unwrap();
    }
    id
}

async fn execute_packet(stream: &mut TcpStream, stmt: u32, params: &[u8]) {
    let mut payload = vec![0x17];
    payload.extend_from_slice(&stmt.to_le_bytes());
    payload.push(0); // flags
    payload.extend_from_slice(&1u32.to_le_bytes()); // iterations
    payload.extend_from_slice(params);
    write_packet(stream, 0, &payload).await.unwrap();
}

async fn assert_query_succeeds(stream: &mut TcpStream) {
    write_packet(stream, 0, b"\x03SELECT 1").await.unwrap();
    let first = read_packet(stream).await.unwrap();
    assert_ne!(first[0], 0xff, "query error: {first:02x?}");
    assert_eq!(first[0], 1, "one result column");
    let _column = read_packet(stream).await.unwrap();
    let eof = read_packet(stream).await.unwrap();
    assert_eq!(eof[0], 0xfe, "column EOF");
    let row = read_packet(stream).await.unwrap();
    assert_eq!(row, vec![1, b'1'], "SELECT 1 row");
    let eof = read_packet(stream).await.unwrap();
    assert_eq!(eof[0], 0xfe, "row EOF");
}

#[tokio::test]
async fn malformed_execute_parameters_return_errors_without_killing_the_connection() {
    let handle = serve(provisioned_engine(), "127.0.0.1:0", MysqlOptions::default())
        .await
        .unwrap();
    let port = handle.local_addr().port();
    let mut stream = connect_raw(port).await;
    assert_query_succeeds(&mut stream).await;
    let stmt = prepare_two_params(&mut stream).await;

    // Truncated null bitmap: the vendored parser slices past the body.
    execute_packet(&mut stream, stmt, &[]).await;
    let error = read_packet(&mut stream).await.unwrap();
    assert_eq!(error[0], 0xff, "truncated execute must error");

    // Unknown parameter type code 0x7f in the type map: `try_from` panics in
    // the vendored parser when unwrapped.
    execute_packet(&mut stream, stmt, &[0x00, 0x01, 0x7f, 0x00, 0x7f, 0x00]).await;
    let error = read_packet(&mut stream).await.unwrap();
    assert_eq!(error[0], 0xff, "bad column type must error");

    // new_params_bind_flag = 0 with no previously-bound types indexes an empty
    // vector in the vendored parser.
    execute_packet(&mut stream, stmt, &[0x00, 0x00]).await;
    let error = read_packet(&mut stream).await.unwrap();
    assert_eq!(error[0], 0xff, "missing bound types must error");

    // Valid LONGLONG type map followed by truncated value bytes:
    // `parse_from().unwrap` panics in the vendored parser.
    let mut valid_body = vec![0x00, 0x01, 0x08, 0x00, 0x08, 0x00];
    valid_body.extend_from_slice(&7i64.to_le_bytes());
    valid_body.extend_from_slice(&8i64.to_le_bytes());
    for len in 0..valid_body.len() {
        execute_packet(&mut stream, stmt, &valid_body[..len]).await;
        let error = read_packet(&mut stream).await.unwrap();
        assert_eq!(error[0], 0xff, "truncated parameter body {len} must error");
    }

    // The same connection remains healthy after all guarded failures.
    assert_query_succeeds(&mut stream).await;
    // A second independent connection also still authenticates and queries.
    let mut other = connect_raw(port).await;
    assert_query_succeeds(&mut other).await;
    drop(stream);
    drop(other);
    let report = handle.shutdown(Duration::from_secs(5)).await;
    assert_eq!(report.outstanding_workers, 0);
    assert_eq!(report.errors, 0, "malformed inputs must not panic tasks");
}


use trixdb_sql::EngineExt as _;

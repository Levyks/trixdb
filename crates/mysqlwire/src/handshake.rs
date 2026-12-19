use crate::output;

/// Capability bits used by the classic protocol.
pub mod capability {
    pub const FOUND_ROWS: u32 = 1 << 1;
    pub const CONNECT_WITH_DB: u32 = 1 << 3;
    pub const PROTOCOL_41: u32 = 1 << 9;
    pub const SSL: u32 = 1 << 11;
    pub const TRANSACTIONS: u32 = 1 << 13;
    pub const SECURE_CONNECTION: u32 = 1 << 15;
    pub const MULTI_RESULTS: u32 = 1 << 17;
    pub const PLUGIN_AUTH: u32 = 1 << 19;
    pub const CONNECT_ATTRS: u32 = 1 << 20;
    pub const LENENC_AUTH: u32 = 1 << 21;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidHandshake;

#[derive(Debug)]
pub struct Response<'a> {
    pub capabilities: u32,
    pub max_packet: u32,
    pub collation: u8,
    pub user: &'a [u8],
    pub auth: &'a [u8],
    pub database: Option<&'a [u8]>,
    pub plugin: Option<&'a [u8]>,
}

fn nul<'a>(input: &mut &'a [u8]) -> Result<&'a [u8], InvalidHandshake> {
    let end = input.iter().position(|b| *b == 0).ok_or(InvalidHandshake)?;
    let value = &input[..end];
    *input = &input[end + 1..];
    Ok(value)
}

fn take<'a>(input: &mut &'a [u8], n: usize) -> Result<&'a [u8], InvalidHandshake> {
    let (value, rest) = input.split_at_checked(n).ok_or(InvalidHandshake)?;
    *input = rest;
    Ok(value)
}

/// Parse a protocol 4.1 handshake response. SSL requests are rejected because
/// the listener does not offer TLS.
pub fn response(mut input: &[u8]) -> Result<Response<'_>, InvalidHandshake> {
    use capability::*;
    let header = take(&mut input, 32)?;
    let caps = u32::from_le_bytes(header[..4].try_into().map_err(|_| InvalidHandshake)?);
    if caps & PROTOCOL_41 == 0 || caps & SSL != 0 {
        return Err(InvalidHandshake);
    }
    let max_packet = u32::from_le_bytes(header[4..8].try_into().map_err(|_| InvalidHandshake)?);
    let user = nul(&mut input)?;
    let auth = if caps & LENENC_AUTH != 0 {
        let tag = take(&mut input, 1)?[0];
        let n = match tag {
            0..=250 => u64::from(tag),
            252 => u64::from(u16::from_le_bytes(
                take(&mut input, 2)?
                    .try_into()
                    .map_err(|_| InvalidHandshake)?,
            )),
            253 => {
                let b = take(&mut input, 3)?;
                u64::from(u32::from_le_bytes([b[0], b[1], b[2], 0]))
            }
            254 => u64::from_le_bytes(
                take(&mut input, 8)?
                    .try_into()
                    .map_err(|_| InvalidHandshake)?,
            ),
            _ => return Err(InvalidHandshake),
        };
        take(
            &mut input,
            usize::try_from(n).map_err(|_| InvalidHandshake)?,
        )?
    } else if caps & SECURE_CONNECTION != 0 {
        let n = usize::from(take(&mut input, 1)?[0]);
        take(&mut input, n)?
    } else {
        nul(&mut input)?
    };
    let database = if caps & CONNECT_WITH_DB != 0 {
        Some(nul(&mut input)?)
    } else {
        None
    };
    let plugin = if caps & PLUGIN_AUTH != 0 {
        Some(nul(&mut input)?)
    } else {
        None
    };
    if caps & CONNECT_ATTRS != 0 {
        // Attributes are opaque to the server. Validate the enclosing length.
        let tag = take(&mut input, 1)?[0];
        let n = match tag {
            0..=250 => u64::from(tag),
            252 => u64::from(u16::from_le_bytes(
                take(&mut input, 2)?
                    .try_into()
                    .map_err(|_| InvalidHandshake)?,
            )),
            253 => {
                let b = take(&mut input, 3)?;
                u64::from(u32::from_le_bytes([b[0], b[1], b[2], 0]))
            }
            254 => u64::from_le_bytes(
                take(&mut input, 8)?
                    .try_into()
                    .map_err(|_| InvalidHandshake)?,
            ),
            _ => return Err(InvalidHandshake),
        };
        take(
            &mut input,
            usize::try_from(n).map_err(|_| InvalidHandshake)?,
        )?;
    }
    if !input.is_empty() {
        return Err(InvalidHandshake);
    }
    Ok(Response {
        capabilities: caps,
        max_packet,
        collation: header[8],
        user,
        auth,
        database,
        plugin,
    })
}

pub fn greeting(
    out: &mut Vec<u8>,
    version: &str,
    id: u32,
    salt: &[u8; 20],
    caps: u32,
    collation: u8,
    status: u16,
) {
    out.push(10);
    out.extend_from_slice(version.as_bytes());
    out.push(0);
    out.extend_from_slice(&id.to_le_bytes());
    out.extend_from_slice(&salt[..8]);
    out.push(0);
    out.extend_from_slice(&(caps as u16).to_le_bytes());
    out.push(collation);
    out.extend_from_slice(&status.to_le_bytes());
    out.extend_from_slice(&((caps >> 16) as u16).to_le_bytes());
    out.push(21);
    out.extend_from_slice(&[0; 10]);
    out.extend_from_slice(&salt[8..]);
    out.push(0);
    if caps & capability::PLUGIN_AUTH != 0 {
        out.extend_from_slice(b"mysql_native_password\0");
    }
}

pub fn ok(
    out: &mut Vec<u8>,
    affected: u64,
    insert_id: u64,
    status: u16,
    warnings: u16,
    info: &[u8],
) {
    out.push(0);
    output::length(out, affected);
    output::length(out, insert_id);
    out.extend_from_slice(&status.to_le_bytes());
    out.extend_from_slice(&warnings.to_le_bytes());
    out.extend_from_slice(info);
}

pub fn error(out: &mut Vec<u8>, code: u16, state: &[u8; 5], message: &[u8]) {
    out.push(0xff);
    out.extend_from_slice(&code.to_le_bytes());
    out.push(b'#');
    out.extend_from_slice(state);
    out.extend_from_slice(message);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_checks_capabilities_and_bounds() {
        let caps = capability::PROTOCOL_41
            | capability::SECURE_CONNECTION
            | capability::CONNECT_WITH_DB
            | capability::PLUGIN_AUTH;
        let mut data = vec![0; 32];
        data[..4].copy_from_slice(&caps.to_le_bytes());
        data[8] = 45;
        data.extend_from_slice(b"user\0");
        data.extend_from_slice(b"\x03abcdb\0mysql_native_password\0");
        let parsed = response(&data).unwrap();
        assert_eq!(parsed.user, b"user");
        assert_eq!(parsed.auth, b"abc");
        assert_eq!(parsed.database, Some(&b"db"[..]));
        for n in 0..data.len() {
            assert!(response(&data[..n]).is_err());
        }
        data[1] |= 8;
        assert!(response(&data).is_err());
    }

    #[test]
    fn status_golden() {
        let mut out = Vec::new();
        ok(&mut out, 251, 1, 2, 3, b"x");
        assert_eq!(out, [0, 252, 251, 0, 1, 2, 0, 3, 0, b'x']);
        out.clear();
        error(&mut out, 1045, b"28000", b"denied");
        assert_eq!(&out, b"\xff\x15\x04#28000denied");
    }
}

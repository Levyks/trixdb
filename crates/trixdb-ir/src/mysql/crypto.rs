//! Hashes, encryption, encodings, identifiers and network addresses.

use std::net::{Ipv4Addr, Ipv6Addr};

use sha2::{Digest, Sha224, Sha256, Sha384, Sha512};
use trixdb_core::{DbError, Value};

use super::convert::shown;
use super::eval::Args;
use super::func::Func;
use super::{Env, Level, error, incorrect_value};

type Result<T> = std::result::Result<T, DbError>;

fn hex_lower(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn md5(bytes: &[u8]) -> String {
    use md5::Digest as _;
    hex_lower(&md5::Md5::digest(bytes))
}

fn sha1(bytes: &[u8]) -> String {
    use sha1::Digest as _;
    hex_lower(&sha1::Sha1::digest(bytes))
}

pub(super) fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0u32, |crc, byte| {
        (0..8).fold(crc ^ u32::from(*byte), |crc, _| {
            if crc & 1 == 1 {
                crc >> 1 ^ 0xEDB8_8320
            } else {
                crc >> 1
            }
        })
    })
}

const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Base 64, in lines of 76 characters when `lines`.
pub(super) fn base64(bytes: &[u8], lines: bool) -> String {
    let mut out = String::new();
    for (at, chunk) in bytes.chunks(3).enumerate() {
        if lines && at > 0 && at % 19 == 0 {
            out.push('\n');
        }
        let group = u32::from(chunk[0]) << 16
            | u32::from(*chunk.get(1).unwrap_or(&0)) << 8
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for place in 0..4 {
            out.push(if place <= chunk.len() {
                char::from(BASE64[(group >> (18 - 6 * place) & 63) as usize])
            } else {
                '='
            });
        }
    }
    out
}

fn from_base64(text: &str) -> Option<Vec<u8>> {
    let digits: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !digits.len().is_multiple_of(4) {
        return None;
    }
    let padding = digits.iter().rev().take_while(|b| **b == b'=').count();
    // Padding only ends the text.
    if padding > 2 || digits[..digits.len() - padding].contains(&b'=') {
        return None;
    }
    let mut out = Vec::with_capacity(digits.len() / 4 * 3);
    for chunk in digits.chunks(4) {
        let mut group = 0u32;
        for byte in chunk {
            let value = if *byte == b'=' {
                0
            } else {
                BASE64.iter().position(|known| known == byte)? as u32
            };
            group = group << 6 | value;
        }
        out.extend(&group.to_be_bytes()[1..]);
    }
    out.truncate(out.len() - padding);
    Some(out)
}

fn random_bytes(count: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(count + 16);
    while out.len() < count {
        let id = trixdb_core::Uuid::new_v4().into_bytes();
        // The version and variant bits are fixed, the others are random.
        out.extend(
            id.iter()
                .enumerate()
                .filter(|(at, _)| !matches!(at, 6 | 8))
                .map(|(_, byte)| *byte),
        );
    }
    out.truncate(count);
    out
}

/// A random number in `[0, 1)`.
pub(super) fn random_unit() -> f64 {
    let bits = random_bytes(8)
        .into_iter()
        .fold(0u64, |bits, byte| bits << 8 | u64::from(byte));
    (bits >> 11) as f64 / (1u64 << 53) as f64
}

fn hmac_sha512(key: &[u8], parts: &[&[u8]]) -> [u8; 64] {
    let mut padded = [0u8; 128];
    if key.len() > 128 {
        padded[..64].copy_from_slice(&Sha512::digest(key));
    } else {
        padded[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha512::new();
    inner.update(padded.map(|byte| byte ^ 0x36));
    parts.iter().for_each(|part| inner.update(part));
    let mut outer = Sha512::new();
    outer.update(padded.map(|byte| byte ^ 0x5C));
    outer.update(inner.finalize());
    outer.finalize().into()
}

/// The key the named derivation function makes of a password.
fn derived_key(args: &Args<'_>, password: &[u8], len: usize) -> Result<Vec<u8>> {
    let name = args.text(3)?.unwrap_or_default();
    let salt = args.bytes(4)?.unwrap_or_default();
    match name.as_str() {
        "hkdf" => {
            let info = args.bytes(5)?.unwrap_or_default();
            let pseudo_random = hmac_sha512(&salt, &[password]);
            let mut out = hmac_sha512(&pseudo_random, &[&info, &[1]]).to_vec();
            out.truncate(len);
            Ok(out)
        }
        "pbkdf2_hmac" => {
            let rounds = if args.len() > 5 {
                args.int(5)?.unwrap_or(1000)
            } else {
                1000
            };
            if !(1000..=65_535).contains(&rounds) {
                return Err(error(
                    4048,
                    "The iterations value for pbkdf2_hmac is out of range. Valid range is 1000-65535.",
                ));
            }
            let mut last = hmac_sha512(password, &[&salt, &1u32.to_be_bytes()]);
            let mut out = last;
            for _ in 1..rounds {
                last = hmac_sha512(password, &[&last]);
                out.iter_mut().zip(last).for_each(|(a, b)| *a ^= b);
            }
            Ok(out[..len].to_vec())
        }
        _ => Err(error(
            4047,
            "The KDF name is not supported. Please use hkdf or pbkdf2_hmac.",
        )),
    }
}

fn aes(args: &Args<'_>, encrypt: bool) -> Result<Value> {
    let env = args.env();
    let name = if encrypt {
        "aes_encrypt"
    } else {
        "aes_decrypt"
    };
    let mode = env.block_mode;
    let (Some(text), Some(password)) = (args.bytes(0)?, args.bytes(1)?) else {
        return Ok(Value::Null);
    };
    let mut iv = Vec::new();
    if mode.takes_vector() {
        if args.len() < 3 {
            return Err(error(
                1582,
                format!("Incorrect parameter count in the call to native function '{name}'"),
            ));
        }
        match args.bytes(2)? {
            None => return Ok(Value::Null),
            Some(given) if given.len() < 16 => {
                return Err(error(
                    1882,
                    format!(
                        "The initialization vector supplied to {name} is too short. Must be at least 16 bytes long"
                    ),
                ));
            }
            Some(given) => iv = given,
        }
    } else if args.len() > 2 && !args.value(2)?.is_null() {
        env.warn(1618, "<IV> option ignored")?;
    }
    let key = if args.len() > 3 {
        derived_key(args, &password, mode.key_bytes())?
    } else {
        mode.folded_key(&password)
    };
    Ok(mode
        .run(&text, &key, &iv, encrypt)
        .map_or(Value::Null, Value::Bytes))
}

/// Accept the hyphenated, braced or plain form.
fn uuid_bytes(text: &str) -> Option<[u8; 16]> {
    let text = match text.len() {
        38 => text.strip_prefix('{')?.strip_suffix('}')?,
        36 | 32 => text,
        _ => return None,
    };
    let digits = if text.len() == 36 {
        let groups: Vec<&str> = text.split('-').collect();
        if groups.iter().map(|group| group.len()).ne([8, 4, 4, 4, 12]) {
            return None;
        }
        groups.concat()
    } else {
        text.to_string()
    };
    let mut out = [0; 16];
    for (at, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(digits.get(at * 2..at * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

/// The time fields moved to the front, or back.
fn swapped(bytes: [u8; 16], to_binary: bool) -> [u8; 16] {
    let order: [usize; 8] = if to_binary {
        [6, 7, 4, 5, 0, 1, 2, 3]
    } else {
        [4, 5, 6, 7, 2, 3, 0, 1]
    };
    let mut out = bytes;
    for (at, from) in order.into_iter().enumerate() {
        out[at] = bytes[from];
    }
    out
}

/// `UUID()`: a version 1 value, as MySQL generates. Like MySQL without a
/// readable network address, the node is random for the process, marked
/// multicast so that it can never equal a real one (RFC 9562, 6.10).
fn version_one_uuid() -> trixdb_core::Uuid {
    static NODE: std::sync::OnceLock<[u8; 6]> = std::sync::OnceLock::new();
    let node = NODE.get_or_init(|| {
        let mut node = [0; 6];
        node.copy_from_slice(&random_bytes(6));
        node[0] |= 1;
        node
    });
    trixdb_core::Uuid::now_v1(node)
}

fn uuid_short() -> i64 {
    use std::sync::atomic::{AtomicI64, Ordering};
    static NEXT: AtomicI64 = AtomicI64::new(0);
    static START: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    let start = START.get_or_init(|| {
        1 << 56 | ((trixdb_core::datetime::now_micros() / 1_000_000) & 0xFFFF_FFFF) << 24
    });
    start + NEXT.fetch_add(1, Ordering::Relaxed)
}

/// `INET_ATON`: one to four numbers, the missing ones in the middle.
fn inet_aton(text: &str) -> Option<u64> {
    let parts: Vec<&str> = text.split('.').collect();
    if parts.len() > 4 {
        return None;
    }
    let mut value = 0u64;
    for part in &parts {
        if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let number: u64 = part.parse().ok().filter(|n| *n <= 255)?;
        value = value << 8 | number;
    }
    // `1.2` is 1.0.0.2.
    if (2..4).contains(&parts.len()) {
        let last = value & 0xFF;
        value = value >> 8 << (8 * (5 - parts.len())) | last;
    }
    Some(value)
}

fn ipv6_text(address: Ipv6Addr) -> String {
    let octets = address.octets();
    if octets[..12].iter().all(|b| *b == 0) && octets[12..14].iter().any(|b| *b != 0) {
        return format!(
            "::{}.{}.{}.{}",
            octets[12], octets[13], octets[14], octets[15]
        );
    }
    address.to_string()
}

fn password_strength(text: &str) -> i64 {
    let len = text.chars().count();
    if len < 4 {
        return 0;
    }
    if len < 8 {
        return 25;
    }
    let has = |test: fn(&char) -> bool| text.chars().any(|c| test(&c));
    if has(char::is_ascii_digit)
        && has(char::is_ascii_lowercase)
        && has(char::is_ascii_uppercase)
        && text.chars().any(|c| !c.is_ascii_alphanumeric())
    {
        100
    } else {
        50
    }
}

fn compressed(bytes: &[u8]) -> std::io::Result<Vec<u8>> {
    use std::io::Write;
    let mut out = (bytes.len() as u32 & 0x3FFF_FFFF).to_le_bytes().to_vec();
    let mut encoder = flate2::write::ZlibEncoder::new(&mut out, flate2::Compression::default());
    encoder.write_all(bytes)?;
    encoder.finish()?;
    // A trailing space could be lost in a CHAR column.
    if out.last() == Some(&b' ') {
        out.push(b'.');
    }
    Ok(out)
}

fn uncompressed(bytes: &[u8], env: &Env) -> Result<Value> {
    use std::io::Read;
    let corrupted = || -> Result<Value> {
        env.warn(1259, "ZLIB: Input data corrupted")?;
        Ok(Value::Null)
    };
    let Some((head, body)) = bytes.split_first_chunk::<4>() else {
        return corrupted();
    };
    let len = u32::from_le_bytes(*head) & 0x3FFF_FFFF;
    if u64::from(len) > env.max_allowed_packet {
        env.warn(
            1256,
            format!(
                "Uncompressed data size too large; the maximum size is {} (probably, length of uncompressed data was corrupted)",
                env.max_allowed_packet
            ),
        )?;
        return Ok(Value::Null);
    }
    let mut out = Vec::new();
    let read = flate2::read::ZlibDecoder::new(body)
        .take(u64::from(len) + 1)
        .read_to_end(&mut out);
    if read.is_err() || out.len() != len as usize {
        return corrupted();
    }
    Ok(Value::Bytes(out))
}

#[allow(clippy::too_many_lines)]
pub(super) fn call(func: Func, args: &Args<'_>) -> Result<Value> {
    use Func::*;
    let env: &Env = args.env();
    let text_of = |digest: &dyn Fn(&[u8]) -> String| -> Result<Value> {
        Ok(args
            .bytes(0)?
            .map_or(Value::Null, |bytes| args.out(digest(&bytes))))
    };
    let incorrect = |kind: &str, text: &str, name: &str| -> Result<Value> {
        env.note(
            Level::Warning,
            1411,
            format!(
                "Incorrect {kind} value: '{}' for function {name}",
                shown(text)
            ),
        );
        Ok(Value::Null)
    };
    Ok(match func {
        Md5 => text_of(&md5)?,
        Sha1 => text_of(&sha1)?,
        Sha2 => {
            let (Some(bytes), Some(bits)) = (args.bytes(0)?, args.int(1)?) else {
                return Ok(Value::Null);
            };
            args.out(match bits {
                0 | 256 => hex_lower(&Sha256::digest(&bytes)),
                224 => hex_lower(&Sha224::digest(&bytes)),
                384 => hex_lower(&Sha384::digest(&bytes)),
                512 => hex_lower(&Sha512::digest(&bytes)),
                _ => {
                    env.warn(
                        1583,
                        "Incorrect parameters in the call to native function 'sha2'",
                    )?;
                    return Ok(Value::Null);
                }
            })
        }
        AesEncrypt => aes(args, true)?,
        AesDecrypt => aes(args, false)?,
        RandomBytes => match args.int(0)? {
            None => Value::Null,
            Some(count) if (1..=1024).contains(&count) => {
                Value::Bytes(random_bytes(count as usize))
            }
            Some(_) => {
                return Err(error(
                    1690,
                    "length value is out of range in 'random_bytes'",
                ));
            }
        },
        Compress => match args.bytes(0)? {
            None => Value::Null,
            Some(bytes) if bytes.is_empty() => Value::Bytes(bytes),
            Some(bytes) => Value::Bytes(
                compressed(&bytes).map_err(|failure| DbError::Internal(failure.to_string()))?,
            ),
        },
        Uncompress => match args.bytes(0)? {
            None => Value::Null,
            Some(bytes) if bytes.is_empty() => Value::Bytes(bytes),
            Some(bytes) => uncompressed(&bytes, env)?,
        },
        UncompressedLength => match args.bytes(0)? {
            None => Value::Null,
            Some(bytes) if bytes.is_empty() => Value::Int64(0),
            Some(bytes) => match bytes.first_chunk::<4>() {
                Some(head) if bytes.len() > 4 => {
                    Value::Int64(i64::from(u32::from_le_bytes(*head) & 0x3FFF_FFFF))
                }
                _ => {
                    env.warn(1259, "ZLIB: Input data corrupted")?;
                    Value::Int64(0)
                }
            },
        },
        ToBase64 => text_of(&|bytes| base64(bytes, true))?,
        FromBase64 => match args.text(0)? {
            None => Value::Null,
            Some(text) => match from_base64(&text) {
                Some(bytes) => Value::Bytes(bytes),
                None => incorrect("string", &text, "from_base64")?,
            },
        },
        StatementDigest => text_of(&|bytes| hex_lower(&Sha256::digest(bytes)))?,
        StatementDigestText => args.text(0)?.map_or(Value::Null, |text| args.out(text)),
        PasswordStrength => args
            .text(0)?
            .map_or(Value::Null, |text| Value::Int64(password_strength(&text))),
        Uuid => args.out(version_one_uuid().to_string()),
        UuidShort => Value::Int64(uuid_short()),
        UuidToBin => {
            let Some(text) = args.text(0)? else {
                return Ok(Value::Null);
            };
            let swap = args.len() > 1 && args.int(1)?.unwrap_or(0) != 0;
            let Some(bytes) = uuid_bytes(&text) else {
                return Err(incorrect_value("string", &shown(&text), "uuid_to_bin"));
            };
            let bytes = if swap { swapped(bytes, true) } else { bytes };
            Value::Bytes(bytes.to_vec())
        }
        BinToUuid => {
            let Some(bytes) = args.bytes(0)? else {
                return Ok(Value::Null);
            };
            let swap = args.len() > 1 && args.int(1)?.unwrap_or(0) != 0;
            let Ok(id) = <[u8; 16]>::try_from(bytes.as_slice()) else {
                return Err(incorrect_value(
                    "string",
                    &super::convert::bytes_text(&bytes),
                    "bin_to_uuid",
                ));
            };
            let id = if swap { swapped(id, false) } else { id };
            args.out(trixdb_core::Uuid::from_bytes(id).to_string())
        }
        IsUuid => args
            .text(0)?
            .map_or(Value::Null, |text| Value::Bool(uuid_bytes(&text).is_some())),
        InetAton => match args.text(0)? {
            None => Value::Null,
            Some(text) => match inet_aton(&text) {
                Some(value) => Value::Int64(value as i64),
                None => incorrect("string", &text, "inet_aton")?,
            },
        },
        InetNtoa => match args.int(0)? {
            Some(value) => match u32::try_from(value) {
                Ok(value) => args.out(Ipv4Addr::from(value).to_string()),
                Err(_) => incorrect("integer", &value.to_string(), "inet_ntoa")?,
            },
            None => Value::Null,
        },
        Inet6Aton => match args.text(0)? {
            None => Value::Null,
            Some(text) => {
                if let Ok(address) = text.parse::<Ipv4Addr>() {
                    Value::Bytes(address.octets().to_vec())
                } else if let Ok(address) = text.parse::<Ipv6Addr>() {
                    Value::Bytes(address.octets().to_vec())
                } else {
                    incorrect("string", &text, "inet6_aton")?
                }
            }
        },
        Inet6Ntoa => {
            let value = args.value(0)?;
            let address = match &value {
                Value::Null => return Ok(Value::Null),
                Value::Bytes(bytes) => <[u8; 4]>::try_from(bytes.as_slice())
                    .map(|four| Ipv4Addr::from(four).to_string())
                    .or_else(|_| {
                        <[u8; 16]>::try_from(bytes.as_slice())
                            .map(|sixteen| ipv6_text(Ipv6Addr::from(sixteen)))
                    })
                    .ok(),
                _ => None,
            };
            match address {
                Some(text) => args.out(text),
                None => {
                    let text = args.text(0)?.unwrap_or_default();
                    incorrect("string", &text, "inet6_ntoa")?
                }
            }
        }
        IsIpv4 => args.text(0)?.map_or(Value::Null, |text| {
            Value::Bool(text.parse::<Ipv4Addr>().is_ok())
        }),
        IsIpv6 => args.text(0)?.map_or(Value::Null, |text| {
            Value::Bool(text.parse::<Ipv6Addr>().is_ok())
        }),
        IsIpv4Compat | IsIpv4Mapped => match args.bytes(0)? {
            None => Value::Null,
            Some(bytes) => Value::Bool(<[u8; 16]>::try_from(bytes.as_slice()).is_ok_and(|b| {
                if func == IsIpv4Mapped {
                    b[..10].iter().all(|x| *x == 0) && b[10..12] == [0xFF, 0xFF]
                } else {
                    b[..12].iter().all(|x| *x == 0)
                        && u32::from_be_bytes([b[12], b[13], b[14], b[15]]) > 1
                }
            })),
        },
        _ => return Err(error(1105, format!("{func:?} has no evaluation"))),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_digests() {
        assert_eq!(md5(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(crc32(b"MySQL"), 3_259_397_556);
        assert_eq!(base64(b"abc", true), "YWJj");
        assert_eq!(from_base64("YWI=").unwrap(), b"ab");
        assert!(from_base64("!!!!").is_none());
    }

    #[test]
    fn addresses() {
        assert_eq!(inet_aton("10.0.5.9"), Some(167_773_449));
        assert_eq!(inet_aton("1.2"), Some(0x0100_0002));
        assert_eq!(inet_aton("1.2.3.4.5"), None);
        assert_eq!(inet_aton("256.1.1.1"), None);
    }
}

//! Conversion between Unicode text and the bytes of a MySQL character set.

use std::collections::HashMap;
use std::sync::OnceLock;

use super::CollationId;
use super::names::CHARSETS;

/// A character set of the MySQL registry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CharsetId(u8);

struct Single {
    to_unicode: [Option<char>; 256],
    from_unicode: HashMap<char, u8>,
}

impl CharsetId {
    pub const ASCII: Self = Self::named("ascii");
    pub const BINARY: Self = Self::named("binary");
    pub const LATIN1: Self = Self::named("latin1");
    pub const UTF8MB3: Self = Self::named("utf8mb3");
    pub const UTF8MB4: Self = Self::named("utf8mb4");

    const fn named(name: &str) -> Self {
        let mut at = 0;
        while at < CHARSETS.len() {
            let (known, wanted) = (CHARSETS[at].0.as_bytes(), name.as_bytes());
            let mut same = known.len() == wanted.len();
            let mut i = 0;
            while same && i < wanted.len() {
                same = known[i] == wanted[i];
                i += 1;
            }
            if same {
                return Self(at as u8);
            }
            at += 1;
        }
        panic!("unknown character set")
    }

    pub(super) fn at(index: u8) -> Self {
        Self(index)
    }

    /// The character set MySQL calls `name`, in any case.
    pub fn from_name(name: &str) -> Option<Self> {
        let name = match name.to_ascii_lowercase() {
            alias if alias == "utf8" => "utf8mb3".to_string(),
            name => name,
        };
        CHARSETS
            .iter()
            .position(|record| record.0 == name)
            .map(|at| Self(at as u8))
    }

    pub fn all() -> impl Iterator<Item = Self> {
        (0..CHARSETS.len() as u8).map(Self)
    }

    fn record(self) -> &'static (&'static str, u16, &'static str, u8) {
        &CHARSETS[usize::from(self.0)]
    }

    pub fn name(self) -> &'static str {
        self.record().0
    }

    pub fn description(self) -> &'static str {
        self.record().2
    }

    /// The longest character, in bytes.
    pub fn max_bytes(self) -> u8 {
        self.record().3
    }

    /// The shortest character, in bytes.
    pub fn min_bytes(self) -> usize {
        match self.name() {
            "ucs2" | "utf16" | "utf16le" => 2,
            "utf32" => 4,
            _ => 1,
        }
    }

    pub fn default_collation(self) -> CollationId {
        CollationId::from_id(self.record().1).unwrap_or(CollationId::BINARY)
    }

    pub fn binary_collation(self) -> CollationId {
        CollationId::from_name(&format!("{}_bin", self.name())).unwrap_or(CollationId::BINARY)
    }

    /// Whether the set holds (a plane of) Unicode.
    pub fn is_unicode(self) -> bool {
        matches!(
            self.name(),
            "utf8mb3" | "utf8mb4" | "ucs2" | "utf16" | "utf16le" | "utf32"
        )
    }

    /// Whether this build converts the set.
    pub fn is_supported(self) -> bool {
        self == Self::BINARY || self.is_unicode() || self.max_bytes() == 1
    }

    /// Whether a client can speak the set.
    pub fn is_client_charset(self) -> bool {
        self.min_bytes() == 1
    }

    fn single(self) -> Option<&'static Single> {
        static TABLES: [OnceLock<Option<Single>>; CHARSETS.len()] =
            [const { OnceLock::new() }; CHARSETS.len()];
        TABLES[usize::from(self.0)]
            .get_or_init(|| {
                let payload = super::section(4, self.name())?;
                let mut to_unicode = [None; 256];
                let mut from_unicode = HashMap::new();
                for (at, pair) in payload.as_chunks::<2>().0.iter().enumerate() {
                    let code = u16::from_le_bytes([pair[0], pair[1]]);
                    if let Some(c) = char::from_u32(u32::from(code)).filter(|_| code != 0xFFFF) {
                        to_unicode[at] = Some(c);
                        from_unicode.entry(c).or_insert(at as u8);
                    }
                }
                Some(Single {
                    to_unicode,
                    from_unicode,
                })
            })
            .as_ref()
    }

    /// The byte of `c` in an 8-bit set.
    pub(super) fn byte(self, c: char) -> Option<u8> {
        self.single()?.from_unicode.get(&c).copied()
    }

    /// Read `bytes`; the error is the offset of the first invalid sequence.
    pub fn decode(self, bytes: &[u8]) -> Result<String, usize> {
        if let Some(single) = self.single() {
            return bytes
                .iter()
                .enumerate()
                // A byte the set leaves undefined still is a character.
                .map(|(at, byte)| match single.to_unicode[usize::from(*byte)] {
                    Some(c) => Ok(c),
                    None if self == Self::ASCII => Err(at),
                    None => Ok('?'),
                })
                .collect();
        }
        match self.name() {
            "utf8mb4" => std::str::from_utf8(bytes)
                .map(str::to_string)
                .map_err(|error| error.valid_up_to()),
            "utf8mb3" => {
                let text = std::str::from_utf8(bytes).map_err(|error| error.valid_up_to())?;
                match text.char_indices().find(|(_, c)| c.len_utf8() == 4) {
                    Some((at, _)) => Err(at),
                    None => Ok(text.to_string()),
                }
            }
            "utf32" => decode_units(bytes, 4, |unit| {
                char::from_u32(u32::from_be_bytes([unit[0], unit[1], unit[2], unit[3]]))
            }),
            "ucs2" => decode_units(bytes, 2, |unit| {
                char::from_u32(u32::from(u16::from_be_bytes([unit[0], unit[1]])))
            }),
            "utf16" => decode_utf16(bytes, u16::from_be_bytes),
            "utf16le" => decode_utf16(bytes, u16::from_le_bytes),
            _ => Err(0),
        }
    }

    /// The bytes of `text`, with `?` for a character the set lacks, and
    /// whether there was one.
    pub fn encode(self, text: &str) -> (Vec<u8>, bool) {
        let mut lossy = false;
        if let Some(single) = self.single() {
            let bytes = text
                .chars()
                .map(|c| {
                    single.from_unicode.get(&c).copied().unwrap_or_else(|| {
                        lossy = true;
                        b'?'
                    })
                })
                .collect();
            return (bytes, lossy);
        }
        let mut out = Vec::with_capacity(text.len());
        match self.name() {
            "utf8mb3" => {
                for c in text.chars() {
                    if c.len_utf8() == 4 {
                        lossy = true;
                        out.push(b'?');
                    } else {
                        out.extend(c.encode_utf8(&mut [0; 4]).as_bytes());
                    }
                }
            }
            "utf32" => out.extend(text.chars().flat_map(|c| (c as u32).to_be_bytes())),
            "ucs2" => {
                for c in text.chars() {
                    let unit = u16::try_from(c as u32).unwrap_or_else(|_| {
                        lossy = true;
                        u16::from(b'?')
                    });
                    out.extend(unit.to_be_bytes());
                }
            }
            "utf16" => out.extend(text.encode_utf16().flat_map(u16::to_be_bytes)),
            "utf16le" => out.extend(text.encode_utf16().flat_map(u16::to_le_bytes)),
            _ => out.extend(text.as_bytes()),
        }
        (out, lossy)
    }

    /// Whether the set holds `c`.
    pub fn contains(self, c: char) -> bool {
        match self.single() {
            Some(single) => single.from_unicode.contains_key(&c),
            None => match self.name() {
                "utf8mb3" | "ucs2" => (c as u32) < 0x1_0000,
                _ => true,
            },
        }
    }

    /// The byte offset of the first character of `text` the set lacks. The
    /// set is resolved once for the whole text: a Unicode set holding every
    /// character costs nothing per character.
    pub fn first_missing(self, text: &str) -> Option<usize> {
        let missing = |test: &dyn Fn(char) -> bool| {
            text.char_indices()
                .find(|(_, c)| !test(*c))
                .map(|(at, _)| at)
        };
        match self.single() {
            Some(single) => missing(&|c| single.from_unicode.contains_key(&c)),
            None => match self.name() {
                "utf8mb3" | "ucs2" if !text.is_ascii() => missing(&|c| (c as u32) < 0x1_0000),
                _ => None,
            },
        }
    }

    /// How many bytes `text` takes.
    pub fn byte_len(self, text: &str) -> usize {
        if text.is_ascii() {
            return text.len() * self.min_bytes();
        }
        match self.name() {
            "utf8mb4" | "binary" => text.len(),
            "utf32" => text.chars().count() * 4,
            "utf16" | "utf16le" => text.encode_utf16().count() * 2,
            "ucs2" => text.chars().count() * 2,
            "utf8mb3" => text
                .chars()
                .map(|c| if c.len_utf8() == 4 { 1 } else { c.len_utf8() })
                .sum(),
            _ => text.chars().count(),
        }
    }
}

/// MySQL fills a short leading unit with zeros.
fn filled(bytes: &[u8], width: usize) -> Vec<u8> {
    let mut filled = vec![0; bytes.len().next_multiple_of(width) - bytes.len()];
    filled.extend(bytes);
    filled
}

fn decode_units(
    bytes: &[u8],
    width: usize,
    read: impl Fn(&[u8]) -> Option<char>,
) -> Result<String, usize> {
    filled(bytes, width)
        .chunks_exact(width)
        .enumerate()
        .map(|(at, unit)| read(unit).ok_or(at * width))
        .collect()
}

fn decode_utf16(bytes: &[u8], unit: fn([u8; 2]) -> u16) -> Result<String, usize> {
    let filled = filled(bytes, 2);
    let units = filled
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| unit([pair[0], pair[1]]));
    let mut at = 0;
    char::decode_utf16(units)
        .map(|c| {
            let c = c.map_err(|_| at)?;
            at += c.len_utf16() * 2;
            Ok(c)
        })
        .collect()
}

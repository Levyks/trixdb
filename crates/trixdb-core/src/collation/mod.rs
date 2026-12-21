//! Character sets and collations: the one implementation behind comparison,
//! ordering, hashing, grouping and index keys.
//!
//! A [`CollationId`] is the number MySQL gives the collation in its protocol,
//! plus [`CollationId::CODE_POINT`] for text ordered by its code points, which
//! is how Oracle text compares. Text values are always Unicode strings; the
//! character set of a collation decides byte lengths and which characters a
//! column holds.
//!
//! `weights.bin` is a sequence of sections: a kind byte, the length of the name
//! and the name, a little-endian `u32` payload length, the payload.
//! `generate.py` writes it and says what each kind holds.

mod charset;
mod names;

use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::OnceLock;

pub use charset::CharsetId;
use names::COLLATIONS;

static WEIGHTS: &[u8] = include_bytes!("weights.bin");

/// How trailing spaces take part in a comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pad {
    /// The shorter string compares as if filled up with spaces.
    Space,
    None,
}

/// A collation, by its MySQL number.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct CollationId(u16);

/// Weight units of one character or contraction, per level.
type Levels = [Vec<u16>; 3];

enum Rule {
    /// Code points, as they order in UTF-8.
    CodePoint,
    /// `general_ci`: one weight for each character of the basic plane.
    General(&'static HashMap<u32, u16>),
    /// Weights of the Unicode collation algorithm, compared on `levels` levels.
    Uca { table: &'static Uca, levels: usize },
    /// One weight string for each byte of an 8-bit character set.
    Bytes(CharsetId, &'static [Vec<u8>]),
}

struct Collation {
    rule: Rule,
    pad: Pad,
    /// First-level weights of ASCII, when each character has at most one and
    /// no sequence of them is special. Zero is an ignorable character.
    ascii: Option<[u16; 128]>,
}

/// Unicode weights: a stored table, or the changes of a language to one.
struct Uca {
    version: u8,
    depth: usize,
    entries: HashMap<u32, Levels>,
    root: Option<&'static Uca>,
    /// Sequences of characters that weigh as one, longest first.
    contractions: Vec<(Vec<u32>, Levels)>,
    /// Capitals order before small letters on the third level.
    capitals_first: bool,
}

type Sections = HashMap<(u8, &'static str), &'static [u8]>;

fn sections() -> &'static Sections {
    static SECTIONS: OnceLock<Sections> = OnceLock::new();
    SECTIONS.get_or_init(|| {
        let mut found = HashMap::new();
        let mut rest = WEIGHTS;
        while let [kind, name_len, tail @ ..] = rest {
            let (name, tail) = tail.split_at(usize::from(*name_len));
            let (len, tail) = tail.split_at(4);
            let len = u32::from_le_bytes([len[0], len[1], len[2], len[3]]) as usize;
            let (payload, tail) = tail.split_at(len);
            let name = std::str::from_utf8(name).unwrap_or_default();
            found.insert((*kind, name), payload);
            rest = tail;
        }
        found
    })
}

fn section(kind: u8, name: &str) -> Option<&'static [u8]> {
    if let Some(payload) = sections().get(&(kind, name)) {
        return Some(payload);
    }
    let same = std::str::from_utf8(sections().get(&(6, name))?).ok()?;
    sections().get(&(kind, same)).copied()
}

struct Reader(&'static [u8]);

impl Reader {
    fn byte(&mut self) -> u8 {
        let byte = self.0[0];
        self.0 = &self.0[1..];
        byte
    }

    fn varint(&mut self) -> u32 {
        let (mut value, mut shift) = (0, 0);
        loop {
            let byte = self.byte();
            value |= u32::from(byte & 0x7F) << shift;
            if byte < 0x80 {
                return value;
            }
            shift += 7;
        }
    }

    fn word(&mut self) -> u16 {
        u16::from_le_bytes([self.byte(), self.byte()])
    }

    fn count(&mut self) -> usize {
        u32::from_le_bytes([self.byte(), self.byte(), self.byte(), self.byte()]) as usize
    }

    fn levels(&mut self, depth: usize) -> Levels {
        let flags = self.byte();
        let mut n = usize::from(flags & 63);
        if n == 63 {
            n = self.varint() as usize;
        }
        let first = (0..n).map(|_| self.word()).collect();
        let mut later = |plain: bool, weight: u16, level: usize| -> Vec<u16> {
            if depth <= level {
                Vec::new()
            } else if plain {
                vec![weight; n]
            } else {
                let count = self.varint();
                (0..count).map(|_| self.varint() as u16).collect()
            }
        };
        let second = later(flags & 64 != 0, 0x20, 1);
        let third = later(flags & 128 != 0, 0x02, 2);
        [first, second, third]
    }
}

fn append(out: &mut Levels, levels: &Levels) {
    for (out, level) in out.iter_mut().zip(levels) {
        out.extend(level);
    }
}

impl Uca {
    fn stored(kind: u8, name: &str, version: u8) -> Self {
        let depth = if kind == 0 { 3 } else { 1 };
        let mut reader = Reader(section(kind, name).expect("a bundled weight table"));
        let count = reader.count();
        let mut at = 0;
        let mut entries = HashMap::with_capacity(count);
        for _ in 0..count {
            at += reader.varint();
            entries.insert(at, reader.levels(depth));
        }
        Self {
            version,
            depth,
            entries,
            root: None,
            contractions: Vec::new(),
            capitals_first: false,
        }
    }

    fn root(version: u8) -> &'static Self {
        static V4: OnceLock<Uca> = OnceLock::new();
        static V5: OnceLock<Uca> = OnceLock::new();
        static V9: OnceLock<Uca> = OnceLock::new();
        match version {
            4 => V4.get_or_init(|| Self::stored(1, "uca400", 4)),
            5 => V5.get_or_init(|| Self::stored(1, "uca520", 5)),
            _ => V9.get_or_init(|| Self::stored(0, "uca900", 9)),
        }
    }

    /// The changes one language makes to a table, kept once for all the
    /// collations that use them.
    fn tailored(name: &str) -> Option<&'static Self> {
        static KNOWN: OnceLock<std::sync::Mutex<HashMap<String, &'static Uca>>> = OnceLock::new();
        let mut known = KNOWN
            .get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(table) = known.get(name) {
            return Some(table);
        }
        let mut reader = Reader(section(3, name)?);
        let version = reader.byte();
        let capitals_first = reader.byte() != 0;
        let root = Self::root(version);
        let mut entries = HashMap::new();
        let mut at = 0;
        for _ in 0..reader.count() {
            at += reader.varint();
            entries.insert(at, reader.levels(root.depth));
        }
        let mut contractions: Vec<(Vec<u32>, Levels)> = (0..reader.count())
            .map(|_| {
                let len = reader.byte();
                let key = (0..len).map(|_| reader.varint()).collect();
                (key, reader.levels(root.depth))
            })
            .collect();
        contractions.sort_by_key(|(key, _)| std::cmp::Reverse(key.len()));
        // Bounded by the number of collations, so never freed.
        let table: &'static Self = Box::leak(Box::new(Self {
            version,
            depth: root.depth,
            entries,
            root: Some(root),
            contractions,
            capitals_first,
        }));
        known.insert(name.to_string(), table);
        Some(table)
    }

    /// The weights of a character the table leaves out.
    fn derived(&self, c: u32, out: &mut Levels) {
        // MySQL's unicode_520_ci uses the ordinary implicit pair for
        // Hangul syllables, Han after U+9FA5 and supplementary ideographs.
        // Only UCA 9 here decomposes Hangul into Jamo.
        if self.version == 9 && (0xAC00..=0xD7A3).contains(&c) {
            let at = c - 0xAC00;
            self.character(0x1100 + at / 588, out);
            self.character(0x1161 + at % 588 / 28, out);
            if !at.is_multiple_of(28) {
                self.character(0x11A7 + at % 28, out);
            }
            return;
        }
        let pair = if self.version == 9 && (0x17000..=0x187EC).contains(&c) {
            [0xFB00, (c - 0x17000) as u16 | 0x8000]
        } else {
            let han_end = match self.version {
                4 | 5 => 0x9FA5,
                _ => 0x9FD5,
            };
            let base = match c {
                0x4E00.. if c <= han_end => 0xFB40,
                0xFA0E
                | 0xFA0F
                | 0xFA11
                | 0xFA13
                | 0xFA14
                | 0xFA1F
                | 0xFA21
                | 0xFA23
                | 0xFA24
                | 0xFA27..=0xFA29 => 0xFB40,
                0x3400..=0x4DB5 => 0xFB80,
                0x20000..=0x2A6D6 | 0x2A700..=0x2B734 if self.version == 9 => 0xFB80,
                0x2B740..=0x2B81D | 0x2B820..=0x2CEA1 if self.version == 9 => 0xFB80,
                _ => 0xFBC0,
            };
            [base + (c >> 15) as u16, (c & 0x7FFF) as u16 | 0x8000]
        };
        out[0].extend(pair);
        if self.depth == 3 {
            out[1].push(0x20);
            out[2].push(0x02);
        }
    }

    fn character(&self, c: u32, out: &mut Levels) {
        if let Some(levels) = self.entries.get(&c) {
            append(out, levels);
            return;
        }
        match self.root {
            // The UCA 4.0 collations know the basic plane only.
            None if self.version == 4 && c > 0xFFFF => out[0].push(0xFFFD),
            None => self.derived(c, out),
            Some(root) if !self.capitals_first => root.character(c, out),
            Some(root) => {
                let start = out[2].len();
                root.character(c, out);
                for weight in &mut out[2][start..] {
                    let capital = matches!(*weight, 8..=12 | 14 | 17 | 18 | 29);
                    *weight |= if capital { 0x100 } else { 0x300 };
                }
            }
        }
    }

    fn text(&self, text: &str, out: &mut Levels) {
        if self.contractions.is_empty() {
            for c in text.chars() {
                self.character(c as u32, out);
            }
            return;
        }
        let chars: Vec<u32> = text.chars().map(|c| c as u32).collect();
        let mut at = 0;
        while at < chars.len() {
            let special = self
                .contractions
                .iter()
                .find(|(key, _)| chars[at..].starts_with(key));
            if let Some((key, levels)) = special {
                append(out, levels);
                at += key.len();
            } else {
                self.character(chars[at], out);
                at += 1;
            }
        }
    }
}

fn general() -> &'static HashMap<u32, u16> {
    static GENERAL: OnceLock<HashMap<u32, u16>> = OnceLock::new();
    GENERAL.get_or_init(|| {
        let mut reader = Reader(section(2, "general").expect("a bundled weight table"));
        let mut at = 0;
        (0..reader.count())
            .map(|_| {
                at += reader.varint();
                (at, reader.word())
            })
            .collect()
    })
}

fn general_weight(map: &HashMap<u32, u16>, c: char) -> u16 {
    match map.get(&(c as u32)) {
        Some(weight) => *weight,
        None => u16::try_from(c as u32).unwrap_or(0xFFFD),
    }
}

/// Append weights whose order is the order of the padded strings: a run of
/// spaces is followed by how what comes next compares with a space, then by
/// the length of the run, which decides in the direction that implies.
fn push_padded(units: impl Iterator<Item = u16>, space: u16, wide: bool, out: &mut Vec<u8>) {
    let push = |unit: u16, out: &mut Vec<u8>| {
        if wide {
            out.extend(unit.to_be_bytes());
        } else {
            out.push(unit as u8);
        }
    };
    let mut run: u32 = 0;
    for unit in units {
        if unit == space {
            run = run.saturating_add(1);
            continue;
        }
        if run > 0 {
            push(space, out);
            if unit < space {
                out.push(1);
                out.extend(run.to_be_bytes());
            } else {
                out.push(3);
                out.extend((!run).to_be_bytes());
            }
            run = 0;
        }
        push(unit, out);
    }
    push(space, out);
    out.push(2);
}

impl CollationId {
    /// Order by code point without padding, outside any MySQL character set.
    pub const CODE_POINT: Self = Self(0);
    pub const BINARY: Self = Self(63);
    pub const LATIN1_SWEDISH_CI: Self = Self(8);
    pub const UTF8MB3_GENERAL_CI: Self = Self(33);
    pub const UTF8MB4_GENERAL_CI: Self = Self(45);
    pub const UTF8MB4_BIN: Self = Self(46);
    pub const UTF8MB4_0900_AI_CI: Self = Self(255);
    pub const UTF8MB4_0900_BIN: Self = Self(309);

    fn record(self) -> Option<&'static (u16, &'static str, u8, u8, Pad)> {
        COLLATIONS
            .binary_search_by_key(&self.0, |record| record.0)
            .ok()
            .map(|at| &COLLATIONS[at])
    }

    /// The collation numbered `id`; zero is [`Self::CODE_POINT`].
    pub fn from_id(id: u16) -> Option<Self> {
        (id == 0 || Self(id).record().is_some()).then_some(Self(id))
    }

    pub const fn id(self) -> u16 {
        self.0
    }

    /// The collation MySQL calls `name`, in any case.
    pub fn from_name(name: &str) -> Option<Self> {
        let name = name.to_ascii_lowercase();
        let name = match name.strip_prefix("utf8_") {
            Some(variant) => format!("utf8mb3_{variant}"),
            None => name,
        };
        COLLATIONS
            .iter()
            .find(|record| record.1 == name)
            .map(|record| Self(record.0))
    }

    pub fn name(self) -> &'static str {
        self.record().map_or("code_point", |record| record.1)
    }

    pub fn charset(self) -> CharsetId {
        self.record()
            .map_or(CharsetId::UTF8MB4, |record| CharsetId::at(record.2))
    }

    pub fn pad(self) -> Pad {
        self.record().map_or(Pad::None, |record| record.4)
    }

    pub fn sort_length(self) -> u8 {
        self.record().map_or(1, |record| record.3)
    }

    pub fn is_default(self) -> bool {
        self.charset().default_collation() == self
    }

    /// Whether this is a collation by code value, `binary` included.
    pub fn is_binary(self) -> bool {
        self.0 == 0 || self == Self::BINARY || self.name().ends_with("_bin")
    }

    pub fn ignores_case(self) -> bool {
        self.name().ends_with("_ci")
    }

    /// Every collation of the registry, by number.
    pub fn all() -> impl Iterator<Item = Self> {
        COLLATIONS.iter().map(|record| Self(record.0))
    }

    /// Whether this build holds the weights of the collation.
    pub fn is_supported(self) -> bool {
        self.resolved().is_some()
    }

    fn rule(self, name: &str) -> Option<Rule> {
        let charset = self.charset();
        if self.is_binary() {
            return Some(Rule::CodePoint);
        }
        if !charset.is_unicode() {
            let mut reader = Reader(section(5, name)?);
            let weights: Vec<Vec<u8>> = (0..256)
                .map(|_| {
                    let len = reader.byte();
                    (0..len).map(|_| reader.byte()).collect()
                })
                .collect();
            return Some(Rule::Bytes(charset, Vec::leak(weights)));
        }
        let uca = |table, levels| Some(Rule::Uca { table, levels });
        let variant = &name[charset.name().len() + 1..];
        match variant {
            "general_ci" => return Some(Rule::General(general())),
            "unicode_ci" => return uca(Uca::root(4), 1),
            "unicode_520_ci" => return uca(Uca::root(5), 1),
            _ => {}
        }
        let Some((language, strength)) = variant.split_once("0900_") else {
            return uca(Uca::tailored(&format!("utf8mb4_{variant}"))?, 1);
        };
        let table = if language.is_empty() {
            Uca::root(9)
        } else {
            Uca::tailored(&format!("utf8mb4_{language}0900_as_cs"))?
        };
        uca(
            table,
            match strength {
                "ai_ci" => 1,
                "as_ci" => 2,
                "as_cs" => 3,
                _ => return None,
            },
        )
    }

    fn build(self) -> Option<Collation> {
        let (rule, pad) = if self.0 == 0 {
            (Rule::CodePoint, Pad::None)
        } else {
            let (_, name, _, _, pad) = *self.record()?;
            if !self.charset().is_supported() {
                return None;
            }
            (self.rule(name)?, pad)
        };
        let ascii = ascii_weights(&rule);
        Some(Collation { rule, pad, ascii })
    }

    fn resolved(self) -> Option<&'static Collation> {
        static BUILT: [OnceLock<Option<Collation>>; 400] = [const { OnceLock::new() }; 400];
        BUILT
            .get(usize::from(self.0))?
            .get_or_init(|| self.build())
            .as_ref()
    }

    /// The rules of the collation. One whose weights are not bundled cannot be
    /// chosen for a column or a session, so the code point order it would get
    /// here is never stored.
    fn rules(self) -> &'static Collation {
        static CODE_POINT: Collation = Collation {
            rule: Rule::CodePoint,
            pad: Pad::None,
            ascii: None,
        };
        self.resolved().unwrap_or(&CODE_POINT)
    }

    pub fn compare(self, left: &str, right: &str) -> Ordering {
        if self.key_is_text() {
            return left.as_bytes().cmp(right.as_bytes());
        }
        if left == right {
            return Ordering::Equal;
        }
        let rules = self.rules();
        if let Some(weights) = &rules.ascii
            && left.is_ascii()
            && right.is_ascii()
            && let Some(ordering) = rules.compare_ascii(weights, left.as_bytes(), right.as_bytes())
        {
            return ordering;
        }
        rules.key(left).cmp(&rules.key(right))
    }

    /// Bytes that order and compare equal exactly as the text does.
    pub fn sort_key(self, text: &str) -> Vec<u8> {
        self.rules().key(text)
    }

    /// Whether the text orders by its own bytes and so is its own sort key.
    pub fn key_is_text(self) -> bool {
        self.0 == 0 || self == Self::UTF8MB4_0900_BIN
    }

    /// The bytes `WEIGHT_STRING` shows.
    pub fn weight_string(self, text: &str) -> Vec<u8> {
        match &self.rules().rule {
            Rule::CodePoint if self.charset().is_unicode() && self != Self::UTF8MB4_0900_BIN => {
                text.chars()
                    .flat_map(|c| (c as u32).to_be_bytes().into_iter().skip(1))
                    .collect()
            }
            Rule::CodePoint => self.charset().encode(text).0,
            Rule::General(map) => text
                .chars()
                .flat_map(|c| general_weight(map, c).to_be_bytes())
                .collect(),
            Rule::Bytes(charset, weights) => charset
                .encode(text)
                .0
                .iter()
                .flat_map(|byte| weights[usize::from(*byte)].iter().copied())
                .collect(),
            Rule::Uca { table, levels } => {
                let mut out = Levels::default();
                table.text(text, &mut out);
                join_levels(&out[..*levels])
            }
        }
    }

    /// Whether two characters weigh the same on their own, the rule of `LIKE`.
    pub fn same_character(self, a: char, b: char) -> bool {
        if a == b {
            return true;
        }
        match &self.rules().rule {
            Rule::CodePoint => false,
            Rule::General(map) => general_weight(map, a) == general_weight(map, b),
            Rule::Bytes(charset, weights) => match (charset.byte(a), charset.byte(b)) {
                (Some(a), Some(b)) => weights[usize::from(a)] == weights[usize::from(b)],
                _ => false,
            },
            Rule::Uca { table, levels } => {
                // Simple ASCII characters have a single primary weight in
                // collations for which the table was constructed.
                if *levels == 1
                    && a.is_ascii()
                    && b.is_ascii()
                    && let Some(weights) = &self.rules().ascii
                {
                    return weights[a as usize] == weights[b as usize];
                }
                let (mut x, mut y) = (Levels::default(), Levels::default());
                table.character(a as u32, &mut x);
                table.character(b as u32, &mut y);
                x[..*levels] == y[..*levels]
            }
        }
    }

    /// [`Self::group_key`] appended to `out`, which a caller keeps across
    /// rows.
    pub fn group_key_into(self, text: &str, out: &mut Vec<u8>) {
        if self.key_is_text() {
            out.extend_from_slice(text.as_bytes());
        } else {
            self.rules().key_into(text, out);
        }
    }

    /// `text` as it is hashed and compared when grouping by equality.
    pub fn group_key(self, text: &str) -> Cow<'_, [u8]> {
        if self.key_is_text() {
            Cow::Borrowed(text.as_bytes())
        } else {
            Cow::Owned(self.sort_key(text))
        }
    }
}

fn join_levels(levels: &[Vec<u16>]) -> Vec<u8> {
    let mut out = Vec::with_capacity(levels.iter().map(|level| level.len() * 2 + 2).sum());
    for (at, level) in levels.iter().enumerate() {
        if at > 0 {
            out.extend([0, 0]);
        }
        out.extend(level.iter().flat_map(|weight| weight.to_be_bytes()));
    }
    out
}

fn ascii_weights(rule: &Rule) -> Option<[u16; 128]> {
    let mut out = [0; 128];
    for (at, slot) in out.iter_mut().enumerate() {
        match rule {
            Rule::CodePoint => *slot = at as u16,
            Rule::General(map) => *slot = general_weight(map, at as u8 as char),
            Rule::Bytes(_, weights) => match weights[at].as_slice() {
                [weight] => *slot = u16::from(*weight),
                _ => return None,
            },
            Rule::Uca { table, .. } => {
                if !table.contractions.is_empty() {
                    return None;
                }
                let mut levels = Levels::default();
                table.character(at as u32, &mut levels);
                match levels[0].as_slice() {
                    [] => {}
                    [weight] => *slot = *weight,
                    _ => return None,
                }
            }
        }
    }
    Some(out)
}

impl Collation {
    /// `None` when a later level has to decide.
    fn compare_ascii(&self, weights: &[u16; 128], left: &[u8], right: &[u8]) -> Option<Ordering> {
        let weight = |byte: &u8| weights[usize::from(*byte)];
        // Only the Unicode weights leave characters out.
        let ignorable = matches!(self.rule, Rule::Uca { .. });
        // The common texts differ early and hold no ignorable character.
        let shared = left
            .iter()
            .zip(right)
            .take_while(|(a, b)| weight(a) == weight(b))
            .count();
        if let (Some(a), Some(b)) = (left.get(shared), right.get(shared)) {
            let (a, b) = (weight(a), weight(b));
            if !ignorable || a != 0 && b != 0 {
                return Some(a.cmp(&b));
            }
        }
        let units = |text: &[u8]| -> Vec<u16> {
            text.iter()
                .map(weight)
                .filter(|weight| !ignorable || *weight != 0)
                .collect()
        };
        let (a, b) = (units(left), units(right));
        let ordering = match self.pad {
            Pad::None => a.cmp(&b),
            Pad::Space => {
                let space = weight(&b' ');
                let at = |units: &[u16], at: usize| units.get(at).copied().unwrap_or(space);
                (0..a.len().max(b.len()))
                    .map(|i| at(&a, i).cmp(&at(&b, i)))
                    .find(|ordering| ordering.is_ne())
                    .unwrap_or(Ordering::Equal)
            }
        };
        let decided = match &self.rule {
            Rule::Uca { levels, .. } => ordering.is_ne() || *levels == 1,
            _ => true,
        };
        decided.then_some(ordering)
    }

    fn key(&self, text: &str) -> Vec<u8> {
        let mut out = Vec::new();
        self.key_into(text, &mut out);
        out
    }

    /// Append the sort key of `text` to `out`.
    fn key_into(&self, text: &str, out: &mut Vec<u8>) {
        match self.ascii_keyed(text) {
            Some(ascii) => self.ascii_key_into(ascii, text, out),
            None => out.extend(self.weighed_key(text)),
        }
    }

    /// The ASCII weight table, when `text` is ASCII and this collation keys
    /// the primary level only, so each byte has one primary weight or none.
    fn ascii_keyed(&self, text: &str) -> Option<&[u16; 128]> {
        let ascii = self.ascii.as_ref()?;
        let Rule::Uca { levels, .. } = &self.rule else {
            return None;
        };
        ((*levels == 1 || self.pad == Pad::Space) && text.is_ascii()).then_some(ascii)
    }

    /// The key read from the table without building the weight levels.
    #[cfg(test)]
    fn ascii_key(&self, ascii: &[u16; 128], text: &str) -> Vec<u8> {
        let mut out = Vec::new();
        self.ascii_key_into(ascii, text, &mut out);
        out
    }

    fn ascii_key_into(&self, ascii: &[u16; 128], text: &str, out: &mut Vec<u8>) {
        out.reserve(text.len() * 2 + 3);
        let weights = text
            .bytes()
            .map(|byte| ascii[usize::from(byte)])
            .filter(|weight| *weight != 0);
        if self.pad == Pad::None {
            out.extend(weights.flat_map(u16::to_be_bytes));
        } else {
            push_padded(weights, ascii[0x20], true, out);
        }
    }

    fn weighed_key(&self, text: &str) -> Vec<u8> {
        let mut out = Vec::with_capacity(text.len() * 2 + 3);
        match (&self.rule, self.pad) {
            (Rule::CodePoint, Pad::None) => out.extend(text.as_bytes()),
            (Rule::CodePoint, Pad::Space) => {
                push_padded(text.bytes().map(u16::from), 0x20, false, &mut out);
            }
            (Rule::General(map), _) => push_padded(
                text.chars().map(|c| general_weight(map, c)),
                0x20,
                true,
                &mut out,
            ),
            (Rule::Bytes(charset, weights), _) => {
                let space = weights[0x20].first().copied().unwrap_or(0x20);
                let bytes = charset.encode(text).0;
                let units = bytes
                    .iter()
                    .flat_map(|byte| weights[usize::from(*byte)].iter().copied())
                    .map(u16::from);
                push_padded(units, u16::from(space), false, &mut out);
            }
            (Rule::Uca { table, levels }, pad) => {
                let mut weights = Levels::default();
                table.text(text, &mut weights);
                if pad == Pad::None {
                    return join_levels(&weights[..*levels]);
                }
                let mut space = Levels::default();
                table.character(0x20, &mut space);
                let space = space[0].first().copied().unwrap_or(0);
                push_padded(weights[0].iter().copied(), space, true, &mut out);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn ascii_character_comparison_matches_weights() {
        use super::{CollationId, Levels, Rule};
        for name in [
            "utf8mb4_0900_ai_ci",
            "utf8mb4_unicode_ci",
            "utf8mb4_0900_as_cs",
        ] {
            let id = CollationId::from_name(name).unwrap();
            let Rule::Uca { table, levels } = &id.rules().rule else {
                panic!("expected UCA")
            };
            for a in 0..128u8 {
                for b in 0..128u8 {
                    let (mut x, mut y) = (Levels::default(), Levels::default());
                    table.character(u32::from(a), &mut x);
                    table.character(u32::from(b), &mut y);
                    assert_eq!(
                        id.same_character(a as char, b as char),
                        x[..*levels] == y[..*levels],
                        "{name} {a} {b}"
                    );
                }
            }
        }
    }
    use super::*;

    fn collation(name: &str) -> CollationId {
        CollationId::from_name(name).unwrap()
    }

    #[test]
    fn ascii_sort_keys_match_the_weighed_keys() {
        let texts = [
            "",
            " ",
            "a",
            "A",
            "abc",
            "ABC",
            "a b",
            "a  ",
            "  a",
            "Z-z_9",
            "status",
            "SHIPPED ",
            "x\ty",
            "\u{1}ctl",
            "!\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~",
            "1234567890",
        ];
        let mut tried = 0;
        for id in CollationId::all().filter(|id| id.is_supported()) {
            let rules = id.rules();
            for text in texts {
                if let Some(ascii) = rules.ascii_keyed(text) {
                    tried += 1;
                    assert_eq!(
                        rules.ascii_key(ascii, text),
                        rules.weighed_key(text),
                        "{} {text:?}",
                        id.name()
                    );
                }
            }
        }
        assert!(tried > 100, "only {tried} keys took the ASCII path");
    }

    #[test]
    fn reference_weight_strings() {
        // Read from MySQL 8.4 with WEIGHT_STRING.
        for (name, text, expected) in [
            ("utf8mb4_0900_as_cs", "a", "1C470000002000000002"),
            ("utf8mb4_0900_as_cs", "A", "1C470000002000000008"),
            ("utf8mb4_0900_as_cs", "á", "1C47000000200024000000020002"),
            (
                "utf8mb4_0900_as_cs",
                "ß",
                "1E711E7100000020011000200000000400040004",
            ),
            (
                "utf8mb4_0900_as_cs",
                "가",
                "3BF53C73000000200020000000020002",
            ),
            ("utf8mb4_0900_as_cs", "中", "FB40CE2D0000002000000002"),
            ("utf8mb4_0900_ai_ci", "a b", "1C4702091C60"),
            ("utf8mb4_unicode_ci", "aá", "0E330E33"),
            ("utf8mb4_general_ci", "aá😀", "00410041FFFD"),
            ("utf8mb4_unicode_520_ci", "aá😀", "120F120FFBC3F600"),
            (
                "utf8mb4_unicode_520_ci",
                "\u{9fa5}\u{9fa6}\u{ac00}\u{d7a3}\u{20000}\u{2b734}",
                "FB419FA5FBC19FA6FBC1AC00FBC1D7A3FBC48000FBC5B734",
            ),
            ("utf8mb4_0900_ai_ci", "\u{20000}", "FB848000"),
            ("utf8mb4_bin", "aá", "0000610000E1"),
            ("latin1_swedish_ci", "aá", "4141"),
            (
                "utf8mb4_hu_0900_as_cs",
                "dzs",
                "1C8F54A554A500000020000000080022",
            ),
            (
                "utf8mb4_da_0900_as_cs",
                "aa",
                "1F9854A700000020000003020322",
            ),
        ] {
            let hex: String = collation(name)
                .weight_string(text)
                .iter()
                .map(|byte| format!("{byte:02X}"))
                .collect();
            assert_eq!(hex, expected, "{name} {text}");
        }
    }

    #[test]
    fn keys_order_as_comparison_does() {
        let texts = [
            "", " ", "  ", "a", "A", "a ", "a  ", "a\t", "a \t", "a  \t", "a b", "a  b", "á",
            "a\u{301}", "ab", "b", "ß", "ss", "Ss", "\u{0}", "a\u{0}", "😀", "ação", "acao", "ch",
            "cz", "I", "ı", "İ", "i", "aa", "å", "z",
        ];
        for id in CollationId::all().filter(|id| id.is_supported()) {
            for a in texts {
                assert_eq!(id.compare(a, a), Ordering::Equal);
                for b in texts {
                    assert_eq!(
                        id.compare(a, b),
                        id.sort_key(a).cmp(&id.sort_key(b)),
                        "{} {a:?} {b:?}",
                        id.name()
                    );
                }
            }
        }
    }

    #[test]
    fn padding_compares_as_spaces() {
        let general = collation("utf8mb4_general_ci");
        assert_eq!(general.compare("a", "a  "), Ordering::Equal);
        assert_eq!(general.compare("a", "a\t"), Ordering::Greater);
        assert_eq!(general.compare("a", "a \t"), Ordering::Greater);
        assert_eq!(general.compare("a b", "a  b"), Ordering::Greater);
        let ai_ci = CollationId::UTF8MB4_0900_AI_CI;
        assert_eq!(ai_ci.compare("a", "a "), Ordering::Less);
        assert_eq!(ai_ci.compare("Ação", "acao"), Ordering::Equal);
    }
}

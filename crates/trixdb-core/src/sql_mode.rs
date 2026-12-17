//! MySQL's `sql_mode`: the flags, their names and the composites.

/// The flags of `sql_mode`, with the bits MySQL gives them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct SqlModes(pub u64);

const MODE_NAMES: [(&str, u64); 18] = [
    ("REAL_AS_FLOAT", 1),
    ("PIPES_AS_CONCAT", 2),
    ("ANSI_QUOTES", 4),
    ("IGNORE_SPACE", 8),
    ("ONLY_FULL_GROUP_BY", 32),
    ("NO_UNSIGNED_SUBTRACTION", 64),
    ("NO_DIR_IN_CREATE", 128),
    ("ANSI", 1 << 18),
    ("NO_AUTO_VALUE_ON_ZERO", 1 << 19),
    ("NO_BACKSLASH_ESCAPES", 1 << 20),
    ("STRICT_TRANS_TABLES", 1 << 21),
    ("STRICT_ALL_TABLES", 1 << 22),
    ("NO_ZERO_IN_DATE", 1 << 23),
    ("NO_ZERO_DATE", 1 << 24),
    ("ALLOW_INVALID_DATES", 1 << 25),
    ("ERROR_FOR_DIVISION_BY_ZERO", 1 << 26),
    ("TRADITIONAL", 1 << 27),
    ("HIGH_NOT_PRECEDENCE", 1 << 29),
];

const LATE_MODE_NAMES: [(&str, u64); 3] = [
    ("NO_ENGINE_SUBSTITUTION", 1 << 30),
    ("PAD_CHAR_TO_FULL_LENGTH", 1 << 31),
    ("TIME_TRUNCATE_FRACTIONAL", 1 << 32),
];

impl SqlModes {
    pub const REAL_AS_FLOAT: u64 = 1;
    pub const PIPES_AS_CONCAT: u64 = 2;
    pub const ANSI_QUOTES: u64 = 4;
    pub const IGNORE_SPACE: u64 = 8;
    pub const ONLY_FULL_GROUP_BY: u64 = 32;
    pub const NO_UNSIGNED_SUBTRACTION: u64 = 64;
    const ANSI: u64 = 1 << 18;
    pub const NO_AUTO_VALUE_ON_ZERO: u64 = 1 << 19;
    pub const NO_BACKSLASH_ESCAPES: u64 = 1 << 20;
    const STRICT_TRANS_TABLES: u64 = 1 << 21;
    const STRICT_ALL_TABLES: u64 = 1 << 22;
    pub const NO_ZERO_IN_DATE: u64 = 1 << 23;
    pub const NO_ZERO_DATE: u64 = 1 << 24;
    pub const ALLOW_INVALID_DATES: u64 = 1 << 25;
    pub const ERROR_FOR_DIVISION_BY_ZERO: u64 = 1 << 26;
    const TRADITIONAL: u64 = 1 << 27;
    pub const HIGH_NOT_PRECEDENCE: u64 = 1 << 29;
    const NO_ENGINE_SUBSTITUTION: u64 = 1 << 30;
    pub const PAD_CHAR_TO_FULL_LENGTH: u64 = 1 << 31;
    pub const TIME_TRUNCATE_FRACTIONAL: u64 = 1 << 32;

    /// The modes a MySQL 8.4 server starts with.
    pub const DEFAULT: Self = Self(
        Self::ONLY_FULL_GROUP_BY
            | Self::STRICT_TRANS_TABLES
            | Self::NO_ZERO_IN_DATE
            | Self::NO_ZERO_DATE
            | Self::ERROR_FOR_DIVISION_BY_ZERO
            | Self::NO_ENGINE_SUBSTITUTION,
    );

    /// The modes that change how text is read.
    pub const LEXICAL: u64 = Self::PIPES_AS_CONCAT
        | Self::ANSI_QUOTES
        | Self::IGNORE_SPACE
        | Self::NO_BACKSLASH_ESCAPES
        | Self::HIGH_NOT_PRECEDENCE
        | Self::REAL_AS_FLOAT;

    pub fn has(self, flag: u64) -> bool {
        self.0 & flag != 0
    }

    pub fn strict(self) -> bool {
        self.has(Self::STRICT_TRANS_TABLES | Self::STRICT_ALL_TABLES)
    }

    pub fn lexical(self) -> Self {
        Self(self.0 & Self::LEXICAL)
    }

    fn names() -> impl Iterator<Item = (&'static str, u64)> {
        MODE_NAMES.into_iter().chain(LATE_MODE_NAMES)
    }

    /// Composite modes switch on the ones they stand for.
    fn expanded(self) -> Self {
        let mut bits = self.0;
        if self.has(Self::ANSI) {
            bits |= Self::REAL_AS_FLOAT
                | Self::PIPES_AS_CONCAT
                | Self::ANSI_QUOTES
                | Self::IGNORE_SPACE
                | Self::ONLY_FULL_GROUP_BY;
        }
        if self.has(Self::TRADITIONAL) {
            bits |= Self::STRICT_TRANS_TABLES
                | Self::STRICT_ALL_TABLES
                | Self::NO_ZERO_IN_DATE
                | Self::NO_ZERO_DATE
                | Self::ERROR_FOR_DIVISION_BY_ZERO
                | Self::NO_ENGINE_SUBSTITUTION;
        }
        Self(bits)
    }

    /// Read a `sql_mode` value; the error names the part that is no mode.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut bits = 0;
        for part in text.split(',') {
            let name = part.trim_end();
            if name.is_empty() {
                continue;
            }
            match Self::names().find(|(known, _)| known.eq_ignore_ascii_case(name)) {
                Some((_, flag)) => bits |= flag,
                None => return Err(name.to_string()),
            }
        }
        Ok(Self(bits).expanded())
    }

    /// Modes given as a number, if every bit names one.
    pub fn from_bits(bits: u64) -> Option<Self> {
        let known = Self::names().fold(0, |known, (_, flag)| known | flag);
        // Bits of modes earlier versions had are refused, as 8.4 does.
        (bits & !known == 0).then(|| Self(bits).expanded())
    }
}

impl std::fmt::Display for SqlModes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut first = true;
        for (name, flag) in Self::names() {
            if self.has(flag) {
                if !first {
                    f.write_str(",")?;
                }
                first = false;
                f.write_str(name)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_parse_and_print_as_the_server_does() {
        let default = SqlModes::DEFAULT.to_string();
        assert_eq!(
            default,
            "ONLY_FULL_GROUP_BY,STRICT_TRANS_TABLES,NO_ZERO_IN_DATE,NO_ZERO_DATE,ERROR_FOR_DIVISION_BY_ZERO,NO_ENGINE_SUBSTITUTION"
        );
        assert_eq!(SqlModes::parse(&default), Ok(SqlModes::DEFAULT));
        assert_eq!(
            SqlModes::parse("ansi").unwrap().to_string(),
            "REAL_AS_FLOAT,PIPES_AS_CONCAT,ANSI_QUOTES,IGNORE_SPACE,ONLY_FULL_GROUP_BY,ANSI"
        );
        assert_eq!(SqlModes::parse("bogus"), Err("bogus".to_string()));
        assert_eq!(SqlModes::parse("").unwrap().0, 0);
        assert!(SqlModes::from_bits(16).is_none());
    }
}

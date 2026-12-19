use std::ops::{BitAnd, BitOr, BitOrAssign};

macro_rules! flags {
    ($name:ident, $ty:ty, $($flag:ident = $value:expr),* $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
        pub struct $name(pub $ty);
        #[allow(dead_code)]
        impl $name {
            $(pub const $flag: Self = Self($value);)*
            pub const fn empty() -> Self { Self(0) }
            pub const fn bits(self) -> $ty { self.0 }
            pub const fn contains(self, other: Self) -> bool { self.0 & other.0 == other.0 }
            pub const fn from_bits_truncate(bits: $ty) -> Self { Self(bits) }
        }
        impl BitOr for $name { type Output = Self; fn bitor(self, rhs: Self) -> Self { Self(self.0 | rhs.0) } }
        impl BitAnd for $name { type Output = Self; fn bitand(self, rhs: Self) -> Self { Self(self.0 & rhs.0) } }
        impl BitOrAssign for $name { fn bitor_assign(&mut self, rhs: Self) { self.0 |= rhs.0; } }
    };
}

flags!(
    ColumnFlags,
    u16,
    NOT_NULL_FLAG = 1,
    UNSIGNED_FLAG = 32,
    ZEROFILL_FLAG = 64,
    BINARY_FLAG = 128,
    BLOB_FLAG = 16,
    ENUM_FLAG = 256,
    SET_FLAG = 2048
);
flags!(
    StatusFlags,
    u16,
    SERVER_STATUS_IN_TRANS = 1,
    SERVER_STATUS_AUTOCOMMIT = 2,
    SERVER_MORE_RESULTS_EXISTS = 8
);
flags!(CapabilityFlags, u32, CLIENT_FOUND_ROWS = 2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(non_camel_case_types)]
#[repr(u8)]
pub enum ColumnType {
    MYSQL_TYPE_TINY = 1,
    MYSQL_TYPE_SHORT = 2,
    MYSQL_TYPE_LONG = 3,
    MYSQL_TYPE_FLOAT = 4,
    MYSQL_TYPE_DOUBLE = 5,
    MYSQL_TYPE_TIMESTAMP = 7,
    MYSQL_TYPE_LONGLONG = 8,
    MYSQL_TYPE_DATE = 10,
    MYSQL_TYPE_TIME = 11,
    MYSQL_TYPE_DATETIME = 12,
    MYSQL_TYPE_YEAR = 13,
    MYSQL_TYPE_BIT = 16,
    MYSQL_TYPE_JSON = 245,
    MYSQL_TYPE_NEWDECIMAL = 246,
    MYSQL_TYPE_BLOB = 252,
    MYSQL_TYPE_VAR_STRING = 253,
    MYSQL_TYPE_STRING = 254,
    MYSQL_TYPE_GEOMETRY = 255,
}

#[derive(Debug, Clone)]
pub struct Column {
    pub table: String,
    pub column: String,
    pub coltype: ColumnType,
    pub colflags: ColumnFlags,
    pub decimals: u8,
    pub collation: u16,
    pub length: u32,
}

#[derive(Debug, Clone, Default)]
pub struct OkResponse {
    pub affected_rows: u64,
    pub last_insert_id: u64,
    pub status_flags: StatusFlags,
    pub warnings: u16,
    pub info: String,
}

#[derive(Debug, Clone, Copy)]
#[allow(non_camel_case_types)]
#[repr(u16)]
pub enum ErrorKind {
    ER_OUT_OF_RESOURCES = 1041,
    ER_UNKNOWN_COM_ERROR = 1047,
    ER_UNKNOWN_ERROR = 1105,
    ER_UNKNOWN_STMT_HANDLER = 1243,
    ER_MAX_PREPARED_STMT_COUNT_REACHED = 1461,
    ER_ACCESS_DENIED_NO_PASSWORD_ERROR = 1698,
}

#[derive(Debug, Clone, Copy)]
pub struct ErrorCode {
    pub code: u16,
    pub state: [u8; 5],
}

impl From<ErrorKind> for ErrorCode {
    fn from(kind: ErrorKind) -> Self {
        let code = kind as u16;
        let state = match kind {
            ErrorKind::ER_UNKNOWN_COM_ERROR => *b"08S01",
            ErrorKind::ER_ACCESS_DENIED_NO_PASSWORD_ERROR => *b"28000",
            ErrorKind::ER_MAX_PREPARED_STMT_COUNT_REACHED => *b"42000",
            _ => *b"HY000",
        };
        Self { code, state }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn renderer_sqlstates_match_the_recorded_mysql_error_codes() {
        let mut codes = Vec::new();
        for line in include_str!("../tests/fixtures/mysql_sqlstate.tsv").lines() {
            if line.starts_with('#') {
                continue;
            }
            let (code, state) = line.split_once('\t').unwrap();
            let code: u16 = code.parse().unwrap();
            assert_eq!(
                trixdb_sql::mysql::sqlstate(code),
                state,
                "SQLSTATE for {code}"
            );
            codes.push(code);
        }
        assert_eq!(codes, trixdb_sql::mysql::EMITTED_CODES);
    }

    #[test]
    fn protocol_error_states_match_mysql() {
        use super::{ErrorCode, ErrorKind};
        for (kind, state) in [
            (ErrorKind::ER_OUT_OF_RESOURCES, *b"HY000"),
            (ErrorKind::ER_UNKNOWN_COM_ERROR, *b"08S01"),
            (ErrorKind::ER_UNKNOWN_ERROR, *b"HY000"),
            (ErrorKind::ER_UNKNOWN_STMT_HANDLER, *b"HY000"),
            (ErrorKind::ER_MAX_PREPARED_STMT_COUNT_REACHED, *b"42000"),
            (ErrorKind::ER_ACCESS_DENIED_NO_PASSWORD_ERROR, *b"28000"),
        ] {
            assert_eq!(ErrorCode::from(kind).state, state);
        }
    }
}

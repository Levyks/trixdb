//! The words the grammar knows, found without allocating.

macro_rules! keywords {
    ($($name:ident = $text:literal),* $(,)?) => {
        /// A word with a meaning somewhere in the grammar. No word is reserved
        /// here: whether one can be a name depends on where it stands.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[repr(u16)]
        pub enum Kw {
            /// A word the grammar gives no meaning.
            None,
            $($name),*
        }

        const WORDS: &[(&str, Kw)] = &[$(($text, Kw::$name)),*];

        impl Kw {
            /// The word in upper case.
            pub const fn text(self) -> &'static str {
                match self {
                    Kw::None => "",
                    $(Kw::$name => $text),*
                }
            }
        }
    };
}

keywords! {
    Absent = "ABSENT", Action = "ACTION", Add = "ADD", After = "AFTER", Against = "AGAINST",
    Algorithm = "ALGORITHM", All = "ALL", Alter = "ALTER", Always = "ALWAYS", Analyze = "ANALYZE",
    And = "AND", Any = "ANY", Apply = "APPLY", Array = "ARRAY", As = "AS", Asc = "ASC",
    Ascii = "ASCII", At = "AT", Authorization = "AUTHORIZATION", AutoIncrement = "AUTO_INCREMENT",
    Begin = "BEGIN", Between = "BETWEEN", Bigint = "BIGINT", Binary = "BINARY",
    BinaryDouble = "BINARY_DOUBLE", BinaryFloat = "BINARY_FLOAT", Bit = "BIT", Blob = "BLOB",
    Body = "BODY", Bool = "BOOL", Boolean = "BOOLEAN", Both = "BOTH", Btree = "BTREE", By = "BY",
    Byte = "BYTE", Cache = "CACHE", Cascade = "CASCADE", Cascaded = "CASCADED", Case = "CASE",
    Cast = "CAST", Ceil = "CEIL", Ceiling = "CEILING", Chain = "CHAIN", Change = "CHANGE",
    Char = "CHAR", Character = "CHARACTER", Charset = "CHARSET", Check = "CHECK", Clob = "CLOB",
    Cluster = "CLUSTER", Collate = "COLLATE", Collation = "COLLATION", Column = "COLUMN",
    Columns = "COLUMNS", Comment = "COMMENT", Commit = "COMMIT", Committed = "COMMITTED",
    Compute = "COMPUTE", Conditional = "CONDITIONAL", Connect = "CONNECT",
    ConnectByRoot = "CONNECT_BY_ROOT", Consistent = "CONSISTENT", Constraint = "CONSTRAINT",
    Constraints = "CONSTRAINTS", Convert = "CONVERT", Count = "COUNT", Create = "CREATE",
    Cross = "CROSS", Cube = "CUBE", Current = "CURRENT", CurrentDate = "CURRENT_DATE",
    CurrentTime = "CURRENT_TIME", CurrentTimestamp = "CURRENT_TIMESTAMP",
    CurrentUser = "CURRENT_USER", Cycle = "CYCLE", Data = "DATA", Database = "DATABASE",
    Databases = "DATABASES", Date = "DATE", Datetime = "DATETIME", Day = "DAY", Dec = "DEC",
    Decimal = "DECIMAL", Default = "DEFAULT", Deferrable = "DEFERRABLE", Deferred = "DEFERRED",
    Definer = "DEFINER", Delayed = "DELAYED", Delete = "DELETE", DenseRank = "DENSE_RANK",
    Desc = "DESC", Describe = "DESCRIBE", Disable = "DISABLE", Distinct = "DISTINCT",
    Distinctrow = "DISTINCTROW", Distribute = "DISTRIBUTE", Div = "DIV", Double = "DOUBLE",
    Drop = "DROP", Duplicate = "DUPLICATE", Else = "ELSE", Empty = "EMPTY", Enable = "ENABLE",
    End = "END", Enforced = "ENFORCED", Engine = "ENGINE", Enum = "ENUM", Error = "ERROR",
    Escape = "ESCAPE", Except = "EXCEPT", Exclude = "EXCLUDE", Exists = "EXISTS",
    Expansion = "EXPANSION", Explain = "EXPLAIN", Extended = "EXTENDED", Extract = "EXTRACT",
    False = "FALSE", Fetch = "FETCH", First = "FIRST", Fixed = "FIXED", Float = "FLOAT",
    Floor = "FLOOR", Following = "FOLLOWING", For = "FOR", Force = "FORCE", Foreign = "FOREIGN",
    Format = "FORMAT", From = "FROM", Full = "FULL", Fulltext = "FULLTEXT",
    Generated = "GENERATED", GetFormat = "GET_FORMAT", Global = "GLOBAL", Group = "GROUP",
    GroupConcat = "GROUP_CONCAT", Grouping = "GROUPING", Groups = "GROUPS", Hash = "HASH",
    Having = "HAVING", HighPriority = "HIGH_PRIORITY", Hour = "HOUR", Identity = "IDENTITY",
    If = "IF", Ignore = "IGNORE", Ilike = "ILIKE", Immediate = "IMMEDIATE", In = "IN",
    Include = "INCLUDE", Increment = "INCREMENT", Index = "INDEX", Indexes = "INDEXES",
    Initially = "INITIALLY", Inner = "INNER", Inplace = "INPLACE", Insert = "INSERT", Int = "INT",
    Int2 = "INT2", Int4 = "INT4", Int8 = "INT8", Integer = "INTEGER", Intersect = "INTERSECT",
    Interval = "INTERVAL", Into = "INTO", Invisible = "INVISIBLE", Invoker = "INVOKER", Is = "IS",
    Isolation = "ISOLATION", Join = "JOIN", Json = "JSON", JsonExists = "JSON_EXISTS",
    JsonObject = "JSON_OBJECT", JsonQuery = "JSON_QUERY", JsonTable = "JSON_TABLE",
    JsonValue = "JSON_VALUE", Keep = "KEEP", Key = "KEY", Keys = "KEYS", Language = "LANGUAGE",
    Last = "LAST", Lateral = "LATERAL", Leading = "LEADING", Left = "LEFT", Less = "LESS",
    Level = "LEVEL", Like = "LIKE", Limit = "LIMIT", Local = "LOCAL", Localtime = "LOCALTIME",
    Localtimestamp = "LOCALTIMESTAMP", Lock = "LOCK", Locked = "LOCKED", Long = "LONG",
    Longblob = "LONGBLOB", Longtext = "LONGTEXT", LowPriority = "LOW_PRIORITY", Match = "MATCH",
    Matched = "MATCHED", Materialized = "MATERIALIZED", Maxvalue = "MAXVALUE",
    Mediumblob = "MEDIUMBLOB", Mediumint = "MEDIUMINT", Mediumtext = "MEDIUMTEXT",
    Member = "MEMBER", Merge = "MERGE", Minus = "MINUS", Minute = "MINUTE",
    Minvalue = "MINVALUE", Mismatch = "MISMATCH", Mod = "MOD", Mode = "MODE", Modify = "MODIFY",
    Month = "MONTH", National = "NATIONAL", Natural = "NATURAL", Nchar = "NCHAR",
    Nclob = "NCLOB", Nested = "NESTED", Next = "NEXT", No = "NO", Nocache = "NOCACHE",
    Nocycle = "NOCYCLE", Nomaxvalue = "NOMAXVALUE", Nominvalue = "NOMINVALUE",
    Noorder = "NOORDER", Norely = "NORELY", Not = "NOT", Novalidate = "NOVALIDATE",
    Nowait = "NOWAIT", Null = "NULL", Nulls = "NULLS", Number = "NUMBER", Numeric = "NUMERIC",
    Nvarchar = "NVARCHAR", Nvarchar2 = "NVARCHAR2", Object = "OBJECT", Of = "OF",
    Offset = "OFFSET", On = "ON", Only = "ONLY", Option = "OPTION", Or = "OR", Order = "ORDER",
    Ordinality = "ORDINALITY", Outer = "OUTER", Over = "OVER", Overflow = "OVERFLOW",
    Partition = "PARTITION", Passing = "PASSING", Path = "PATH", Percent = "PERCENT",
    Pivot = "PIVOT", Plan = "PLAN", Position = "POSITION", Preceding = "PRECEDING",
    Precision = "PRECISION", Preserve = "PRESERVE", Primary = "PRIMARY", Prior = "PRIOR",
    Qualify = "QUALIFY", Quarter = "QUARTER", Query = "QUERY", Quick = "QUICK", Range = "RANGE", Raw = "RAW",
    Read = "READ", Real = "REAL", Recursive = "RECURSIVE", References = "REFERENCES",
    Regexp = "REGEXP", Release = "RELEASE", Rely = "RELY", Rename = "RENAME",
    Repeatable = "REPEATABLE", Replace = "REPLACE", Respect = "RESPECT", Restrict = "RESTRICT",
    Returning = "RETURNING", Reuse = "REUSE", Right = "RIGHT", Rlike = "RLIKE",
    Rollback = "ROLLBACK", Rollup = "ROLLUP", Row = "ROW", Rowid = "ROWID", Rows = "ROWS",
    Savepoint = "SAVEPOINT", Schema = "SCHEMA", Schemas = "SCHEMAS", Second = "SECOND",
    Security = "SECURITY", Select = "SELECT", Separator = "SEPARATOR", Sequence = "SEQUENCE",
    Serializable = "SERIALIZABLE", Session = "SESSION", Set = "SET", Sets = "SETS",
    Share = "SHARE", Show = "SHOW", Siblings = "SIBLINGS", Signed = "SIGNED", Skip = "SKIP",
    Smallint = "SMALLINT", Snapshot = "SNAPSHOT", Some = "SOME", Sort = "SORT",
    Sounds = "SOUNDS", Spatial = "SPATIAL", Sql = "SQL", SqlNoCache = "SQL_NO_CACHE",
    Start = "START", Statistics = "STATISTICS", Status = "STATUS", Storage = "STORAGE",
    Stored = "STORED", StraightJoin = "STRAIGHT_JOIN", Substr = "SUBSTR",
    Substring = "SUBSTRING", Table = "TABLE", Tables = "TABLES", Temporary = "TEMPORARY",
    Temptable = "TEMPTABLE", Text = "TEXT", Than = "THAN", Then = "THEN", Ties = "TIES",
    Time = "TIME", Timestamp = "TIMESTAMP", Timestampadd = "TIMESTAMPADD",
    Timestampdiff = "TIMESTAMPDIFF", Tinyblob = "TINYBLOB", Tinyint = "TINYINT",
    Tinytext = "TINYTEXT", To = "TO", Trailing = "TRAILING", Transaction = "TRANSACTION",
    Trim = "TRIM", True = "TRUE", Truncate = "TRUNCATE", Unbounded = "UNBOUNDED",
    Uncommitted = "UNCOMMITTED", Unconditional = "UNCONDITIONAL", Undefined = "UNDEFINED",
    Unicode = "UNICODE", Union = "UNION", Unique = "UNIQUE", Unknown = "UNKNOWN",
    Unlock = "UNLOCK", Unpivot = "UNPIVOT", Unsigned = "UNSIGNED", Update = "UPDATE",
    Urowid = "UROWID", Use = "USE", User = "USER", Using = "USING", Uuid = "UUID",
    Validate = "VALIDATE", Value = "VALUE", Values = "VALUES", Varbinary = "VARBINARY",
    Varchar = "VARCHAR", Verbose = "VERBOSE", Varchar2 = "VARCHAR2", Variables = "VARIABLES", Varying = "VARYING",
    View = "VIEW", Virtual = "VIRTUAL", Visible = "VISIBLE", Wait = "WAIT", Week = "WEEK",
    WeightString = "WEIGHT_STRING", When = "WHEN", Where = "WHERE", Window = "WINDOW",
    With = "WITH", Within = "WITHIN", Without = "WITHOUT", Work = "WORK", Wrapper = "WRAPPER",
    Write = "WRITE", Xmltable = "XMLTABLE", Xor = "XOR", Year = "YEAR", Zerofill = "ZEROFILL",
    Zone = "ZONE",
}

const SLOTS: usize = 1024;
const LONGEST: usize = 17;

const fn hash(mut state: u32, byte: u8) -> u32 {
    state ^= byte.to_ascii_uppercase() as u32;
    state.wrapping_mul(0x0100_0193)
}

/// Open addressing over the word list, built at compile time.
static TABLE: [u16; SLOTS] = {
    let mut table = [0u16; SLOTS];
    let mut index = 0;
    while index < WORDS.len() {
        let word = WORDS[index].0.as_bytes();
        assert!(word.len() <= LONGEST);
        let mut state = 0x811c_9dc5u32;
        let mut at = 0;
        while at < word.len() {
            state = hash(state, word[at]);
            at += 1;
        }
        let mut slot = state as usize % SLOTS;
        while table[slot] != 0 {
            slot = (slot + 1) % SLOTS;
        }
        table[slot] = index as u16 + 1;
        index += 1;
    }
    table
};

impl Kw {
    /// The keyword `word` spells in any letter case.
    pub fn of(word: &str) -> Kw {
        if word.len() > LONGEST {
            return Kw::None;
        }
        let state = word.bytes().fold(0x811c_9dc5, hash);
        let mut slot = state as usize % SLOTS;
        loop {
            match TABLE[slot] {
                0 => return Kw::None,
                index => {
                    let (text, keyword) = WORDS[index as usize - 1];
                    if text.eq_ignore_ascii_case(word) {
                        return keyword;
                    }
                }
            }
            slot = (slot + 1) % SLOTS;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_word_is_found_in_any_case_and_nothing_else_is() {
        for (text, keyword) in WORDS {
            assert_eq!(Kw::of(text), *keyword);
            assert_eq!(Kw::of(&text.to_ascii_lowercase()), *keyword);
            assert_eq!(keyword.text(), *text);
            assert_eq!(Kw::of(&format!("{text}_")), Kw::None);
        }
        for other in ["", "x", "selec", "sélect", "a_very_long_word_indeed"] {
            assert_eq!(Kw::of(other), Kw::None);
        }
    }
}

use boltffi::data;
use trixdb::{
    BindKind, BoundParam, ColumnMeta, DataType, Decimal, Description, Dialect, Domain,
    InsertedKeys, KeyColumns, MutationResult, ParameterMeta, Row, SessionConfig, StatementKind,
    TxnState, Value,
};

use crate::error::TrixError;

#[data]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SqlDialect {
    Oracle,
    MySql,
}

impl From<SqlDialect> for Dialect {
    fn from(value: SqlDialect) -> Self {
        match value {
            SqlDialect::Oracle => Dialect::Oracle,
            SqlDialect::MySql => Dialect::MySql,
        }
    }
}

impl From<Dialect> for SqlDialect {
    fn from(value: Dialect) -> Self {
        match value {
            Dialect::Oracle => SqlDialect::Oracle,
            Dialect::MySql => SqlDialect::MySql,
        }
    }
}

/// How a database file is opened.
#[data]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenOptions {
    pub immediate_durability: bool,
    /// Bytes of the file's pages kept in memory, or the engine's default.
    pub page_cache_bytes: Option<u64>,
}

#[data]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionOptions {
    pub dialect: SqlDialect,
    pub schema: Option<String>,
    pub user: Option<String>,
    pub autocommit: Option<bool>,
    pub read_only: bool,
    pub empty_string_as_null: Option<bool>,
    pub operator_budget_bytes: Option<u64>,
    /// Hide TrixDB's extensions to the vendor language.
    pub strict_vendor: bool,
}

impl SessionOptions {
    pub fn to_session_config(&self) -> SessionConfig {
        let mut config = match self.dialect {
            SqlDialect::Oracle => SessionConfig::oracle(),
            SqlDialect::MySql => SessionConfig::mysql(),
        };
        if let Some(ref schema) = self.schema {
            config.schema = schema.clone();
            config.schema_selected = true;
        }
        if let Some(ref user) = self.user {
            config.user = user.clone();
        }
        if let Some(autocommit) = self.autocommit {
            config.autocommit = autocommit;
        }
        config.read_only = self.read_only;
        config.strict_vendor = self.strict_vendor;
        if let Some(empty_as_null) = self.empty_string_as_null {
            config.empty_string_as_null = empty_as_null;
        }
        if let Some(budget) = self.operator_budget_bytes {
            config.operator_budget_bytes = budget;
        }
        config
    }
}

#[data]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SqlTypeTag {
    Decimal,
    Int64,
    Float64,
    Varchar,
    Timestamp,
    Bytes,
    Bool,
    Date,
    DateOnly,
    TimestampTz,
    Time,
    IntervalYm,
    IntervalDs,
    Json,
    Uuid,
    Unsigned,
    Enum,
    TimestampLtz,
    Blob,
}

impl SqlTypeTag {
    pub fn from_data_type(dt: &DataType) -> Self {
        match dt {
            DataType::Decimal { .. } | DataType::BinaryDecimal { .. } => Self::Decimal,
            DataType::Int64 | DataType::Year => Self::Int64,
            DataType::Float64 | DataType::Float32 => Self::Float64,
            DataType::Varchar { .. }
            | DataType::Collated { .. }
            | DataType::Set { .. }
            | DataType::Text(_)
            | DataType::RowId { .. } => Self::Varchar,
            DataType::Timestamp { .. } => Self::Timestamp,
            DataType::Bytes
            | DataType::Geometry { .. }
            | DataType::Raw { .. }
            | DataType::LongRaw => Self::Bytes,
            DataType::Bool => Self::Bool,
            DataType::Date => Self::Date,
            DataType::DateOnly => Self::DateOnly,
            DataType::TimestampTz { .. } => Self::TimestampTz,
            DataType::Time { .. } => Self::Time,
            DataType::IntervalYm { .. } => Self::IntervalYm,
            DataType::IntervalDs { .. } => Self::IntervalDs,
            DataType::Json => Self::Json,
            DataType::Uuid => Self::Uuid,
            DataType::Unsigned { .. } | DataType::Bit { .. } => Self::Unsigned,
            DataType::Enum { .. } => Self::Enum,
            DataType::TimestampLtz { .. } => Self::TimestampLtz,
            DataType::Blob => Self::Blob,
        }
    }

    pub fn to_default_data_type(self) -> DataType {
        match self {
            Self::Decimal => DataType::Decimal {
                precision: None,
                scale: None,
            },
            Self::Int64 => DataType::Int64,
            Self::Float64 => DataType::Float64,
            Self::Varchar => DataType::Varchar { max_len: None },
            Self::Timestamp => DataType::Timestamp { precision: 6 },
            Self::Bytes => DataType::Bytes,
            Self::Bool => DataType::Bool,
            Self::Date => DataType::Date,
            Self::DateOnly => DataType::DateOnly,
            Self::TimestampTz => DataType::TimestampTz { precision: 6 },
            Self::Time => DataType::Time { precision: 6 },
            Self::IntervalYm => DataType::IntervalYm { precision: 2 },
            Self::IntervalDs => DataType::IntervalDs {
                day_precision: 2,
                fraction_precision: 6,
            },
            Self::Json => DataType::Json,
            Self::Uuid => DataType::Uuid,
            Self::Unsigned => DataType::Unsigned { bits: 64 },
            Self::Enum => DataType::Enum {
                members: Vec::new(),
            },
            Self::TimestampLtz => DataType::TimestampLtz { precision: 6 },
            Self::Blob => DataType::Blob,
        }
    }
}

#[data]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnDescriptor {
    pub name: String,
    pub type_tag: SqlTypeTag,
    pub nullable: bool,
    pub precision: Option<u32>,
    pub scale: Option<i32>,
    pub max_len: Option<u32>,
    pub unsigned_bits: Option<u8>,
    pub enum_members: Vec<String>,
}

impl From<&ColumnMeta> for ColumnDescriptor {
    fn from(meta: &ColumnMeta) -> Self {
        let type_tag = SqlTypeTag::from_data_type(&meta.data_type);
        let (precision, scale, max_len, unsigned_bits, enum_members) = match &meta.data_type {
            DataType::Decimal { precision, scale } => (
                precision.map(u32::from),
                scale.map(i32::from),
                None,
                None,
                Vec::new(),
            ),
            DataType::Varchar { max_len } => (None, None, *max_len, None, Vec::new()),
            DataType::Timestamp { precision }
            | DataType::TimestampTz { precision }
            | DataType::TimestampLtz { precision }
            | DataType::Time { precision }
            | DataType::IntervalYm { precision } => {
                (Some(u32::from(*precision)), None, None, None, Vec::new())
            }
            DataType::IntervalDs {
                day_precision,
                fraction_precision,
            } => (
                Some(u32::from(*day_precision)),
                Some(i32::from(*fraction_precision)),
                None,
                None,
                Vec::new(),
            ),
            DataType::Unsigned { bits } => (None, None, None, Some(*bits), Vec::new()),
            DataType::Enum { members } => (None, None, None, None, members.clone()),
            _ => (None, None, None, None, Vec::new()),
        };
        Self {
            name: meta.name.clone(),
            type_tag,
            nullable: meta.nullable,
            precision,
            scale,
            max_len,
            unsigned_bits,
            enum_members,
        }
    }
}

#[data]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindKindTag {
    Positional,
    Numbered,
    Named,
}

#[data]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParamMeta {
    pub position: u32,
    pub type_tag: Option<SqlTypeTag>,
    pub kind: BindKindTag,
    pub numbered_position: Option<u32>,
    pub name: Option<String>,
    pub quoted: bool,
    pub occurrences: u32,
}

impl From<&ParameterMeta> for ParamMeta {
    fn from(meta: &ParameterMeta) -> Self {
        let (kind, numbered_position, name, quoted) = match &meta.kind {
            BindKind::Positional => (BindKindTag::Positional, None, None, false),
            BindKind::Numbered { position } => {
                (BindKindTag::Numbered, Some(*position), None, false)
            }
            BindKind::Named { name, quoted } => {
                (BindKindTag::Named, None, Some(name.clone()), *quoted)
            }
        };
        Self {
            position: meta.position as u32,
            type_tag: meta.data_type.as_ref().map(SqlTypeTag::from_data_type),
            kind,
            numbered_position,
            name,
            quoted,
            occurrences: meta.occurrences as u32,
        }
    }
}

#[data]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatementKindTag {
    Query,
    Mutation,
    MutationReturning,
    Command,
}

impl From<StatementKind> for StatementKindTag {
    fn from(kind: StatementKind) -> Self {
        match kind {
            StatementKind::Query => Self::Query,
            StatementKind::Mutation => Self::Mutation,
            StatementKind::MutationReturning => Self::MutationReturning,
            StatementKind::Command => Self::Command,
        }
    }
}

#[data]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatementDescription {
    pub kind: StatementKindTag,
    pub parameters: Vec<ParamMeta>,
    pub columns: Vec<ColumnDescriptor>,
}

impl From<&Description> for StatementDescription {
    fn from(desc: &Description) -> Self {
        Self {
            kind: StatementKindTag::from(desc.kind),
            parameters: desc.parameters.iter().map(ParamMeta::from).collect(),
            columns: desc
                .columns
                .iter()
                .map(|col| ColumnDescriptor::from(&col.meta))
                .collect(),
        }
    }
}

#[data]
#[derive(Debug, Clone, PartialEq)]
pub enum FfiValue {
    Uuid {
        value: Vec<u8>,
    },
    Lob {
        id: u64,
        length: u64,
        text: bool,
    },
    Null,
    Bool {
        value: bool,
    },
    Int64 {
        value: i64,
    },
    Float64 {
        value: f64,
    },
    Decimal {
        text: String,
    },
    Varchar {
        value: String,
    },
    Timestamp {
        micros: i64,
    },
    Bytes {
        value: Vec<u8>,
    },
    TimestampTz {
        utc_micros: i64,
        offset_minutes: i16,
    },
    Time {
        micros: i64,
    },
    IntervalYm {
        months: i32,
    },
    IntervalDs {
        micros: i64,
    },
}

impl From<Value> for FfiValue {
    fn from(value: Value) -> Self {
        match value {
            Value::Uuid(v) => Self::Uuid { value: v.to_vec() },
            Value::Null => Self::Null,
            Value::Bool(v) => Self::Bool { value: v },
            Value::Int64(v) => Self::Int64 { value: v },
            Value::Float64(v) => Self::Float64 { value: v },
            Value::Decimal(d) => Self::Decimal {
                text: d.to_string(),
            },
            Value::Varchar(v) => Self::Varchar { value: v },
            Value::Timestamp(micros) => Self::Timestamp { micros },
            Value::Bytes(v) => Self::Bytes { value: v },
            Value::TimestampTz {
                utc_micros,
                offset_minutes,
            } => Self::TimestampTz {
                utc_micros,
                offset_minutes,
            },
            Value::Time(micros) => Self::Time { micros },
            Value::IntervalYm(months) => Self::IntervalYm { months },
            Value::IntervalDs(micros) => Self::IntervalDs { micros },
        }
    }
}

impl FfiValue {
    pub fn into_engine_value(self) -> Result<Value, TrixError> {
        Ok(match self {
            Self::Uuid { value } => Value::Uuid(
                value
                    .try_into()
                    .map_err(|_| TrixError::invalid_argument("expected 16 UUID bytes"))?,
            ),
            Self::Lob { .. } => {
                return Err(TrixError::invalid_argument("LOB handles are read-only"));
            }
            Self::Null => Value::Null,
            Self::Bool { value } => Value::Bool(value),
            Self::Int64 { value } => Value::Int64(value),
            Self::Float64 { value } => Value::Float64(value),
            Self::Decimal { text } => {
                let parsed: Decimal = text.parse().map_err(|e| {
                    TrixError::invalid_argument(format!("invalid decimal `{text}`: {e}"))
                })?;
                Value::Decimal(parsed)
            }
            Self::Varchar { value } => Value::Varchar(value),
            Self::Timestamp { micros } => Value::Timestamp(micros),
            Self::Bytes { value } => Value::Bytes(value),
            Self::TimestampTz {
                utc_micros,
                offset_minutes,
            } => Value::TimestampTz {
                utc_micros,
                offset_minutes,
            },
            Self::Time { micros } => Value::Time(micros),
            Self::IntervalYm { months } => Value::IntervalYm(months),
            Self::IntervalDs { micros } => Value::IntervalDs(micros),
        })
    }
}

#[data]
#[derive(Debug, Clone, PartialEq)]
pub struct FfiParam {
    pub value: FfiValue,
    pub null_type: Option<SqlTypeTag>,
}

impl FfiParam {
    pub fn into_bound_param(self, dialect: Dialect) -> Result<BoundParam, TrixError> {
        match self.value {
            FfiValue::Null => {
                if let Some(tag) = self.null_type {
                    let dt = tag.to_default_data_type();
                    let domain = Domain::from_data_type(&dt).map_err(|e| {
                        TrixError::from_db_error(
                            e,
                            dialect,
                            None,
                            crate::error::ErrorPhase::Execute,
                        )
                    })?;
                    Ok(BoundParam::null(domain).with_data_type(dt))
                } else {
                    Ok(BoundParam::value(Value::Null))
                }
            }
            other => {
                let val = other.into_engine_value()?;
                let mut bound = BoundParam::value(val);
                if let Some(tag) = self.null_type {
                    bound = bound.with_data_type(tag.to_default_data_type());
                }
                Ok(bound)
            }
        }
    }
}

#[data]
#[derive(Debug, Clone, PartialEq)]
pub struct ParamRow {
    pub params: Vec<FfiParam>,
}

#[data]
#[derive(Debug, Clone, PartialEq)]
pub struct FfiRow {
    pub values: Vec<FfiValue>,
}

impl From<Row> for FfiRow {
    fn from(row: Row) -> Self {
        Self {
            values: row.values.into_iter().map(FfiValue::from).collect(),
        }
    }
}

#[data]
#[derive(Debug, Clone, PartialEq)]
pub struct RowBatch {
    pub rows: Vec<FfiRow>,
    pub bytes: u64,
    pub eof: bool,
}

#[data]
#[derive(Debug, Clone, PartialEq)]
pub struct MutationOutcome {
    pub affected: u64,
    pub matched: Option<u64>,
    pub changed: Option<u64>,
    pub keys: KeyRows,
}

impl MutationOutcome {
    pub fn new(mutation: &MutationResult, keys: InsertedKeys) -> Self {
        Self {
            affected: mutation.affected,
            matched: mutation.matched,
            changed: mutation.changed,
            keys: KeyRows::from(keys),
        }
    }
}

/// Which columns of the rows a statement inserts the caller wants back.
#[data]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyRequest {
    None,
    /// The identity or `AUTO_INCREMENT` column.
    Identity,
    Named {
        columns: Vec<String>,
    },
    /// Positions in the table, from one.
    Positions {
        columns: Vec<u32>,
    },
}

impl KeyRequest {
    pub(crate) fn into_columns(self) -> Option<KeyColumns> {
        match self {
            Self::None => None,
            Self::Identity => Some(KeyColumns::Identity),
            Self::Named { columns } => Some(KeyColumns::Named(columns)),
            Self::Positions { columns } => Some(KeyColumns::Positions(columns)),
        }
    }
}

/// The requested columns of every inserted row, as stored. Without columns
/// nothing was requested, inserted, or the table has no identity column.
#[data]
#[derive(Debug, Clone, PartialEq)]
pub struct KeyRows {
    pub columns: Vec<ColumnDescriptor>,
    pub rows: Vec<FfiRow>,
}

impl From<InsertedKeys> for KeyRows {
    fn from(keys: InsertedKeys) -> Self {
        Self {
            columns: keys.columns.iter().map(ColumnDescriptor::from).collect(),
            rows: keys
                .rows
                .into_iter()
                .map(|values| FfiRow {
                    values: values.into_iter().map(FfiValue::from).collect(),
                })
                .collect(),
        }
    }
}

#[data]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutcomeKind {
    Rows,
    Mutation,
    Command,
}

#[data]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxnStateKind {
    Idle,
    Active,
    Committing,
    InDoubt,
    Invalidated,
}

impl From<&TxnState> for TxnStateKind {
    fn from(state: &TxnState) -> Self {
        match state {
            TxnState::Idle => Self::Idle,
            TxnState::Active { .. } => Self::Active,
            TxnState::Committing { .. } => Self::Committing,
            TxnState::InDoubt { .. } => Self::InDoubt,
            TxnState::Invalidated { .. } => Self::Invalidated,
        }
    }
}

#[data]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionStateSnapshot {
    pub dialect: SqlDialect,
    pub user: String,
    pub schema: String,
    /// Whether the client chose `schema`; MySQL has no catalog otherwise.
    pub schema_selected: bool,
    pub autocommit: bool,
    pub in_transaction: bool,
    pub txn_state: TxnStateKind,
    pub warning_count: u32,
    pub last_insert_id: u64,
    pub row_count: i64,
}

#[data]
#[derive(Debug, Clone, PartialEq)]
pub struct BatchOutcome {
    pub affected: u64,
    pub keys: KeyRows,
    /// Genuine affected-row count for each submitted command, in input order.
    pub counts: Vec<u64>,
}

#[data]
#[derive(Debug, Clone, PartialEq)]
pub struct ExecutionSummary {
    pub kind: OutcomeKind,
    pub mutation: Option<MutationOutcome>,
    // The session after the statement. These stay fields of this record: the
    // generator copies a nested record of plain numbers with its padding, which
    // the reader on the other side does not expect.
    pub in_transaction: bool,
    pub autocommit: bool,
    pub warning_count: u32,
}

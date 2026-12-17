//! What `information_schema` and `SHOW` say about routines, triggers and
//! events. Every value is read from the stored definition or its attributes.

use std::sync::Arc;

use trixdb_catalog::{
    BoundRequest, CatalogState, EventTimes, ProgramUnitDef, ProgramUnitKind, RelationCursor,
    RelationHost, RelationRequest, VirtualRelation,
};
use trixdb_compiler_port::{TriggerEvent, TriggerTiming};
use trixdb_core::{ColumnMeta, DataType, DbError, Dialect, Row, Value};

use super::program::{Local, Mode};
use super::{Definition, Header};

const DATABASE_COLLATION: &str = "utf8mb4_0900_ai_ci";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Units {
    Routines,
    Parameters,
    Triggers,
    Events,
}

impl Units {
    pub fn named(name: &str) -> Option<Self> {
        Some(match name {
            "ROUTINES" => Self::Routines,
            "PARAMETERS" => Self::Parameters,
            "TRIGGERS" => Self::Triggers,
            "EVENTS" => Self::Events,
            _ => return None,
        })
    }

    /// Column names with their type: `i` integer, `t` time; the rest is text. A
    /// `!` marks a column that is never NULL.
    fn layout(self) -> &'static str {
        match self {
            Self::Routines => {
                "SPECIFIC_NAME! ROUTINE_CATALOG! ROUTINE_SCHEMA! ROUTINE_NAME! ROUTINE_TYPE! \
                 DATA_TYPE CHARACTER_MAXIMUM_LENGTH:i CHARACTER_OCTET_LENGTH:i \
                 NUMERIC_PRECISION:i NUMERIC_SCALE:i DATETIME_PRECISION:i CHARACTER_SET_NAME \
                 COLLATION_NAME DTD_IDENTIFIER ROUTINE_BODY! ROUTINE_DEFINITION EXTERNAL_NAME \
                 EXTERNAL_LANGUAGE! PARAMETER_STYLE! IS_DETERMINISTIC! SQL_DATA_ACCESS! SQL_PATH \
                 SECURITY_TYPE! CREATED:t! LAST_ALTERED:t! SQL_MODE! ROUTINE_COMMENT! DEFINER! \
                 CHARACTER_SET_CLIENT! COLLATION_CONNECTION! DATABASE_COLLATION!"
            }
            Self::Parameters => {
                "SPECIFIC_CATALOG! SPECIFIC_SCHEMA! SPECIFIC_NAME! ORDINAL_POSITION:i! \
                 PARAMETER_MODE PARAMETER_NAME DATA_TYPE CHARACTER_MAXIMUM_LENGTH:i \
                 CHARACTER_OCTET_LENGTH:i NUMERIC_PRECISION:i NUMERIC_SCALE:i \
                 DATETIME_PRECISION:i CHARACTER_SET_NAME COLLATION_NAME DTD_IDENTIFIER! \
                 ROUTINE_TYPE!"
            }
            Self::Triggers => {
                "TRIGGER_CATALOG! TRIGGER_SCHEMA! TRIGGER_NAME! EVENT_MANIPULATION! \
                 EVENT_OBJECT_CATALOG! EVENT_OBJECT_SCHEMA! EVENT_OBJECT_TABLE! ACTION_ORDER:i! \
                 ACTION_CONDITION ACTION_STATEMENT! ACTION_ORIENTATION! ACTION_TIMING! \
                 ACTION_REFERENCE_OLD_TABLE ACTION_REFERENCE_NEW_TABLE ACTION_REFERENCE_OLD_ROW! \
                 ACTION_REFERENCE_NEW_ROW! CREATED:t! SQL_MODE! DEFINER! CHARACTER_SET_CLIENT! \
                 COLLATION_CONNECTION! DATABASE_COLLATION!"
            }
            Self::Events => {
                "EVENT_CATALOG! EVENT_SCHEMA! EVENT_NAME! DEFINER! TIME_ZONE! EVENT_BODY! \
                 EVENT_DEFINITION! EVENT_TYPE! EXECUTE_AT:t INTERVAL_VALUE INTERVAL_FIELD \
                 SQL_MODE! STARTS:t ENDS:t STATUS! ON_COMPLETION! CREATED:t! LAST_ALTERED:t! \
                 LAST_EXECUTED:t EVENT_COMMENT! ORIGINATOR:i! CHARACTER_SET_CLIENT! \
                 COLLATION_CONNECTION! DATABASE_COLLATION!"
            }
        }
    }

    fn kinds(self) -> &'static [ProgramUnitKind] {
        match self {
            Self::Routines | Self::Parameters => {
                &[ProgramUnitKind::Function, ProgramUnitKind::Procedure]
            }
            Self::Triggers => &[ProgramUnitKind::Trigger],
            Self::Events => &[ProgramUnitKind::Event],
        }
    }
}

fn v(text: impl Into<String>) -> Value {
    Value::Varchar(text.into())
}

/// The settings a definition was written under, as its last columns show them.
pub struct Written {
    pub sql_mode: String,
    pub charset: String,
    pub collation: String,
}

impl Written {
    pub fn of(unit: &ProgramUnitDef) -> Self {
        let settings = &unit.creation.settings;
        let (charset, collation) = settings
            .client_encoding
            .clone()
            .unwrap_or_else(|| ("utf8mb4".into(), DATABASE_COLLATION.into()));
        Self {
            sql_mode: settings
                .sql_mode
                .clone()
                .unwrap_or_else(|| trixdb_compiler_port::policy::MYSQL_SQL_MODE.into()),
            charset,
            collation,
        }
    }

    pub fn encoding(&self) -> [Value; 3] {
        [v(&self.charset), v(&self.collation), v(DATABASE_COLLATION)]
    }
}

/// `DATA_TYPE` to `DTD_IDENTIFIER` of a parameter or result.
pub(crate) fn type_columns(local: &Local) -> [Value; 9] {
    let declared = local.declared.as_str();
    let name = declared.split(['(', ' ']).next().unwrap_or(declared);
    let arguments: Vec<i64> = declared
        .split_once('(')
        .and_then(|(_, rest)| rest.split_once(')'))
        .map(|(list, _)| {
            list.split(',')
                .filter_map(|part| part.trim().parse().ok())
                .collect()
        })
        .unwrap_or_default();
    let int = |value: i64| Value::Int64(value);
    let text = super::is_character(declared);
    let length = match name {
        "char" | "varchar" | "binary" | "varbinary" => arguments.first().copied(),
        "tinytext" | "tinyblob" => Some(255),
        "text" | "blob" => Some(65_535),
        "mediumtext" | "mediumblob" => Some(16_777_215),
        "longtext" | "longblob" => Some(4_294_967_295),
        _ => None,
    };
    let octets = length.map(|length| match name {
        "char" | "varchar" => length * 4,
        _ => length,
    });
    let (precision, scale) = match name {
        "tinyint" => (Some(3), Some(0)),
        "smallint" => (Some(5), Some(0)),
        "mediumint" => (Some(7), Some(0)),
        "int" => (Some(10), Some(0)),
        "bigint" if declared.contains("unsigned") => (Some(20), Some(0)),
        "bigint" => (Some(19), Some(0)),
        "decimal" => (arguments.first().copied(), arguments.get(1).copied()),
        "float" => (Some(12), None),
        "double" => (Some(22), None),
        _ => (None, None),
    };
    let temporal = matches!(name, "datetime" | "timestamp" | "time")
        .then(|| arguments.first().copied().unwrap_or(0));
    let or_null = |value: Option<i64>| value.map_or(Value::Null, int);
    [
        v(name),
        or_null(length),
        or_null(octets),
        or_null(precision),
        or_null(scale),
        or_null(temporal),
        if text { v("utf8mb4") } else { Value::Null },
        if text {
            v(DATABASE_COLLATION)
        } else {
            Value::Null
        },
        v(declared),
    ]
}

/// The definition of a MySQL unit; `None` for one written in another language.
pub fn definition_of(unit: &ProgramUnitDef) -> Option<Definition> {
    (unit.creation.dialect == Dialect::MySql)
        .then(|| super::definition(&unit.source).ok().flatten())
        .flatten()
}

pub struct UnitRelation(pub Units);

impl UnitRelation {
    fn rows(
        &self,
        unit: &ProgramUnitDef,
        time: &dyn Fn(i64, bool) -> Value,
        table: &str,
        rows: &mut Vec<Vec<Value>>,
    ) {
        let Some(definition) = definition_of(unit) else {
            return;
        };
        let written = Written::of(unit);
        let schema = v(unit.schema.to_lowercase());
        let name = v(definition.own_name());
        let definer = v(definition
            .definer
            .as_ref()
            .map_or_else(String::new, ToString::to_string));
        let at = |at: i64| time(at, true);
        let attributes = &unit.attributes;
        let mut row = match (&definition.header, self.0) {
            (
                Header::Routine {
                    returns,
                    characteristics,
                    ..
                },
                Units::Routines,
            ) => {
                let mut row = vec![
                    name.clone(),
                    v("def"),
                    schema,
                    name,
                    v(unit.kind.object_type()),
                ];
                match returns {
                    Some(returns) => row.extend(type_columns(returns)),
                    None => {
                        row.push(v(""));
                        row.extend(vec![Value::Null; 8]);
                    }
                }
                row.extend([
                    v("SQL"),
                    v(&definition.body),
                    Value::Null,
                    v("SQL"),
                    v("SQL"),
                    v(if characteristics.deterministic {
                        "YES"
                    } else {
                        "NO"
                    }),
                    v(characteristics.access.unwrap_or("CONTAINS SQL")),
                    Value::Null,
                    v(if characteristics.invoker {
                        "INVOKER"
                    } else {
                        "DEFINER"
                    }),
                    at(attributes.created),
                    at(attributes.altered),
                    v(&written.sql_mode),
                    v(&characteristics.comment),
                    definer,
                ]);
                row
            }
            (
                Header::Routine {
                    parameters,
                    returns,
                    ..
                },
                Units::Parameters,
            ) => {
                let mut add = |position: i64, mode: Value, parameter: Value, local: &Local| {
                    let mut row = vec![
                        v("def"),
                        schema.clone(),
                        name.clone(),
                        Value::Int64(position),
                        mode,
                        parameter,
                    ];
                    row.extend(type_columns(local));
                    row.push(v(unit.kind.object_type()));
                    rows.push(row);
                };
                if let Some(returns) = returns {
                    add(0, Value::Null, Value::Null, returns);
                }
                for (at, (mode, local)) in super::parameters(parameters)
                    .unwrap_or_default()
                    .iter()
                    .enumerate()
                {
                    let mode = match mode {
                        Mode::In => "IN",
                        Mode::Out => "OUT",
                        Mode::InOut => "INOUT",
                    };
                    add(
                        i64::try_from(at + 1).unwrap_or(i64::MAX),
                        v(mode),
                        v(&local.spelling),
                        local,
                    );
                }
                return;
            }
            (Header::Trigger { timing, event, .. }, Units::Triggers) => vec![
                v("def"),
                schema.clone(),
                name,
                v(TriggerEvent::as_str(*event)),
                v("def"),
                schema,
                v(table),
                Value::Int64(i64::from(attributes.action_order)),
                Value::Null,
                v(&definition.body),
                v("ROW"),
                v(if *timing == TriggerTiming::Before {
                    "BEFORE"
                } else {
                    "AFTER"
                }),
                Value::Null,
                Value::Null,
                v("OLD"),
                v("NEW"),
                time(attributes.created, false),
                v(&written.sql_mode),
                definer,
            ],
            (Header::Event(_), Units::Events) => {
                let Some(event) = attributes.event.as_deref() else {
                    return;
                };
                let optional = |moment: Option<i64>| moment.map_or(Value::Null, at);
                let (kind, execute, count, field, starts, ends) = match &event.times {
                    EventTimes::At(moment) => (
                        "ONE TIME",
                        at(*moment),
                        Value::Null,
                        Value::Null,
                        Value::Null,
                        Value::Null,
                    ),
                    EventTimes::Every {
                        count,
                        field,
                        starts,
                        ends,
                    } => (
                        "RECURRING",
                        Value::Null,
                        v(count),
                        v(field.name()),
                        optional(*starts),
                        optional(*ends),
                    ),
                };
                vec![
                    v("def"),
                    schema,
                    name,
                    definer,
                    v(&event.time_zone),
                    v("SQL"),
                    v(&definition.body),
                    v(kind),
                    execute,
                    count,
                    field,
                    v(&written.sql_mode),
                    starts,
                    ends,
                    v(&event.status),
                    v(if event.preserve {
                        "PRESERVE"
                    } else {
                        "NOT PRESERVE"
                    }),
                    at(attributes.created),
                    at(attributes.altered),
                    optional(event.last_executed),
                    v(&event.comment),
                    Value::Int64(1),
                ]
            }
            _ => return,
        };
        row.extend(written.encoding());
        rows.push(row);
    }
}

struct Rows {
    rows: std::vec::IntoIter<Vec<Value>>,
}

impl RelationCursor for Rows {
    fn next_row(&mut self, _catalog: &CatalogState) -> Option<Row> {
        self.rows.next().map(Row::new)
    }
}

impl VirtualRelation for UnitRelation {
    fn columns(&self) -> Vec<ColumnMeta> {
        self.0
            .layout()
            .split_whitespace()
            .map(|column| {
                let nullable = !column.ends_with('!');
                let column = column.trim_end_matches('!');
                let (name, data_type) = match column.split_once(':') {
                    Some((name, "i")) => (name, DataType::Int64),
                    Some((name, _)) => (name, DataType::timestamp()),
                    None => (column, DataType::Varchar { max_len: None }),
                };
                ColumnMeta::new(name, data_type, nullable)
            })
            .collect()
    }

    fn open(
        &self,
        catalog: &CatalogState,
        host: &dyn RelationHost,
        request: RelationRequest,
    ) -> Result<Box<dyn RelationCursor>, DbError> {
        let request: BoundRequest = request.bind(&self.columns());
        let mut rows = Vec::new();
        if !request.explain_only() {
            let offset = i64::from(host.time_zone_minutes()) * 60_000_000;
            let time = |at: i64, seconds: bool| {
                let local = at + offset;
                let step = if seconds { 1_000_000 } else { 10_000 };
                Value::Timestamp(local - local.rem_euclid(step))
            };
            let mut units: Vec<&Arc<ProgramUnitDef>> = catalog
                .program_units()
                .filter(|unit| self.0.kinds().contains(&unit.kind))
                .filter(|unit| {
                    unit.schema == host.user()
                        || host.subject().is_none_or(|subject| subject.is_dba)
                })
                .collect();
            // Triggers are listed by table, event and timing in firing order.
            units.sort_by_key(|unit| {
                (
                    unit.schema.clone(),
                    unit.attributes.table.clone(),
                    unit.attributes.action_order,
                    unit.name.clone(),
                )
            });
            for unit in units {
                let table = unit
                    .attributes
                    .table
                    .as_ref()
                    .and_then(|(schema, table)| catalog.table(schema, table))
                    .map_or_else(String::new, |table| table.display_spelling().to_string());
                self.rows(unit, &time, &table, &mut rows);
            }
        }
        Ok(Box::new(Rows {
            rows: rows.into_iter(),
        }))
    }
}

//! MySQL system variables: which exist, in which scopes, what they accept and
//! what reads them. Every accepted setting has a typed owner here or in the
//! session; a setting TrixDB does not act on although it would change what a
//! statement does is refused, and one that only tunes MySQL is recorded.

mod table;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use trixdb_compiler_port::VariableScope;
use trixdb_core::{CharsetId, CollationId, DbError, IsolationLevel, SqlModes, Value};
use trixdb_ir::mysql::{BlockMode, Condition, Diagnostics, Level, Settings, Zone};

pub use table::TABLE;

type Result<T> = std::result::Result<T, DbError>;

/// Where a variable exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Global,
    Session,
    Both,
}

/// What `SET` may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    ReadOnly,
    /// The session value follows the global one it started with.
    GlobalOnly,
    Dynamic,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Bool,
    Int { min: i128, max: i128 },
    Double { min: f64, max: f64 },
    Enum(&'static [&'static str]),
    Text,
}

#[derive(Debug)]
pub struct Variable {
    pub name: &'static str,
    pub scope: Scope,
    pub access: Access,
    pub kind: Kind,
    pub default: &'static str,
}

/// Variables that change the meaning or result of statements in MySQL and have
/// no effect here. Only the value they already have is accepted.
const WITHOUT_EFFECT: &[&str] = &[
    "character_set_database",
    "character_set_filesystem",
    "character_set_server",
    "collation_database",
    "collation_server",
    "completion_type",
    "default_collation_for_utf8mb4",
    "default_storage_engine",
    "default_table_encryption",
    "event_scheduler",
    "explicit_defaults_for_timestamp",
    "ft_boolean_syntax",
    "ft_query_expansion_limit",
    "init_connect",
    "innodb_ft_enable_stopword",
    "innodb_ft_server_stopword_table",
    "innodb_ft_user_stopword_table",
    "innodb_strict_mode",
    "insert_id",
    "lc_messages",
    "local_infile",
    "max_execution_time",
    "max_join_size",
    "max_sort_length",
    "offline_mode",
    "partial_revokes",
    "print_identified_with_as_hex",
    "profiling",
    "pseudo_thread_id",
    "rand_seed1",
    "rand_seed2",
    "read_only",
    "require_secure_transport",
    "resultset_metadata",
    "show_create_table_verbosity",
    "show_gipk_in_create_table_and_information_schema",
    "sql_auto_is_null",
    "sql_big_selects",
    "sql_generate_invisible_primary_key",
    "sql_log_bin",
    "sql_quote_show_create",
    "sql_require_primary_key",
    "super_read_only",
    "unique_checks",
    "updatable_views_with_limit",
    "windowing_use_high_precision",
];

pub fn find(name: &str) -> Option<&'static Variable> {
    let name = name.to_ascii_lowercase();
    TABLE
        .binary_search_by(|variable| variable.name.cmp(&name))
        .ok()
        .map(|at| &TABLE[at])
}

fn variable_fault(fault: trixdb_core::VariableFault) -> DbError {
    DbError::Variable(fault)
}

fn unknown(name: &str) -> DbError {
    DbError::UnknownSystemVariable(name.to_string())
}

/// The value as an error message quotes it.
fn shown(value: &Value) -> String {
    match value {
        Value::Null => "NULL".to_string(),
        other => trixdb_ir::value::value_to_display_string(other),
    }
}

fn warning(diagnostics: &Diagnostics, code: u16, message: String) {
    diagnostics.push(Condition::new(Level::Warning, code, message));
}

/// A whole number in any of the forms a literal takes.
fn whole(value: &Value) -> Option<i128> {
    match value {
        Value::Int64(value) => Some(i128::from(*value)),
        Value::Bool(flag) => Some(i128::from(*flag)),
        Value::Decimal(value) if value.fract().is_zero() => value.to_u64().map(i128::from),
        _ => None,
    }
}

impl Variable {
    fn default_value(&self) -> Value {
        match self.name {
            "version" => Value::Varchar(trixdb_compiler_port::policy::MYSQL_SERVER_VERSION.into()),
            _ => self.parse(self.default),
        }
    }

    /// The typed value of the text `SHOW VARIABLES` prints.
    fn parse(&self, text: &str) -> Value {
        match self.kind {
            Kind::Bool => Value::Int64(i64::from(text.eq_ignore_ascii_case("ON"))),
            Kind::Int { .. } => match text.parse::<i64>() {
                Ok(value) => Value::Int64(value),
                Err(_) => text
                    .parse::<u64>()
                    .map_or(Value::Null, |value| Value::Decimal(value.into())),
            },
            Kind::Double { .. } => {
                trixdb_core::numeric::parse_exact_decimal(text).map_or(Value::Null, Value::Decimal)
            }
            Kind::Enum(_) | Kind::Text => Value::Varchar(text.to_string()),
        }
    }

    /// The text `SHOW VARIABLES` prints for `value`.
    fn print(&self, value: &Value) -> String {
        match (self.kind, value) {
            (Kind::Bool, Value::Int64(flag)) => if *flag == 0 { "OFF" } else { "ON" }.to_string(),
            (_, Value::Null) => String::new(),
            (_, other) => shown(other),
        }
    }

    fn refused(&self, value: &Value) -> DbError {
        variable_fault(trixdb_core::VariableFault::WrongValue {
            name: self.name.to_string(),
            value: shown(value),
        })
    }

    fn wrong_type(&self) -> DbError {
        variable_fault(trixdb_core::VariableFault::WrongType {
            name: self.name.to_string(),
        })
    }

    fn truncated(&self, value: &Value, diagnostics: &Diagnostics) {
        warning(
            diagnostics,
            1292,
            format!(
                "Truncated incorrect {} value: '{}'",
                self.name,
                shown(value)
            ),
        );
    }

    /// The value `SET` stores for `value`, adjusted with a warning when it is
    /// out of range.
    fn accept(&self, value: &Value, diagnostics: &Diagnostics) -> Result<Value> {
        let fractional = matches!(value, Value::Float64(_))
            || matches!(value, Value::Decimal(value) if !value.fract().is_zero());
        match self.kind {
            Kind::Bool => match value {
                Value::Varchar(text) if text.eq_ignore_ascii_case("ON") => Ok(Value::Int64(1)),
                Value::Varchar(text) if text.eq_ignore_ascii_case("OFF") => Ok(Value::Int64(0)),
                _ if fractional => Err(self.wrong_type()),
                _ => match whole(value) {
                    Some(flag @ (0 | 1)) => Ok(Value::Int64(flag as i64)),
                    _ => Err(self.refused(value)),
                },
            },
            Kind::Int { min, max } => {
                let given = whole(value).ok_or_else(|| self.wrong_type())?;
                let kept = given.clamp(min, max);
                if kept != given {
                    self.truncated(value, diagnostics);
                }
                Ok(match i64::try_from(kept) {
                    Ok(value) => Value::Int64(value),
                    Err(_) => Value::Decimal((kept as u64).into()),
                })
            }
            Kind::Double { min, max } => {
                let given = match value {
                    Value::Int64(value) => *value as f64,
                    Value::Decimal(value) => value.to_f64(),
                    Value::Float64(value) => *value,
                    Value::Bool(value) => f64::from(u8::from(*value)),
                    _ => return Err(self.wrong_type()),
                };
                let kept = given.clamp(min, max);
                if kept != given {
                    self.truncated(value, diagnostics);
                }
                trixdb_core::numeric::parse_exact_decimal(&format!("{kept:.6}")).map(Value::Decimal)
            }
            Kind::Enum(names) => match value {
                Value::Varchar(text) => names
                    .iter()
                    .find(|name| name.eq_ignore_ascii_case(text))
                    .map(|name| Value::Varchar((*name).to_string()))
                    .ok_or_else(|| self.refused(value)),
                _ if fractional => Err(self.wrong_type()),
                _ => whole(value)
                    .and_then(|at| usize::try_from(at).ok())
                    .and_then(|at| names.get(at))
                    .map(|name| Value::Varchar((*name).to_string()))
                    .ok_or_else(|| self.refused(value)),
            },
            Kind::Text => match value {
                Value::Varchar(_) | Value::Null => Ok(value.clone()),
                _ => Err(self.wrong_type()),
            },
        }
    }
}

/// The values every later session starts with.
#[derive(Debug, Default)]
pub struct Globals(Mutex<BTreeMap<&'static str, Value>>);

impl Globals {
    fn lock(&self) -> MutexGuard<'_, BTreeMap<&'static str, Value>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn get(&self, variable: &Variable) -> Value {
        self.lock()
            .get(variable.name)
            .cloned()
            .unwrap_or_else(|| variable.default_value())
    }
}

/// The variables of one session. Values that binding or evaluation reads are
/// kept typed in [`Settings`].
#[derive(Debug, Clone)]
pub struct Variables {
    settings: Arc<Settings>,
    values: BTreeMap<&'static str, Value>,
    globals: Arc<Globals>,
    /// `SET timestamp`: the clock statements read, in microseconds.
    clock: Option<i64>,
}

impl PartialEq for Variables {
    fn eq(&self, other: &Self) -> bool {
        self.settings == other.settings && self.values == other.values && self.clock == other.clock
    }
}

impl Default for Variables {
    fn default() -> Self {
        Self::new(Arc::default()).0
    }
}

/// A change to a setting that another part of the session owns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Consequence {
    None,
    Autocommit(bool),
    Isolation(IsolationLevel),
    ReadOnly(bool),
    TimeZone(Zone),
    InsertId(u64),
}

impl Variables {
    /// The variables of a session that starts now, and what they change in it.
    pub fn new(globals: Arc<Globals>) -> (Self, Vec<Consequence>) {
        let mut started = Self {
            settings: Arc::default(),
            values: BTreeMap::new(),
            clock: None,
            globals: Arc::clone(&globals),
        };
        let quiet = Diagnostics::default();
        let consequences = globals
            .lock()
            .iter()
            .filter_map(|(name, value)| {
                let variable = find(name).filter(|variable| variable.scope == Scope::Both)?;
                // The value was accepted when it became global.
                started.store(variable, value, &quiet).ok()
            })
            .filter(|consequence| *consequence != Consequence::None)
            .collect();
        (started, consequences)
    }

    pub fn settings(&self) -> &Arc<Settings> {
        &self.settings
    }

    pub fn globals(&self) -> &Arc<Globals> {
        &self.globals
    }

    /// The fixed statement clock of `SET timestamp`.
    pub fn clock(&self) -> Option<i64> {
        self.clock
    }

    /// Read text under the language a definition was written in.
    pub fn set_language(&mut self, modes: SqlModes, collation: CollationId) {
        if self.settings.modes != modes || self.settings.connection_collation != collation {
            let settings = Arc::make_mut(&mut self.settings);
            settings.modes = modes;
            settings.connection_collation = collation;
        }
    }

    fn session_value(&self, variable: &Variable) -> Value {
        let text = |text: &str| Value::Varchar(text.to_string());
        let settings = &self.settings;
        match variable.name {
            "sql_mode" => Value::Varchar(settings.modes.to_string()),
            "character_set_client" => text(settings.client.name()),
            "character_set_connection" => text(settings.connection_collation.charset().name()),
            "collation_connection" => text(settings.connection_collation.name()),
            "character_set_results" => settings
                .results
                .map_or(Value::Null, |charset| text(charset.name())),
            "timestamp" => {
                let micros = self.clock.unwrap_or_else(trixdb_core::datetime::now_micros);
                trixdb_core::numeric::parse_exact_decimal(&format!(
                    "{}.{:06}",
                    micros.div_euclid(1_000_000),
                    micros.rem_euclid(1_000_000)
                ))
                .map_or(Value::Null, Value::Decimal)
            }
            name => self
                .values
                .get(name)
                .cloned()
                .unwrap_or_else(|| self.globals.get(variable)),
        }
    }

    /// [`Self::read`] of a variable the engine names itself, in lowercase and
    /// without a scope, so the name is not copied to look it up.
    pub fn read_lowercase(&self, bare: &str) -> Result<Value> {
        let variable = TABLE
            .binary_search_by(|variable| variable.name.cmp(bare))
            .map(|at| &TABLE[at])
            .map_err(|_| unknown(bare))?;
        Ok(match variable.scope {
            Scope::Global => self.globals.get(variable),
            _ => self.session_value(variable),
        })
    }

    /// The value of `name`, which may carry a scope before a dot.
    pub fn read(&self, name: &str) -> Result<Value> {
        let lower = name.to_ascii_lowercase();
        let (scope, bare) = match lower.split_once('.') {
            Some(("global", bare)) => (Some(VariableScope::Global), bare),
            Some(("session" | "local", bare)) => (Some(VariableScope::Session), bare),
            _ => (None, lower.as_str()),
        };
        let variable = find(bare).ok_or_else(|| unknown(bare))?;
        let misplaced = |global| {
            variable_fault(trixdb_core::VariableFault::WrongScope {
                name: bare.to_string(),
                global,
            })
        };
        match (scope, variable.scope) {
            (Some(VariableScope::Session), Scope::Global) => Err(misplaced(true)),
            (Some(VariableScope::Global), Scope::Session) => Err(misplaced(false)),
            (Some(VariableScope::Global), _) | (_, Scope::Global) => Ok(self.globals.get(variable)),
            _ => Ok(self.session_value(variable)),
        }
    }

    /// The rows of `SHOW VARIABLES`.
    pub fn list(&self, global: bool) -> Vec<(String, String)> {
        TABLE
            .iter()
            .filter(|variable| !global || variable.scope != Scope::Session)
            .map(|variable| {
                let value = if global || variable.scope == Scope::Global {
                    self.globals.get(variable)
                } else {
                    self.session_value(variable)
                };
                (variable.name.to_string(), variable.print(&value))
            })
            .collect()
    }

    /// Assign one variable; `None` is `DEFAULT`.
    pub fn assign(
        &mut self,
        scope: VariableScope,
        name: &str,
        value: Option<&Value>,
        diagnostics: &Diagnostics,
    ) -> Result<Consequence> {
        let variable = find(name).ok_or_else(|| unknown(name))?;
        let name = variable.name;
        if variable.access == Access::ReadOnly {
            return Err(variable_fault(trixdb_core::VariableFault::ReadOnly {
                name: name.to_string(),
            }));
        }
        match (scope, variable.scope) {
            (VariableScope::Session, Scope::Global) => {
                return Err(variable_fault(trixdb_core::VariableFault::GlobalVariable {
                    name: name.to_string(),
                }));
            }
            (VariableScope::Global, Scope::Session) => {
                return Err(variable_fault(
                    trixdb_core::VariableFault::SessionVariable {
                        name: name.to_string(),
                    },
                ));
            }
            (VariableScope::Session, _) if variable.access == Access::GlobalOnly => {
                return Err(variable_fault(trixdb_core::VariableFault::GlobalOnly {
                    name: name.to_string(),
                }));
            }
            _ => {}
        }
        // The default of a session variable is the global value.
        let value = match value {
            Some(value) => value.clone(),
            None if name == "timestamp" => Value::Int64(0),
            None if scope == VariableScope::Global || variable.scope == Scope::Session => {
                variable.default_value()
            }
            None => self.globals.get(variable),
        };
        let mut changed = self.clone();
        let consequence = changed.store(variable, &value, diagnostics)?;
        let after = changed.session_value(variable);
        let before = match scope {
            VariableScope::Global => self.globals.get(variable),
            VariableScope::Session => self.session_value(variable),
        };
        if before != after && WITHOUT_EFFECT.contains(&name) {
            return Err(DbError::Unsupported(format!(
                "SET {name} to another value than {}",
                variable.print(&before)
            )));
        }
        if scope == VariableScope::Global {
            self.globals.lock().insert(name, after);
            return Ok(Consequence::None);
        }
        *self = changed;
        Ok(consequence)
    }

    /// `SET NAMES`; without a character set the server's.
    pub fn set_names(
        &mut self,
        charset: Option<&str>,
        collation: Option<&str>,
        diagnostics: &Diagnostics,
    ) -> Result<()> {
        let charset = client_charset(charset, diagnostics)?;
        let collation = match collation {
            Some(name) => {
                let collation = collation_named(name)?;
                if collation.charset() != charset {
                    return Err(variable_fault(
                        trixdb_core::VariableFault::CollationCharset {
                            collation: collation.name().to_string(),
                            charset: charset.name().to_string(),
                        },
                    ));
                }
                collation
            }
            None => charset.default_collation(),
        };
        self.set_charsets(charset, collation);
        Ok(())
    }

    /// `SET CHARACTER SET`: literals take the character set of the database.
    pub fn set_character_set(
        &mut self,
        charset: Option<&str>,
        diagnostics: &Diagnostics,
    ) -> Result<()> {
        let charset = client_charset(charset, diagnostics)?;
        self.set_charsets(charset, CollationId::UTF8MB4_0900_AI_CI);
        Ok(())
    }

    fn set_charsets(&mut self, client: CharsetId, connection: CollationId) {
        let settings = Arc::make_mut(&mut self.settings);
        settings.client = client;
        settings.results = Some(client);
        settings.connection_collation = connection;
    }

    /// Change the session value.
    fn store(
        &mut self,
        variable: &'static Variable,
        value: &Value,
        diagnostics: &Diagnostics,
    ) -> Result<Consequence> {
        let name = variable.name;
        let text = || match value {
            Value::Varchar(text) => Ok(text.as_str()),
            Value::Null => Err(variable.refused(value)),
            _ => Err(variable.wrong_type()),
        };
        let settings = Arc::make_mut(&mut self.settings);
        match name {
            "sql_mode" => {
                settings.modes = sql_modes(variable, value, diagnostics)?;
                return Ok(Consequence::None);
            }
            "character_set_client" => {
                settings.client = client_charset(Some(text()?), diagnostics)?;
                return Ok(Consequence::None);
            }
            "character_set_results" => {
                settings.results = match value {
                    Value::Null => None,
                    _ => Some(charset_named(text()?, diagnostics)?),
                };
                return Ok(Consequence::None);
            }
            "character_set_connection" => {
                settings.connection_collation =
                    charset_named(text()?, diagnostics)?.default_collation();
                return Ok(Consequence::None);
            }
            "collation_connection" => {
                settings.connection_collation = collation_named(text()?)?;
                return Ok(Consequence::None);
            }
            "lc_time_names" => {
                settings.lc_time_names = match value {
                    Value::Int64(0) => "en_US".to_string(),
                    _ => trixdb_ir::mysql::locale_name(text()?)
                        .ok_or_else(|| {
                            variable_fault(trixdb_core::VariableFault::UnknownLocale {
                                value: shown(value),
                            })
                        })?
                        .to_string(),
                };
                let chosen = settings.lc_time_names.clone();
                self.values.insert(name, Value::Varchar(chosen));
                return Ok(Consequence::None);
            }
            "time_zone" => {
                let (zone, spelled) = parse_zone(text()?)?;
                self.values.insert(name, Value::Varchar(spelled));
                return Ok(Consequence::TimeZone(zone));
            }
            "timestamp" => {
                let seconds = match value {
                    Value::Int64(value) => *value as f64,
                    Value::Decimal(value) => value.to_f64(),
                    Value::Float64(value) => *value,
                    _ => return Err(variable.wrong_type()),
                };
                if seconds > 2_147_483_647.0 {
                    return Err(variable.refused(value));
                }
                // Zero lets the clock run again.
                self.clock = (seconds >= 1.0).then(|| (seconds * 1e6).round() as i64);
                return Ok(Consequence::None);
            }
            _ => {}
        }
        let value = variable.accept(value, diagnostics)?;
        let unsigned = whole(&value).map_or(0, |value| value as u64);
        let mut consequence = Consequence::None;
        match name {
            "div_precision_increment" => settings.div_precision_increment = unsigned as u8,
            "group_concat_max_len" => settings.group_concat_max_len = unsigned,
            "max_allowed_packet" => settings.max_allowed_packet = unsigned,
            "default_week_format" => settings.default_week_format = unsigned as i64,
            "cte_max_recursion_depth" => settings.cte_max_recursion_depth = unsigned,
            "max_sp_recursion_depth" => settings.max_sp_recursion_depth = unsigned,
            "max_error_count" => settings.limits.entries = unsigned as usize,
            "sql_notes" => settings.limits.notes = unsigned != 0,
            "sql_select_limit" => {
                settings.select_limit = (unsigned != u64::MAX).then_some(unsigned);
            }
            "sql_safe_updates" => settings.safe_updates = unsigned != 0,
            "foreign_key_checks" => settings.foreign_key_checks = unsigned != 0,
            "auto_increment_increment" => {
                settings.auto_increment_increment = unsigned as i64;
            }
            "auto_increment_offset" => {
                settings.auto_increment_offset = unsigned as i64;
            }
            "block_encryption_mode" => {
                if let Value::Varchar(text) = &value {
                    settings.block_mode =
                        BlockMode::parse(text).ok_or_else(|| variable.refused(&value))?;
                }
            }
            "transaction_isolation" => {
                if let Value::Varchar(level) = &value {
                    consequence = Consequence::Isolation(isolation_named(level)?);
                }
            }
            "transaction_read_only" => consequence = Consequence::ReadOnly(unsigned != 0),
            "autocommit" => consequence = Consequence::Autocommit(unsigned != 0),
            "last_insert_id" | "identity" => consequence = Consequence::InsertId(unsigned),
            _ => {}
        }
        self.values.insert(name, value);
        Ok(consequence)
    }

    /// Follow a change another part of the session made.
    pub fn record(&mut self, name: &str, value: Value) {
        if let Some(variable) = find(name) {
            self.values.insert(variable.name, value);
        }
    }
}

fn sql_modes(variable: &Variable, value: &Value, diagnostics: &Diagnostics) -> Result<SqlModes> {
    let modes = match value {
        Value::Varchar(text) => {
            SqlModes::parse(text).map_err(|part| variable.refused(&Value::Varchar(part)))?
        }
        Value::Int64(bits) => {
            SqlModes::from_bits(*bits as u64).ok_or_else(|| variable.refused(value))?
        }
        Value::Null => return Err(variable.refused(value)),
        _ => return Err(variable.wrong_type()),
    };
    let dates = [
        SqlModes::NO_ZERO_DATE,
        SqlModes::NO_ZERO_IN_DATE,
        SqlModes::ERROR_FOR_DIVISION_BY_ZERO,
    ];
    let on = dates.iter().filter(|mode| modes.has(**mode)).count();
    if on != if modes.strict() { 3 } else { 0 } {
        warning(
            diagnostics,
            3135,
            "'NO_ZERO_DATE', 'NO_ZERO_IN_DATE' and 'ERROR_FOR_DIVISION_BY_ZERO' sql modes should \
             be used with strict mode. They will be merged with strict mode in a future release."
                .into(),
        );
    }
    Ok(modes)
}

fn isolation_named(level: &str) -> Result<IsolationLevel> {
    match level {
        "READ-UNCOMMITTED" => Ok(IsolationLevel::ReadUncommitted),
        "READ-COMMITTED" => Ok(IsolationLevel::ReadCommitted),
        "REPEATABLE-READ" => Ok(IsolationLevel::RepeatableRead),
        // MySQL's SERIALIZABLE also locks what plain reads see, which the
        // engine does not do; refuse it rather than run it as REPEATABLE READ.
        "SERIALIZABLE" => Err(DbError::Unsupported(
            "SERIALIZABLE isolation is not supported".into(),
        )),
        other => Err(DbError::Unsupported(format!(
            "transaction isolation {other}"
        ))),
    }
}

fn client_charset(name: Option<&str>, diagnostics: &Diagnostics) -> Result<CharsetId> {
    let Some(name) = name else {
        return Ok(CharsetId::UTF8MB4);
    };
    let charset = charset_named(name, diagnostics)?;
    if charset.is_client_charset() {
        Ok(charset)
    } else {
        Err(variable_fault(trixdb_core::VariableFault::WrongValue {
            name: "character_set_client".to_string(),
            value: charset.name().to_string(),
        }))
    }
}

fn charset_named(name: &str, diagnostics: &Diagnostics) -> Result<CharsetId> {
    let charset = CharsetId::from_name(name).ok_or_else(|| {
        variable_fault(trixdb_core::VariableFault::UnknownCharset {
            name: name.to_string(),
        })
    })?;
    if !charset.is_supported() {
        return Err(DbError::Unsupported(format!(
            "this build has no conversion for character set {name}"
        )));
    }
    if name.eq_ignore_ascii_case("utf8") {
        warning(
            diagnostics,
            3719,
            "'utf8' is currently an alias for the character set UTF8MB3, but will be an alias for \
             UTF8MB4 in a future release. Please consider using UTF8MB4 in order to be \
             unambiguous."
                .into(),
        );
    }
    Ok(charset)
}

fn collation_named(name: &str) -> Result<CollationId> {
    let collation = CollationId::from_name(name).ok_or_else(|| {
        variable_fault(trixdb_core::VariableFault::UnknownCollation {
            name: name.to_string(),
        })
    })?;
    if collation.is_supported() {
        Ok(collation)
    } else {
        Err(DbError::Unsupported(format!(
            "this build has no weights for collation {name}"
        )))
    }
}

/// `SYSTEM`, which is UTC here, an offset or a region, and how it is shown.
fn parse_zone(text: &str) -> Result<(Zone, String)> {
    if text.eq_ignore_ascii_case("SYSTEM") {
        return Ok((Zone::Offset(0), "SYSTEM".to_string()));
    }
    let zone = trixdb_ir::mysql::parse_zone(text)
        .ok_or_else(|| DbError::UnknownTimeZone(text.to_string()))?;
    let spelled = match &zone {
        Zone::Region(_) => text.to_string(),
        Zone::Offset(minutes) => {
            let sign = if *minutes < 0 { '-' } else { '+' };
            let minutes = minutes.unsigned_abs();
            format!("{sign}{:02}:{:02}", minutes / 60, minutes % 60)
        }
    };
    Ok((zone, spelled))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(text: &str) -> Value {
        Value::Varchar(text.into())
    }

    fn set(variables: &mut Variables, name: &str, value: Value) -> Result<Vec<u16>> {
        let diagnostics = Diagnostics::default();
        variables.assign(VariableScope::Session, name, Some(&value), &diagnostics)?;
        Ok(diagnostics
            .entries()
            .iter()
            .filter_map(Condition::code)
            .collect())
    }

    fn code(result: Result<Vec<u16>>) -> u16 {
        match result {
            Err(DbError::Variable(fault)) => match fault {
                trixdb_core::VariableFault::WrongValue { .. } => 1231,
                trixdb_core::VariableFault::WrongType { .. } => 1232,
                trixdb_core::VariableFault::ReadOnly { .. }
                | trixdb_core::VariableFault::WrongScope { .. } => 1238,
                trixdb_core::VariableFault::GlobalVariable { .. } => 1229,
                trixdb_core::VariableFault::SessionVariable { .. } => 1228,
                trixdb_core::VariableFault::GlobalOnly { .. } => 1621,
                trixdb_core::VariableFault::CollationCharset { .. } => 1253,
                trixdb_core::VariableFault::UnknownLocale { .. } => 1649,
                trixdb_core::VariableFault::UnknownCharset { .. } => 1115,
                trixdb_core::VariableFault::UnknownCollation { .. } => 1273,
            },
            Err(DbError::UnknownSystemVariable(_)) => 1193,
            Err(DbError::UnknownTimeZone(_)) => 1298,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn the_table_is_sorted() {
        assert!(TABLE.windows(2).all(|pair| pair[0].name < pair[1].name));
        for name in WITHOUT_EFFECT {
            assert!(find(name).is_some(), "{name}");
        }
    }

    #[test]
    fn values_are_checked_as_the_server_checks_them() {
        let mut v = Variables::default();
        assert_eq!(code(set(&mut v, "nosuch", Value::Int64(1))), 1193);
        assert_eq!(code(set(&mut v, "max_connections", Value::Int64(1))), 1229);
        assert_eq!(code(set(&mut v, "version", text("a"))), 1238);
        assert_eq!(
            code(set(&mut v, "max_allowed_packet", Value::Int64(1))),
            1621
        );
        assert_eq!(code(set(&mut v, "autocommit", Value::Int64(2))), 1231);
        assert_eq!(
            code(set(&mut v, "div_precision_increment", text("a"))),
            1232
        );
        assert_eq!(code(set(&mut v, "sql_mode", text("bogus"))), 1231);
        assert_eq!(
            set(&mut v, "div_precision_increment", Value::Int64(50)).unwrap(),
            [1292]
        );
        assert_eq!(v.settings().div_precision_increment, 30);
        assert_eq!(
            set(&mut v, "sql_mode", text("NO_ZERO_DATE")).unwrap(),
            [3135]
        );
        assert_eq!(v.read("session.sql_mode").unwrap(), text("NO_ZERO_DATE"));
        assert!(matches!(
            set(&mut v, "sql_auto_is_null", Value::Int64(1)),
            Err(DbError::Unsupported(_))
        ));
    }

    #[test]
    fn a_session_starts_with_the_global_values() {
        let mut first = Variables::default();
        first
            .assign(
                VariableScope::Global,
                "sql_mode",
                Some(&text("ANSI_QUOTES")),
                &Diagnostics::default(),
            )
            .unwrap();
        assert_eq!(first.settings().modes, SqlModes::DEFAULT);
        let (second, _) = Variables::new(Arc::clone(first.globals()));
        assert!(second.settings().modes.has(SqlModes::ANSI_QUOTES));
    }
}

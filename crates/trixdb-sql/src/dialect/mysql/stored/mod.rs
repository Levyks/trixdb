//! The MySQL stored language: routines, triggers, events and the statements of
//! the same grammar a client sends on its own (`CALL`, `SIGNAL`, `PREPARE`,
//! `SELECT ... INTO`, ...).
//!
//! A definition is kept as the text `SHOW CREATE` prints: a header this module
//! writes, then the parameters and body exactly as the author wrote them. That
//! one text answers every question about the definition. Compiling it resolves
//! names to slots and parses each SQL statement once; running it is
//! [`run::Machine`].

pub mod dictionary;
pub mod lex;
mod parse;
pub mod program;
pub mod raise;
pub mod run;
pub mod show;
mod sql;
#[cfg(test)]
mod tests;

use sqlparser::tokenizer::Token;
use trixdb_catalog::{EventSchedule, EventTimes, IntervalField, ProgramUnitKind};
use trixdb_compiler_port::procedure::StoredCode;
use trixdb_compiler_port::{TriggerEvent, TriggerTiming};
use trixdb_core::{DbError, SqlModes};

use lex::{Cursor, lex};
use parse::BodyParser;
pub use parse::{Kind, StatementCompiler};
use program::{Local, Mode, Parameter, Program, Stmt};

/// `user@host`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub user: String,
    pub host: String,
}

impl std::fmt::Display for Account {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}@{}", self.user, self.host)
    }
}

impl Account {
    fn quoted(&self) -> String {
        format!("{}@{}", quote(&self.user), quote(&self.host))
    }
}

pub fn quote(name: &str) -> String {
    format!("`{}`", name.replace('`', "``"))
}

/// What a routine declares about itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Characteristics {
    pub deterministic: bool,
    /// `None` is the default, `CONTAINS SQL`.
    pub access: Option<&'static str>,
    pub invoker: bool,
    pub comment: String,
    /// What a statement named, for `ALTER`.
    named: [bool; 4],
}

/// What stands between the name and the body.
#[derive(Debug)]
pub enum Header {
    Routine {
        /// The parameter list as written, without its parentheses.
        parameters: String,
        returns: Option<Box<Local>>,
        characteristics: Characteristics,
    },
    Trigger {
        timing: TriggerTiming,
        event: TriggerEvent,
        table: Vec<String>,
        /// `FOLLOWS` (true) or `PRECEDES` another trigger.
        order: Option<(bool, String)>,
    },
    Event(EventHeader),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EventHeader {
    pub schedule: Option<EventTimes<String>>,
    pub preserve: Option<bool>,
    /// `ENABLED`, `DISABLED` or `REPLICA_SIDE_DISABLED`.
    pub status: Option<&'static str>,
    pub comment: Option<String>,
    pub rename: Option<Vec<String>>,
}

/// One parsed `CREATE`, `ALTER EVENT` or stored definition text.
#[derive(Debug)]
pub struct Definition {
    pub kind: ProgramUnitKind,
    /// `None` when the statement names none; `CURRENT_USER` reads the same.
    pub definer: Option<Account>,
    pub if_not_exists: bool,
    pub name: Vec<String>,
    pub header: Header,
    /// The body as written; empty for an `ALTER EVENT` without `DO`.
    pub body: String,
}

/// A routine, trigger or event ready to run.
#[derive(Debug)]
pub struct CompiledRoutine {
    /// The name as declared.
    pub name: String,
    pub program: Program,
}

impl CompiledRoutine {
    /// `schema.name` as messages show it.
    pub fn display_name(&self, code: &StoredCode) -> String {
        format!("{}.{}", code.unit().owner.to_lowercase(), self.name)
    }
}

/// `'user'@'host'`, `user@host` or `CURRENT_USER[()]` (`None`).
pub fn account(cursor: &mut Cursor<'_>) -> Result<Option<Account>, DbError> {
    if cursor.take_word("CURRENT_USER") {
        if cursor.take(&Token::LParen) {
            cursor.expect(&Token::RParen)?;
        }
        return Ok(None);
    }
    let mut host = None;
    let user = match cursor.peek() {
        Some(Token::SingleQuotedString(text) | Token::DoubleQuotedString(text)) => text.clone(),
        Some(Token::Word(word)) if word.quote_style.is_some() => word.value.clone(),
        // The tokenizer reads `user@host` as one word.
        Some(Token::Word(word)) => match word.value.split_once('@') {
            Some((user, rest)) => {
                host = Some(rest.to_string());
                user.to_string()
            }
            None => word.value.clone(),
        },
        _ => return Err(cursor.error()),
    };
    cursor.at += 1;
    if host.is_none() && cursor.take(&Token::AtSign) {
        host = Some(String::new());
    } else if host.is_none()
        && let Some(Token::Word(word)) = cursor.peek()
        && word.quote_style.is_none()
        && let Some(rest) = word.value.strip_prefix('@')
    {
        host = Some(rest.to_string());
        cursor.at += 1;
    }
    let host = match host {
        None => "%".to_string(),
        Some(rest) if !rest.is_empty() => {
            // `user@10.0.0.%` and `user@host.domain` go on in further tokens.
            let mut rest = rest;
            while let (Some(previous), Some(next)) = (
                cursor
                    .at
                    .checked_sub(1)
                    .and_then(|at| cursor.lexemes.get(at)),
                cursor.lexemes.get(cursor.at),
            ) {
                if previous.end != next.start
                    || !matches!(
                        next.token,
                        Token::Period | Token::Word(_) | Token::Number(..) | Token::Minus
                    )
                {
                    break;
                }
                rest.push_str(&cursor.text[next.start..next.end]);
                cursor.at += 1;
            }
            rest
        }
        Some(_) => match cursor.peek() {
            Some(Token::SingleQuotedString(text) | Token::DoubleQuotedString(text)) => {
                cursor.at += 1;
                text.clone()
            }
            Some(Token::Word(word)) => {
                cursor.at += 1;
                word.value.clone()
            }
            _ => return Err(cursor.error()),
        },
    };
    Ok(Some(Account {
        user,
        host: host.to_lowercase(),
    }))
}

/// Whether `text` defines a routine, trigger or event, so that semicolons in
/// its body do not end the statement.
pub fn is_definition(text: &str) -> bool {
    let Ok(lexemes) = lex(text, SqlModes::DEFAULT) else {
        return false;
    };
    let mut cursor = Cursor::new(text, &lexemes);
    (cursor.take_word("CREATE") || cursor.take_word("ALTER"))
        && take_definer(&mut cursor).is_ok()
        && cursor.word_at(0).is_some_and(|word| {
            matches!(
                word.as_str(),
                "PROCEDURE" | "FUNCTION" | "TRIGGER" | "EVENT" | "AGGREGATE"
            )
        })
}

/// Where the definition `text` starts with ends: after the statement its body
/// is, whose blocks hold semicolons of their own.
pub fn definition_end(text: &str) -> Result<usize, DbError> {
    let lexemes = lex(text, SqlModes::DEFAULT)?;
    let mut blocks = 0usize;
    for (at, lexeme) in lexemes.iter().enumerate() {
        let word = |at: usize| match lexemes.get(at).map(|lexeme| &lexeme.token) {
            Some(Token::Word(word)) if word.quote_style.is_none() => {
                word.value.to_ascii_uppercase()
            }
            _ => String::new(),
        };
        let after = |token: &Token| at > 0 && lexemes[at - 1].token == *token;
        match &lexeme.token {
            Token::SemiColon if blocks == 0 => return Ok(lexeme.start),
            Token::Word(_) if !after(&Token::Period) => {
                // `IF`, `LOOP`, ... open a block only where a statement starts.
                let starts = after(&Token::SemiColon)
                    || after(&Token::Colon)
                    || matches!(
                        word(at.wrapping_sub(1)).as_str(),
                        "THEN" | "ELSE" | "DO" | "BEGIN" | "LOOP" | "REPEAT" | "ROW"
                    )
                    || blocks == 0;
                match word(at).as_str() {
                    "BEGIN" => blocks += 1,
                    "CASE" if word(at.wrapping_sub(1)) != "END" => blocks += 1,
                    "IF" if starts
                        && word(at.wrapping_sub(1)) != "END"
                        && !matches!(word(at + 1).as_str(), "NOT" | "EXISTS") =>
                    {
                        blocks += 1;
                    }
                    "LOOP" | "WHILE" | "REPEAT" if starts && word(at.wrapping_sub(1)) != "END" => {
                        blocks += 1;
                    }
                    "END" => blocks = blocks.saturating_sub(1),
                    _ => {}
                }
            }
            _ => {}
        }
    }
    Ok(text.len())
}

fn take_definer(cursor: &mut Cursor<'_>) -> Result<Option<Account>, DbError> {
    if !cursor.take_word("DEFINER") {
        return Ok(None);
    }
    cursor.expect(&Token::Eq)?;
    account(cursor)
}

/// Read the header of `CREATE ... PROCEDURE | FUNCTION | TRIGGER | EVENT` or of
/// `ALTER ... EVENT`. `None` when the statement is another one.
pub fn definition(text: &str, modes: SqlModes) -> Result<Option<Definition>, DbError> {
    let lexemes = lex(text, modes)?;
    let mut cursor = Cursor::new(text, &lexemes);
    let alter = !cursor.take_word("CREATE");
    if alter && !cursor.take_word("ALTER") {
        return Ok(None);
    }
    let definer = take_definer(&mut cursor)?;
    let kind = match cursor.word_at(0).as_deref() {
        Some("PROCEDURE") if !alter => ProgramUnitKind::Procedure,
        Some("FUNCTION") if !alter => ProgramUnitKind::Function,
        Some("TRIGGER") if !alter => ProgramUnitKind::Trigger,
        Some("EVENT") => ProgramUnitKind::Event,
        _ => return Ok(None),
    };
    cursor.at += 1;
    let if_not_exists = !alter && cursor.take_words(&["IF", "NOT", "EXISTS"]);
    let name = cursor.qualified_name()?;
    let (header, parsed_body) = match kind {
        ProgramUnitKind::Trigger => (trigger_header(&mut cursor)?, true),
        ProgramUnitKind::Event => {
            let (event, body) = event_header(&mut cursor, alter)?;
            (Header::Event(event), body)
        }
        kind => (
            routine_header(
                &mut cursor,
                (kind == ProgramUnitKind::Function).then(|| name.last().map_or("", String::as_str)),
                modes,
            )?,
            true,
        ),
    };
    let body = if parsed_body {
        if cursor.done() {
            return Err(cursor.error());
        }
        let end = lexemes
            .iter()
            .rev()
            .find(|lexeme| lexeme.token != Token::SemiColon)
            .map_or(text.len(), |lexeme| lexeme.end);
        text[cursor.offset()..end.max(cursor.offset())].to_string()
    } else {
        cursor.take(&Token::SemiColon);
        if !cursor.done() {
            return Err(cursor.error());
        }
        String::new()
    };
    Ok(Some(Definition {
        kind,
        definer,
        if_not_exists,
        name,
        header,
        body,
    }))
}

/// `function` names a function, whose returned value is assigned to a slot
/// MySQL labels `name()` in its diagnostics.
fn routine_header(
    cursor: &mut Cursor<'_>,
    function: Option<&str>,
    modes: SqlModes,
) -> Result<Header, DbError> {
    cursor.expect(&Token::LParen)?;
    let from = cursor.offset();
    cursor.skip_until(|_| false);
    let parameters = cursor.text[from..cursor.offset()].trim().to_string();
    cursor.expect(&Token::RParen)?;
    let returns = if let Some(function) = function {
        cursor.expect_word("RETURNS")?;
        let compiler = NoStatements(modes);
        let mut types = BodyParser::new(cursor.clone(), &compiler, Kind::Function);
        let local = types.declared_type(&format!("{function}()"))?;
        cursor.at = types.cursor.at;
        Some(Box::new(local))
    } else {
        None
    };
    Ok(Header::Routine {
        parameters,
        returns,
        characteristics: characteristics(cursor)?,
    })
}

/// The characteristics at the cursor, in any order; the last of a kind counts.
pub fn characteristics(cursor: &mut Cursor<'_>) -> Result<Characteristics, DbError> {
    let mut found = Characteristics::default();
    loop {
        if cursor.take_word("COMMENT") {
            found.comment = cursor.string()?;
            found.named[0] = true;
        } else if cursor.take_words(&["LANGUAGE", "SQL"]) {
        } else if cursor.take_word("DETERMINISTIC") {
            found.deterministic = true;
            found.named[1] = true;
        } else if cursor.take_words(&["NOT", "DETERMINISTIC"]) {
            found.deterministic = false;
            found.named[1] = true;
        } else if cursor.take_words(&["CONTAINS", "SQL"]) {
            found.access = None;
            found.named[2] = true;
        } else if cursor.take_words(&["NO", "SQL"]) {
            found.access = Some("NO SQL");
            found.named[2] = true;
        } else if cursor.take_words(&["READS", "SQL", "DATA"]) {
            found.access = Some("READS SQL DATA");
            found.named[2] = true;
        } else if cursor.take_words(&["MODIFIES", "SQL", "DATA"]) {
            found.access = Some("MODIFIES SQL DATA");
            found.named[2] = true;
        } else if cursor.take_words(&["SQL", "SECURITY"]) {
            found.invoker = cursor.take_word("INVOKER");
            if !found.invoker {
                cursor.expect_word("DEFINER")?;
            }
            found.named[3] = true;
        } else {
            return Ok(found);
        }
    }
}

impl Characteristics {
    /// Apply what an `ALTER` names.
    pub fn changed_by(mut self, change: &Self) -> Self {
        if change.named[0] {
            self.comment.clone_from(&change.comment);
        }
        if change.named[2] {
            self.access = change.access;
        }
        if change.named[3] {
            self.invoker = change.invoker;
        }
        self
    }
}

fn trigger_header(cursor: &mut Cursor<'_>) -> Result<Header, DbError> {
    let timing = if cursor.take_word("BEFORE") {
        TriggerTiming::Before
    } else {
        cursor.expect_word("AFTER")?;
        TriggerTiming::After
    };
    let event = if cursor.take_word("INSERT") {
        TriggerEvent::Insert
    } else if cursor.take_word("UPDATE") {
        TriggerEvent::Update
    } else {
        cursor.expect_word("DELETE")?;
        TriggerEvent::Delete
    };
    cursor.expect_word("ON")?;
    let table = cursor.qualified_name()?;
    for word in ["FOR", "EACH", "ROW"] {
        cursor.expect_word(word)?;
    }
    let order = if cursor.take_word("FOLLOWS") {
        Some((true, cursor.name()?))
    } else if cursor.take_word("PRECEDES") {
        Some((false, cursor.name()?))
    } else {
        None
    };
    Ok(Header::Trigger {
        timing,
        event,
        table,
        order,
    })
}

fn event_header(cursor: &mut Cursor<'_>, alter: bool) -> Result<(EventHeader, bool), DbError> {
    let mut event = EventHeader::default();
    // An expression of the schedule ends where the next clause starts.
    let clause = |cursor: &Cursor<'_>| {
        [
            "STARTS", "ENDS", "ENABLE", "DISABLE", "COMMENT", "DO", "RENAME",
        ]
        .iter()
        .any(|word| cursor.is_word(0, word))
            || (cursor.is_word(0, "ON") && cursor.is_word(1, "COMPLETION"))
            || cursor.peek() == Some(&Token::SemiColon)
    };
    let expression = |cursor: &mut Cursor<'_>| {
        let from = cursor.at;
        cursor.skip_until(clause);
        let (start, end) = cursor.span(from);
        if start == end {
            return Err(cursor.error());
        }
        Ok(cursor.text[start..end].to_string())
    };
    if cursor.take_words(&["ON", "SCHEDULE"]) {
        event.schedule = Some(if cursor.take_word("AT") {
            EventTimes::At(expression(cursor)?)
        } else {
            cursor.expect_word("EVERY")?;
            let from = cursor.at;
            cursor.skip_until(|cursor| {
                cursor
                    .word_at(0)
                    .is_some_and(|word| IntervalField::parse(&word).is_some())
            });
            let (start, end) = cursor.span(from);
            let field = cursor
                .word_at(0)
                .and_then(|word| IntervalField::parse(&word))
                .filter(|_| start < end)
                .ok_or_else(|| cursor.error())?;
            let count = cursor.text[start..end].to_string();
            cursor.at += 1;
            let starts = cursor
                .take_word("STARTS")
                .then(|| expression(cursor))
                .transpose()?;
            let ends = cursor
                .take_word("ENDS")
                .then(|| expression(cursor))
                .transpose()?;
            EventTimes::Every {
                count,
                field,
                starts,
                ends,
            }
        });
    } else if !alter {
        return Err(cursor.error());
    }
    if cursor.take_words(&["ON", "COMPLETION", "NOT", "PRESERVE"]) {
        event.preserve = Some(false);
    } else if cursor.take_words(&["ON", "COMPLETION", "PRESERVE"]) {
        event.preserve = Some(true);
    }
    if alter && cursor.take_words(&["RENAME", "TO"]) {
        event.rename = Some(cursor.qualified_name()?);
    }
    if cursor.take_word("ENABLE") {
        event.status = Some(EventSchedule::ENABLED);
    } else if cursor.take_words(&["DISABLE", "ON", "REPLICA"])
        || cursor.take_words(&["DISABLE", "ON", "SLAVE"])
    {
        event.status = Some(EventSchedule::REPLICA_SIDE_DISABLED);
    } else if cursor.take_word("DISABLE") {
        event.status = Some(EventSchedule::DISABLED);
    }
    if cursor.take_word("COMMENT") {
        event.comment = Some(cursor.string()?);
    }
    let body = cursor.take_word("DO");
    if !alter && !body {
        return Err(cursor.error());
    }
    Ok((event, body))
}

/// A compiler for text that holds no statement.
struct NoStatements(SqlModes);

impl StatementCompiler for NoStatements {
    fn modes(&self) -> SqlModes {
        self.0
    }

    fn text(&self, _sql: &str) -> Result<std::sync::Arc<trixdb_compiler_port::Statement>, DbError> {
        Err(DbError::Internal("a declaration holds no statement".into()))
    }

    fn tree(
        &self,
        _parsed: crate::dialect::mysql::statement::MysqlStatement,
        source: &str,
    ) -> Result<std::sync::Arc<trixdb_compiler_port::Statement>, DbError> {
        self.text(source)
    }

    fn validate_system_variable(&self, _name: &str) -> Result<(), DbError> {
        Ok(())
    }
}

impl Definition {
    /// The declared name without its schema.
    pub fn own_name(&self) -> &str {
        self.name.last().map_or("", String::as_str)
    }

    /// The text kept for a routine, as `SHOW CREATE` prints it.
    pub fn routine_text(&self, definer: &Account, characteristics: &Characteristics) -> String {
        let Header::Routine {
            parameters,
            returns,
            ..
        } = &self.header
        else {
            return String::new();
        };
        let mut text = format!(
            "CREATE DEFINER={} {} {}({parameters})",
            definer.quoted(),
            if returns.is_some() {
                "FUNCTION"
            } else {
                "PROCEDURE"
            },
            quote(self.own_name()),
        );
        if let Some(returns) = returns {
            text.push_str(&format!(" RETURNS {}", returns.declared));
            if crate::dialect::mysql::stored::is_character(&returns.declared) {
                text.push_str(" CHARSET utf8mb4");
            }
        }
        if let Some(access) = characteristics.access {
            text.push_str(&format!("\n    {access}"));
        }
        if characteristics.deterministic {
            text.push_str("\n    DETERMINISTIC");
        }
        if characteristics.invoker {
            text.push_str("\n    SQL SECURITY INVOKER");
        }
        if !characteristics.comment.is_empty() {
            text.push_str(&format!(
                "\n    COMMENT {}",
                literal(&characteristics.comment)
            ));
        }
        text.push('\n');
        text.push_str(&self.body);
        text
    }

    /// The text kept for a trigger on `table`.
    pub fn trigger_text(&self, definer: &Account, table: &str) -> String {
        let Header::Trigger { timing, event, .. } = &self.header else {
            return String::new();
        };
        format!(
            "CREATE DEFINER={} TRIGGER {} {} {} ON {} FOR EACH ROW {}",
            definer.quoted(),
            quote(self.own_name()),
            if *timing == TriggerTiming::Before {
                "BEFORE"
            } else {
                "AFTER"
            },
            event.as_str(),
            quote(table),
            self.body
        )
    }
}

/// A string literal as `SHOW CREATE` spells it.
pub fn literal(text: &str) -> String {
    format!("'{}'", text.replace('\\', "\\\\").replace('\'', "''"))
}

/// Whether a declared type has a character set.
pub fn is_character(declared: &str) -> bool {
    let name = declared.split(['(', ' ']).next().unwrap_or("");
    matches!(
        name,
        "char" | "varchar" | "tinytext" | "text" | "mediumtext" | "longtext" | "enum" | "set"
    )
}

/// `CREATE DEFINER=... EVENT ...` for a schedule whose times are written out.
pub fn event_text(
    name: &str,
    definer: &Account,
    schedule: &EventSchedule,
    time: impl Fn(i64) -> String,
    body: &str,
) -> String {
    let times = match &schedule.times {
        EventTimes::At(at) => format!("AT '{}'", time(*at)),
        EventTimes::Every {
            count,
            field,
            starts,
            ends,
        } => {
            let mut text = format!("EVERY {count} {}", field.name());
            if let Some(starts) = starts {
                text.push_str(&format!(" STARTS '{}'", time(*starts)));
            }
            if let Some(ends) = ends {
                text.push_str(&format!(" ENDS '{}'", time(*ends)));
            }
            text
        }
    };
    let comment = if schedule.comment.is_empty() {
        String::new()
    } else {
        format!(" COMMENT {}", literal(&schedule.comment))
    };
    format!(
        "CREATE DEFINER={} EVENT {} ON SCHEDULE {times} ON COMPLETION {}PRESERVE {}{comment} DO {body}",
        definer.quoted(),
        quote(name),
        if schedule.preserve { "" } else { "NOT " },
        match schedule.status.as_str() {
            EventSchedule::ENABLED => "ENABLE",
            EventSchedule::DISABLED => "DISABLE",
            _ => "DISABLE ON REPLICA",
        },
    )
}

/// The parameters of a routine, in order, with their mode.
pub fn parameters(text: &str, modes: SqlModes) -> Result<Vec<(Mode, Local)>, DbError> {
    let lexemes = lex(text, modes)?;
    let compiler = NoStatements(modes);
    let mut parser = BodyParser::new(Cursor::new(text, &lexemes), &compiler, Kind::Procedure);
    let mut found = Vec::new();
    while !parser.cursor.done() {
        let (mode, name) = parameter(&mut parser.cursor, true)?;
        found.push((mode, parser.declared_type(&name)?));
        if !parser.cursor.take(&Token::Comma) {
            break;
        }
    }
    Ok(found)
}

fn parameter(cursor: &mut Cursor<'_>, modes: bool) -> Result<(Mode, String), DbError> {
    let mode = if modes && cursor.take_word("OUT") {
        Mode::Out
    } else if modes && cursor.take_word("INOUT") {
        Mode::InOut
    } else {
        if modes {
            cursor.take_word("IN");
        }
        Mode::In
    };
    // A function's parameters take no mode: the word is a name with a type
    // after it, or an error.
    if !modes
        && ["IN", "OUT", "INOUT"]
            .iter()
            .any(|word| cursor.is_word(0, word))
        && matches!(cursor.peek_at(2), Some(Token::Word(_)))
    {
        return Err(cursor.error());
    }
    Ok((mode, cursor.name()?))
}

/// Compile a definition read by [`definition`].
pub fn compile(
    definition: &Definition,
    qualified: &str,
    compiler: &dyn StatementCompiler,
    columns: Option<&[trixdb_catalog::ColumnDef]>,
) -> Result<CompiledRoutine, DbError> {
    let kind = match (&definition.kind, &definition.header) {
        (ProgramUnitKind::Procedure, _) => Kind::Procedure,
        (ProgramUnitKind::Function, _) => Kind::Function,
        (ProgramUnitKind::Event, _) => Kind::Event,
        (_, Header::Trigger { timing, event, .. }) => Kind::Trigger {
            event: *event,
            before: *timing == TriggerTiming::Before,
        },
        _ => return Err(DbError::Internal("not a MySQL definition".into())),
    };
    let (mut declared, mut returns) = (Vec::new(), None);
    if let Header::Routine {
        parameters: text,
        returns: returned,
        ..
    } = &definition.header
    {
        let lexemes = lex(text, compiler.modes())?;
        let mut parser = BodyParser::new(Cursor::new(text, &lexemes), compiler, kind);
        while !parser.cursor.done() {
            let (mode, name) = parameter(&mut parser.cursor, kind == Kind::Procedure)?;
            declared.push((mode, name.clone(), parser.declared_type(&name)?));
            if !parser.cursor.take(&Token::Comma) {
                break;
            }
        }
        if !parser.cursor.done() {
            return Err(parser.cursor.error());
        }
        returns = returned.as_deref().cloned();
    }
    let lexemes = lex(&definition.body, compiler.modes())?;
    let mut parser = BodyParser::new(Cursor::new(&definition.body, &lexemes), compiler, kind);
    parser.set_row_columns(columns);
    let parameters = declared
        .into_iter()
        .map(|(mode, name, local)| {
            Ok(Parameter {
                mode,
                slot: parser.declare(&name, local, true)?,
            })
        })
        .collect::<Result<Vec<_>, DbError>>()?;
    let body = parser.statement()?;
    parser.cursor.take(&Token::SemiColon);
    if !parser.cursor.done() {
        return Err(parser.cursor.error());
    }
    if kind == Kind::Function && !parser.has_return() {
        return Err(raise::no_return(qualified));
    }
    Ok(CompiledRoutine {
        name: definition.own_name().to_string(),
        program: parser.finish(parameters, returns, vec![body]),
    })
}

/// The program of one client statement this language runs, or `None` for a
/// statement the SQL compiler handles alone.
pub fn client_statement(
    text: &str,
    compiler: &dyn StatementCompiler,
) -> Result<Option<Program>, DbError> {
    let word: String = text
        .chars()
        .take_while(|c| c.is_ascii_alphabetic())
        .collect::<String>()
        .to_ascii_uppercase();
    let candidate = match word.as_str() {
        "CALL" | "SIGNAL" | "RESIGNAL" | "GET" | "PREPARE" | "EXECUTE" | "DEALLOCATE" | "DROP"
        | "SET" => true,
        // Reading the tokens of every query would cost each of them; only one
        // that spells the word can be `SELECT ... INTO`.
        "SELECT" | "WITH" | "" => text
            .as_bytes()
            .windows(4)
            .any(|window| window.eq_ignore_ascii_case(b"INTO")),
        _ => false,
    };
    if !candidate {
        return Ok(None);
    }
    let lexemes = lex(text, compiler.modes())?;
    let cursor = Cursor::new(text, &lexemes);
    if word == "DROP" && !cursor.is_word(1, "PREPARE") {
        return Ok(None);
    }
    let mut parser = BodyParser::new(cursor, compiler, Kind::Client);
    if word == "SET" && !parser.sets_several() {
        return Ok(None);
    }
    let body = parser.statement()?;
    parser.cursor.take(&Token::SemiColon);
    if !parser.cursor.done() {
        return Err(parser.cursor.error());
    }
    if matches!(body, Stmt::Sql(_)) {
        return Ok(None);
    }
    Ok(Some(parser.finish(Vec::new(), None, vec![body])))
}

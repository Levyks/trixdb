//! `SHOW` of routines, triggers and events. A listing is a fixed query over
//! `information_schema`, so filters and visibility are those of any query; the
//! user's `LIKE` pattern or `WHERE` condition is placed into its tree.

use trixdb_catalog::{CatalogState, ProgramUnitDef, ProgramUnitKind};
use trixdb_core::{ColumnMeta, DataType, DbError, Row, SqlModes, Value};
use trixdb_syntax::Tk;
use trixdb_syntax::ast::{
    BinaryOperator, Expr, Ident, Query, SelectItem, SetExpr, Value as AstValue,
};

use super::dictionary::{Written, definition_of};
use super::lex::{Cursor, lex};
use super::raise;
use crate::dialect::mysql::dictionary::{ShowCommand, ShowFilter};

pub enum Show {
    Listing(Box<Query>),
    Create {
        kind: ProgramUnitKind,
        name: Vec<String>,
    },
    Command(ShowCommand),
}

const ENCODING: &str = "CHARACTER_SET_CLIENT AS `character_set_client`, COLLATION_CONNECTION AS `collation_connection`, DATABASE_COLLATION AS `Database Collation`";

/// The listing `words` name, with the column `LIKE` applies to and the schema
/// column `FROM` applies to.
fn template(form: &str) -> Option<(String, &'static str, Option<&'static str>)> {
    let routines = |kind: &str| {
        format!(
            "SELECT ROUTINE_SCHEMA AS `Db`, ROUTINE_NAME AS `Name`, ROUTINE_TYPE AS `Type`, EXTERNAL_LANGUAGE AS `Language`, DEFINER AS `Definer`, LAST_ALTERED AS `Modified`, CREATED AS `Created`, SECURITY_TYPE AS `Security_type`, ROUTINE_COMMENT AS `Comment`, {ENCODING} FROM information_schema.ROUTINES WHERE ROUTINE_TYPE = '{kind}'"
        )
    };
    Some(match form {
        "PROCEDURE STATUS" => (routines("PROCEDURE"), "Name", None),
        "FUNCTION STATUS" => (routines("FUNCTION"), "Name", None),
        "TRIGGERS" => (
            format!(
                "SELECT TRIGGER_NAME AS `Trigger`, EVENT_MANIPULATION AS `Event`, EVENT_OBJECT_TABLE AS `Table`, ACTION_STATEMENT AS `Statement`, ACTION_TIMING AS `Timing`, CREATED AS `Created`, SQL_MODE AS `sql_mode`, DEFINER AS `Definer`, {ENCODING} FROM information_schema.TRIGGERS"
            ),
            "Table",
            Some("TRIGGER_SCHEMA"),
        ),
        "EVENTS" => (
            format!(
                "SELECT EVENT_SCHEMA AS `Db`, EVENT_NAME AS `Name`, DEFINER AS `Definer`, TIME_ZONE AS `Time zone`, EVENT_TYPE AS `Type`, EXECUTE_AT AS `Execute at`, INTERVAL_VALUE AS `Interval value`, INTERVAL_FIELD AS `Interval field`, STARTS AS `Starts`, ENDS AS `Ends`, STATUS AS `Status`, ORIGINATOR AS `Originator`, {ENCODING} FROM information_schema.EVENTS"
            ),
            "Name",
            Some("EVENT_SCHEMA"),
        ),
        _ => return None,
    })
}

fn set_filter(query: &mut Query, filter: Expr) {
    if let SetExpr::Select(select) = query.body.as_mut() {
        select.selection = Some(filter);
    }
}

/// The `SHOW` statement `sql` is, if it is one of these.
pub fn parse(sql: &str, modes: SqlModes) -> Result<Option<Show>, DbError> {
    let lexemes = lex(sql, modes)?;
    let mut cursor = Cursor::new(sql, &lexemes, modes);
    if !cursor.take_word("SHOW") {
        return Ok(None);
    }
    if cursor.take_word("CREATE") {
        if cursor.take_word("DATABASE") || cursor.take_word("SCHEMA") {
            let _ = cursor.take_words(&["IF", "NOT", "EXISTS"]);
            let name = cursor.name()?;
            finish(&mut cursor)?;
            return Ok(Some(Show::Command(ShowCommand::CreateDatabase { name })));
        }
        if cursor.take_word("VIEW") {
            let name = cursor.qualified_name()?;
            finish(&mut cursor)?;
            let own = name.last().cloned().unwrap_or_default();
            return Ok(Some(Show::Command(ShowCommand::CreateView { name: own })));
        }
        let Some(kind) = crate::dialect::mysql::command::unit_kind(cursor.word_at(0).as_deref())
        else {
            return Ok(None);
        };
        cursor.at += 1;
        let name = cursor.qualified_name()?;
        finish(&mut cursor)?;
        return Ok(Some(Show::Create { kind, name }));
    }
    if cursor.take_word("ENGINES") {
        finish(&mut cursor)?;
        return Ok(Some(Show::Command(ShowCommand::Engines)));
    }
    if cursor.take_word("GRANTS") {
        if cursor.take_word("FOR") {
            cursor.skip_until(|cursor| cursor.peek() == Some(Tk::Semicolon));
        }
        finish(&mut cursor)?;
        return Ok(Some(Show::Command(ShowCommand::Grants)));
    }
    if matches!(
        cursor.word_at(0).as_deref(),
        Some("INDEX" | "INDEXES" | "KEYS")
    ) {
        cursor.at += 1;
        if !cursor.take_word("FROM") {
            cursor.take_word("IN");
        }
        let name = cursor.qualified_name()?;
        finish(&mut cursor)?;
        let table = name.last().cloned().unwrap_or_default();
        return Ok(Some(Show::Command(ShowCommand::Index { table })));
    }
    if cursor.take_words(&["TABLE", "STATUS"]) {
        let schema = if cursor.take_word("FROM") || cursor.take_word("IN") {
            Some(cursor.name()?)
        } else {
            None
        };
        let filter = show_filter(&mut cursor, modes)?;
        finish(&mut cursor)?;
        return Ok(Some(Show::Command(ShowCommand::TableStatus {
            schema,
            filter,
        })));
    }
    let mut form = cursor.word_at(0).unwrap_or_default();
    cursor.at += 1;
    if matches!(form.as_str(), "PROCEDURE" | "FUNCTION") {
        if !cursor.take_word("STATUS") {
            return Ok(None);
        }
        form.push_str(" STATUS");
    }
    let Some((inner, like, schema)) = template(&form) else {
        return Ok(None);
    };
    let mut inner =
        crate::dialect::mysql::statement::parse_select_query(&inner, SqlModes::DEFAULT)?;
    if let Some(column) = schema {
        let database = if cursor.take_word("FROM") || cursor.take_word("IN") {
            Expr::Value(AstValue::String(cursor.name()?.to_lowercase().into()))
        } else {
            crate::dialect::mysql::statement::parse_scalar_expression(
                "DATABASE()",
                SqlModes::DEFAULT,
            )?
        };
        set_filter(
            &mut inner,
            Expr::BinaryOp {
                left: Box::new(Expr::Identifier(Ident::new(column))),
                op: BinaryOperator::Eq,
                right: Box::new(database),
            },
        );
    }
    let filter = if cursor.take_word("LIKE") {
        let pattern = cursor.string()?;
        Some(Expr::Like {
            negated: false,
            expr: Box::new(Expr::Identifier(Ident::with_quote('`', like))),
            pattern: Box::new(Expr::Value(AstValue::String(pattern.into()))),
            fold: false,
            escape: None,
        })
    } else if cursor.take_word("WHERE") {
        let from = cursor.at;
        cursor.skip_until(|cursor| cursor.peek() == Some(Tk::Semicolon));
        let (start, end) = cursor.span(from);
        Some(crate::dialect::mysql::statement::parse_scalar_expression(
            &sql[start..end],
            modes,
        )?)
    } else {
        None
    };
    finish(&mut cursor)?;
    let Some(filter) = filter else {
        let SetExpr::Select(select) = inner.body.as_mut() else {
            return Err(DbError::Internal("a listing is a SELECT".into()));
        };
        for item in &mut select.projection {
            // Double quotes keep the spelling of the heading.
            if let SelectItem::ExprWithAlias { alias, .. } = item {
                alias.quote_style = Some('"');
            }
        }
        return Ok(Some(Show::Listing(Box::new(inner))));
    };
    // The condition reads the columns under the names the listing shows, which
    // are found like any other name; the headings are then spelled again.
    let mut outer = crate::dialect::mysql::statement::parse_select_query(
        "SELECT * FROM (SELECT 1) AS `listing`",
        SqlModes::DEFAULT,
    )?;
    if let (SetExpr::Select(select), SetExpr::Select(listed)) =
        (outer.body.as_mut(), inner.body.as_ref())
    {
        select.projection = listed
            .projection
            .iter()
            .filter_map(|item| match item {
                SelectItem::ExprWithAlias { alias, .. } => Some(SelectItem::ExprWithAlias {
                    expr: Expr::Identifier(Ident::new(alias.value.clone())),
                    alias: Ident::with_quote('"', alias.value.clone()),
                }),
                _ => None,
            })
            .collect();
    }
    if let SetExpr::Select(select) = outer.body.as_mut()
        && let Some(from) = select.from.first_mut()
        && let trixdb_syntax::ast::TableFactor::Derived { subquery, .. } = &mut from.relation
    {
        **subquery = inner;
    }
    set_filter(&mut outer, filter);
    Ok(Some(Show::Listing(Box::new(outer))))
}

fn show_filter(cursor: &mut Cursor<'_>, modes: SqlModes) -> Result<Option<ShowFilter>, DbError> {
    if cursor.take_word("LIKE") {
        let pattern = cursor.string()?;
        return Ok(Some(ShowFilter::Like(pattern)));
    }
    if cursor.take_word("WHERE") {
        let from = cursor.at;
        cursor.skip_until(|cursor| cursor.peek() == Some(Tk::Semicolon));
        let (start, end) = cursor.span(from);
        let expr = crate::dialect::mysql::statement::parse_scalar_expression(
            &cursor.text[start..end],
            modes,
        )?;
        return Ok(Some(ShowFilter::Where(Box::new(expr))));
    }
    Ok(None)
}

fn finish(cursor: &mut Cursor<'_>) -> Result<(), DbError> {
    cursor.take(Tk::Semicolon);
    if cursor.done() {
        Ok(())
    } else {
        Err(cursor.error())
    }
}

/// The columns of `SHOW CREATE` for a kind of unit.
pub fn create_columns(kind: ProgramUnitKind) -> Vec<ColumnMeta> {
    let text =
        |name: &str, nullable| ColumnMeta::new(name, DataType::Varchar { max_len: None }, nullable);
    let encoding = [
        text("character_set_client", false),
        text("collation_connection", false),
        text("Database Collation", false),
    ];
    let mut columns = match kind {
        ProgramUnitKind::Trigger => vec![
            text("Trigger", false),
            text("sql_mode", false),
            text("SQL Original Statement", true),
        ],
        ProgramUnitKind::Event => vec![
            text("Event", false),
            text("sql_mode", false),
            text("time_zone", false),
            text("Create Event", false),
        ],
        ProgramUnitKind::Function => vec![
            text("Function", false),
            text("sql_mode", false),
            text("Create Function", true),
        ],
        _ => vec![
            text("Procedure", false),
            text("sql_mode", false),
            text("Create Procedure", true),
        ],
    };
    columns.extend(encoding);
    if kind == ProgramUnitKind::Trigger {
        columns.push(ColumnMeta::new("Created", DataType::timestamp(), false));
    }
    columns
}

/// The row of `SHOW CREATE`, or its failure when the unit does not exist.
pub fn create_row(
    catalog: &CatalogState,
    unit: Option<&ProgramUnitDef>,
    kind: ProgramUnitKind,
    name: &[String],
    time_zone_minutes: i16,
) -> Result<Row, DbError> {
    let own = name.last().map_or("", String::as_str);
    let found = unit.and_then(|unit| Some((unit, definition_of(unit)?)));
    let Some((unit, definition)) = found else {
        return Err(match kind {
            ProgramUnitKind::Trigger => DbError::DropTargetMissing {
                kind: trixdb_core::ObjectKind::Trigger,
                name: own.to_string(),
            },
            ProgramUnitKind::Event => raise::unknown_event(own),
            ProgramUnitKind::Function => raise::does_not_exist("FUNCTION", own),
            _ => raise::does_not_exist("PROCEDURE", own),
        });
    };
    let v = |text: &str| Value::Varchar(text.to_string());
    let written = Written::of(unit);
    // A renamed table shows under its name of today.
    let text = match (&unit.attributes.table, &definition.definer) {
        (Some((schema, table)), Some(definer)) => match catalog.table(schema, table) {
            Some(table) => definition.trigger_text(definer, table.display_spelling()),
            None => unit.source.clone(),
        },
        _ => unit.source.clone(),
    };
    let mut row = vec![v(definition.own_name()), v(&written.sql_mode)];
    if let Some(event) = unit.attributes.event.as_deref() {
        row.push(v(&event.time_zone));
    }
    row.push(Value::Varchar(text));
    row.extend(written.encoding());
    if kind == ProgramUnitKind::Trigger {
        let local = unit.attributes.created + i64::from(time_zone_minutes) * 60_000_000;
        row.push(Value::Timestamp(local - local.rem_euclid(10_000)));
    }
    Ok(Row::new(row))
}

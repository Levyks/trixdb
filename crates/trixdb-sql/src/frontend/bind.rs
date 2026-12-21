//! Lexical bind-parameter layout.
//!
//! Every placeholder occurrence in a statement receives its slot here, once,
//! in the order of the text, before the planner visits any expression. Join
//! pushdown, projection pruning, binder cloning, statement reuse and constant
//! folding can duplicate or reorder expressions; none of that can change a
//! slot, because slots are a pure function of the SQL text.
//!
//! The parser counts the placeholders it reads, and the tree names each by
//! that number ([`trixdb_syntax::ast::Value::Bind`]). How occurrences are
//! numbered is a rule of the frontend that reads the statement.

use trixdb_core::DbError;
use trixdb_syntax::ast::Span;
use trixdb_syntax::{Dialect, Parser, Tk};

pub use trixdb_compiler_port::bind::{
    BindInputs, BindLabel, BindLayout, MAX_BIND_SLOTS, Occurrence,
};

/// The slot of every occurrence, in lexical order.
pub type NumberBinds = fn(&[BindLabel]) -> Result<Vec<u32>, DbError>;

/// Slot bookkeeping shared by the frontends' numbering rules.
#[derive(Debug, Default)]
pub struct SlotAllocator {
    reserved: Vec<bool>,
    next_free: u32,
}

impl SlotAllocator {
    /// Keep the zero-based `slot` out of [`SlotAllocator::take_free`].
    pub fn reserve(&mut self, slot: u32) {
        if self.reserved.len() <= slot as usize {
            self.reserved.resize(slot as usize + 1, false);
        }
        self.reserved[slot as usize] = true;
    }

    /// The lowest slot no earlier occurrence holds.
    pub fn take_free(&mut self) -> Result<u32, DbError> {
        loop {
            if self.next_free >= MAX_BIND_SLOTS {
                return Err(DbError::Syntax(format!(
                    "statement exceeds the maximum of {MAX_BIND_SLOTS} bind slots"
                )));
            }
            let slot = self.next_free;
            self.next_free += 1;
            if !self.reserved.get(slot as usize).copied().unwrap_or(false) {
                self.reserve(slot);
                return Ok(slot);
            }
        }
    }
}

/// The layout of what `parser` read, whose placeholders it hands over.
pub fn layout_of(parser: &mut Parser<'_>, number: NumberBinds) -> Result<BindLayout, DbError> {
    layout(parser.sql(), &parser.take_binds(), number)
}

/// The layout of the placeholders at `places` in `sql`.
pub fn layout(sql: &str, places: &[Span], number: NumberBinds) -> Result<BindLayout, DbError> {
    if places.is_empty() {
        return Ok(BindLayout::default());
    }
    let labels: Vec<BindLabel> = places
        .iter()
        .map(|place| label(place.text(sql)))
        .collect::<Result<_, _>>()?;
    let slots = number(&labels)?;
    let arity = slots.iter().max().map_or(0, |slot| *slot as usize + 1);
    let occurrences = labels
        .into_iter()
        .zip(slots)
        .zip(places)
        .enumerate()
        .map(|(id, ((label, slot), place))| Occurrence {
            id: id as u32,
            slot,
            label,
            byte_start: place.start as usize,
            byte_end: place.end as usize,
        })
        .collect();
    Ok(BindLayout {
        occurrences,
        arity,
        declared: Vec::new(),
        value_typed: false,
    })
}

fn label(written: &str) -> Result<BindLabel, DbError> {
    let named = |spelling: String, quoted| Ok(BindLabel::Named { spelling, quoted });
    if written == "?" {
        return Ok(BindLabel::Anonymous);
    }
    if written == "$" {
        return Err(DbError::Syntax(
            "unsupported empty dollar placeholder".into(),
        ));
    }
    match written.strip_prefix(':') {
        Some(name) if name.starts_with('"') => named(name.replace("\"\"", "\""), true),
        Some(name) if name.starts_with(|c: char| c.is_ascii_digit()) => match name.parse() {
            Ok(number) => Ok(BindLabel::Numbered(number)),
            Err(_) => Err(DbError::Syntax(format!(
                "bind `{written}` exceeds the maximum of {MAX_BIND_SLOTS} slots"
            ))),
        },
        Some(name) => named(name.to_uppercase(), false),
        None => named(written.to_string(), false),
    }
}

/// Refuse client text that spells a name the engine gives to what it adds to a
/// tree itself: accepted, it would be read as the engine's own.
pub fn reject_reserved_names(parser: &Parser<'_>) -> Result<(), DbError> {
    let sql = parser.sql();
    if !sql
        .as_bytes()
        .windows(4)
        .any(|window| window.eq_ignore_ascii_case(b"TRIX"))
        && !sql.contains("__NEW_ROW")
    {
        return Ok(());
    }
    for token in parser.tokens() {
        let text = parser.text(*token);
        let quoted = token.kind == Tk::QuotedName;
        if !quoted && token.kind != Tk::Word {
            continue;
        }
        let name = text
            .trim_matches(|c| quoted && matches!(c, '"' | '`'))
            .to_ascii_uppercase();
        if ["TRIXDB$", "TRIX$", "__TRIXDB_"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
            || name == "__NEW_ROW"
        {
            return Err(DbError::Syntax(format!("`{text}` is a reserved name")));
        }
    }
    Ok(())
}

/// Where in a stored definition's SQL a bind failure points: the first token
/// spelling the missing table or column, else the whole text.
pub fn source_span(sql: &str, dialect: Dialect, error: &DbError) -> trixdb_core::Span {
    let whole = trixdb_core::Span {
        start: 0,
        end: u32::try_from(sql.len()).unwrap_or(u32::MAX),
    };
    let missing = match error {
        DbError::ColumnNotFound(name) | DbError::TableNotFound(name) => {
            name.rsplit('.').next().unwrap_or(name)
        }
        _ => return whole,
    };
    let Ok(tokens) = trixdb_syntax::lexer::lex(sql, dialect) else {
        return whole;
    };
    tokens
        .iter()
        .find(|token| match token.kind {
            Tk::Word => token.is_word(sql, missing),
            Tk::QuotedName => trixdb_syntax::lexer::decode(sql, **token, dialect)
                .is_ok_and(|name| name.eq_ignore_ascii_case(missing)),
            _ => false,
        })
        .map_or(whole, |token| trixdb_core::Span {
            start: token.start,
            end: token.end,
        })
}

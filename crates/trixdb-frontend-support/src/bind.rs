//! Lexical bind-parameter layout.
//!
//! Every placeholder occurrence in a statement receives its slot here, once,
//! from the token stream, before the planner visits any expression. Join
//! pushdown, projection pruning, binder cloning, statement reuse and constant
//! folding can duplicate or reorder expressions — none of that can change a
//! slot, because slots are a pure function of the SQL text.
//!
//! Which spellings are placeholders and how occurrences are numbered are rules
//! of the frontend that reads the statement, passed in as [`BindRules`].
//!
//! Occurrences carry an internal id embedded in the rewritten token stream as
//! a placeholder token whose spelling no user input can produce: the tokenizer
//! only ever generates placeholder tokens starting with `?` or `$`, never with
//! the control prefix used here.

use sqlparser::dialect::Dialect as SqlpDialect;
use sqlparser::tokenizer::{Location, Span, Token, TokenWithSpan, Tokenizer};
use trixdb_core::DbError;

/// Maximum number of bind slots in one statement.
pub const MAX_BIND_SLOTS: u32 = 65_535;

/// Prefix of internal occurrence placeholder tokens. User input cannot
/// produce a placeholder token with this spelling through `?` or `$` forms,
/// and Oracle colon syntax is never tokenized as a placeholder at all.
const OCCURRENCE_PREFIX: char = '\u{1}';

/// What the user typed for one occurrence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BindLabel {
    /// Explicit numeric Oracle bind `:N` (one-based as written).
    Numbered(u32),
    /// Named bind. Quoted names keep their exact spelling; unquoted names
    /// are folded to uppercase at scan time, so the stored spelling is the
    /// comparison key already.
    Named { spelling: String, quoted: bool },
    /// Anonymous `?`.
    Anonymous,
}

/// One lexical occurrence of a placeholder in the statement text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Occurrence {
    /// Internal occurrence id, independent of SQL spelling.
    pub id: u32,
    /// Zero-based bind slot this occurrence reads.
    pub slot: u32,
    pub label: BindLabel,
    /// Byte range in the tokenized statement text.
    pub byte_start: usize,
    pub byte_end: usize,
}

/// Slot assignment for one statement. Immutable once parsed.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BindLayout {
    pub occurrences: Vec<Occurrence>,
    /// Number of values a caller must supply: one past the largest slot.
    pub arity: usize,
    /// Types the caller declared, by slot, for one typed preparation or
    /// execution (G19.A); empty otherwise. The binder reads placeholders under
    /// them, so every expression over a bind is typed from them.
    pub declared: Vec<Option<trixdb_core::DataType>>,
}

impl BindLayout {
    /// The shared empty layout for contexts where binds are forbidden, e.g.
    /// evaluating stored view or default definitions. Any placeholder
    /// occurrence lookup against it fails, which is the correct rejection.
    pub fn empty() -> &'static BindLayout {
        static EMPTY: BindLayout = BindLayout {
            occurrences: Vec::new(),
            arity: 0,
            declared: Vec::new(),
        };
        &EMPTY
    }

    /// The type the caller declared for `slot`.
    pub fn declared_type(&self, slot: usize) -> Option<&trixdb_core::DataType> {
        self.declared.get(slot).and_then(Option::as_ref)
    }

    /// Look up an occurrence by its internal id.
    pub fn occurrence(&self, id: u32) -> Option<&Occurrence> {
        // Ids are assigned in lexical order, so the id is normally the
        // position; a linear search per placeholder is quadratic in the
        // statement's bind count.
        self.occurrences
            .get(id as usize)
            .filter(|occ| occ.id == id)
            .or_else(|| self.occurrences.iter().find(|occ| occ.id == id))
    }

    /// Decode the internal occurrence id from a placeholder string produced by
    /// the rewritten token stream. Returns `None` for any other spelling,
    /// which cannot occur in a correctly rewritten stream.
    pub fn decode_internal(text: &str) -> Option<u32> {
        let rest = text.strip_prefix(OCCURRENCE_PREFIX)?;
        rest.parse::<u32>().ok()
    }

    fn internal_spelling(id: u32) -> String {
        format!("{OCCURRENCE_PREFIX}{id}")
    }
}

/// Maps 1-based line/character-column locations to byte offsets. Columns are
/// Unicode scalar values as counted by the sqlparser tokenizer; CRLF is a
/// single line terminator.
#[derive(Debug)]
pub struct LineIndex {
    /// Byte offset of the first byte of each 1-based line.
    line_starts: Vec<usize>,
    text_len: usize,
}

impl LineIndex {
    pub fn new(sql: &str) -> Self {
        let mut line_starts = vec![0];
        let bytes = sql.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'\n' {
                line_starts.push(i + 1);
            }
            i += 1;
        }
        Self {
            line_starts,
            text_len: sql.len(),
        }
    }

    /// Byte offset of a 1-based line/column location, or `None` when the
    /// location is outside the text.
    pub fn byte_offset(&self, sql: &str, location: Location) -> Option<usize> {
        if location.line == 0 || location.column == 0 {
            return None;
        }
        let line_start = *self.line_starts.get(location.line as usize - 1)?;
        let line_text = sql.get(line_start..)?;
        let mut chars_seen = 0u64;
        for (byte_in_line, ch) in line_text.char_indices() {
            if chars_seen == location.column - 1 {
                return Some(line_start + byte_in_line);
            }
            if ch == '\n' {
                break;
            }
            chars_seen += 1;
        }
        // A location one past the final character of the line is valid as an
        // exclusive end.
        if chars_seen == location.column - 1 {
            let line_end = line_text
                .find('\n')
                .map(|idx| line_start + idx)
                .unwrap_or(self.text_len);
            return Some(line_end);
        }
        None
    }
}

/// Raw placeholder candidate found in the token stream, before slot
/// assignment.
#[derive(Debug)]
struct RawOccurrence {
    label: BindLabel,
    byte_start: usize,
    byte_end: usize,
}

/// The placeholder spellings a frontend reads and how it numbers them.
/// `?` is read by every frontend.
#[derive(Debug, Clone, Copy)]
pub struct BindRules {
    /// `:N` and `:name`.
    pub colon: bool,
    /// `$name`.
    pub dollar: bool,
    /// The slot of every occurrence, in lexical order.
    pub number: fn(&[RawLabel]) -> Result<Vec<u32>, DbError>,
}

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

/// A placeholder as written, before slot assignment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawLabel {
    Numbered(u32),
    Named { key: String, quoted: bool },
    Anonymous,
}

/// Bind values paired with the lexical layout they resolve against. The two
/// travel together through execution so no path can resolve values against
/// the wrong statement's slots.
#[derive(Debug, Clone, Copy)]
pub struct BindInputs<'a> {
    pub values: &'a [trixdb_core::Value],
    pub layout: &'a BindLayout,
}

impl<'a> BindInputs<'a> {
    pub fn new(values: &'a [trixdb_core::Value], layout: &'a BindLayout) -> Self {
        Self { values, layout }
    }
}

/// Outcome of scanning and rewriting one statement's token stream.
pub struct ScannedStatement {
    /// Token stream with every recognized placeholder replaced by an internal
    /// occurrence token. Ready for `Parser::with_tokens_with_locations`.
    pub tokens: Vec<TokenWithSpan>,
    pub layout: BindLayout,
}

/// Tokenize `sql` with the frontend's `grammar`, recognize placeholder
/// occurrences and rewrite the token stream so every occurrence is a single
/// placeholder token carrying its internal id. Byte ranges refer to `sql` as
/// passed here.
pub fn scan_statement(
    sql: &str,
    grammar: &dyn SqlpDialect,
    rules: &BindRules,
) -> Result<ScannedStatement, DbError> {
    scan_tokens(sql, tokenize(sql, grammar)?, rules)
}

fn tokenize(sql: &str, grammar: &dyn SqlpDialect) -> Result<Vec<TokenWithSpan>, DbError> {
    Tokenizer::new(grammar, sql)
        .tokenize_with_location()
        .map_err(|error| DbError::Syntax(error.to_string()))
}

/// Separated from [`scan_statement`] for tests: scan an already-tokenized
/// stream. `sql` must be the exact text the tokens were produced from.
pub fn scan_tokens(
    sql: &str,
    tokens: Vec<TokenWithSpan>,
    rules: &BindRules,
) -> Result<ScannedStatement, DbError> {
    let index = LineIndex::new(sql);
    let byte_of = |location: Location| -> Option<usize> { index.byte_offset(sql, location) };

    // First pass: collect raw occurrences in lexical order. Colon tokens only
    // form a bind when the immediately following bytes are a number or word
    // token with no gap.
    let mut raw: Vec<RawOccurrence> = Vec::new();
    let mut consume: Vec<(usize, usize)> = Vec::new(); // token-index ranges to replace
    let mut i = 0usize;
    while i < tokens.len() {
        let tws = &tokens[i];
        match &tws.token {
            Token::Placeholder(text) => {
                let start = byte_of(tws.span.start).ok_or_else(|| {
                    DbError::Internal("placeholder token outside statement text".into())
                })?;
                let end = byte_of(tws.span.end).ok_or_else(|| {
                    DbError::Internal("placeholder token outside statement text".into())
                })?;
                if text == "?" {
                    raw.push(RawOccurrence {
                        label: BindLabel::Anonymous,
                        byte_start: start,
                        byte_end: end,
                    });
                    consume.push((i, i));
                } else if let Some(name) = text.strip_prefix('$').filter(|_| rules.dollar) {
                    if name.is_empty() {
                        return Err(DbError::Syntax(
                            "unsupported empty dollar placeholder".into(),
                        ));
                    }
                    raw.push(RawOccurrence {
                        label: BindLabel::Named {
                            spelling: format!("${name}"),
                            quoted: false,
                        },
                        byte_start: start,
                        byte_end: end,
                    });
                    consume.push((i, i));
                } else {
                    return Err(DbError::Syntax(format!(
                        "unsupported bind placeholder `{text}`"
                    )));
                }
            }
            Token::Colon if rules.colon => {
                let colon_start = byte_of(tws.span.start).ok_or_else(|| {
                    DbError::Internal("colon token outside statement text".into())
                })?;
                let colon_end = byte_of(tws.span.end).ok_or_else(|| {
                    DbError::Internal("colon token outside statement text".into())
                })?;
                // The follower must start exactly where the colon ends: any
                // whitespace or comment in between means this is not a bind.
                if let Some(follower) = tokens.get(i + 1) {
                    let follower_start = byte_of(follower.span.start);
                    let follower_end = byte_of(follower.span.end);
                    if follower_start == Some(colon_end) {
                        let label = match &follower.token {
                            Token::Number(text, _) => {
                                match text.parse::<u32>() {
                                    Ok(number) => Some((BindLabel::Numbered(number), true)),
                                    Err(_) => None, // e.g. `1.5` — not a bind
                                }
                            }
                            Token::Word(word) => {
                                let quoted = word.quote_style.is_some();
                                let spelling = if quoted {
                                    word.value.clone()
                                } else {
                                    word.value.to_uppercase()
                                };
                                Some((
                                    BindLabel::Named {
                                        spelling: if quoted {
                                            format!("\"{spelling}\"")
                                        } else {
                                            spelling
                                        },
                                        quoted,
                                    },
                                    true,
                                ))
                            }
                            _ => None,
                        };
                        if let Some((label, true)) = label {
                            // Pure integers only: `Number` tokens containing
                            // a fraction or exponent are not valid positions.
                            let valid = match &label {
                                BindLabel::Numbered(_) => {
                                    matches!(&follower.token, Token::Number(text, _) if text.chars().all(|c| c.is_ascii_digit()))
                                }
                                _ => true,
                            };
                            if valid {
                                let end = follower_end.ok_or_else(|| {
                                    DbError::Internal("bind follower outside statement text".into())
                                })?;
                                raw.push(RawOccurrence {
                                    label,
                                    byte_start: colon_start,
                                    byte_end: end,
                                });
                                consume.push((i, i + 1));
                                i += 2;
                                continue;
                            }
                        }
                    }
                }
                // Not a bind: leave the colon token untouched. In the
                // supported subset the parser will reject it, which is the
                // correct outcome for unsupported syntax.
            }
            _ => {}
        }
        i += 1;
    }

    // Slot assignment over the lexical sequence.
    let labels: Vec<RawLabel> = raw
        .iter()
        .map(|occ| match &occ.label {
            BindLabel::Numbered(n) => RawLabel::Numbered(*n),
            BindLabel::Named { spelling, quoted } => RawLabel::Named {
                key: spelling.clone(),
                quoted: *quoted,
            },
            BindLabel::Anonymous => RawLabel::Anonymous,
        })
        .collect();
    let slots = (rules.number)(&labels)?;

    let mut occurrences = Vec::with_capacity(raw.len());
    let mut arity = 0usize;
    for (index, (occ, slot)) in raw.into_iter().zip(slots).enumerate() {
        arity = arity.max(slot as usize + 1);
        occurrences.push(Occurrence {
            id: index as u32,
            slot,
            label: occ.label,
            byte_start: occ.byte_start,
            byte_end: occ.byte_end,
        });
    }

    // Second pass: rebuild the token stream, collapsing each occurrence into
    // one internal placeholder token spanning the original bytes.
    let mut out: Vec<TokenWithSpan> = Vec::with_capacity(tokens.len());
    let mut consumed_until = 0usize;
    for (occurrence_index, (start_token, end_token)) in consume.iter().enumerate() {
        for token in tokens.iter().take(*start_token).skip(consumed_until) {
            out.push(token.clone());
        }
        let span = Span::new(tokens[*start_token].span.start, tokens[*end_token].span.end);
        out.push(TokenWithSpan::new(
            Token::Placeholder(BindLayout::internal_spelling(occurrence_index as u32)),
            span,
        ));
        consumed_until = end_token + 1;
    }
    for token in tokens.iter().skip(consumed_until) {
        out.push(token.clone());
    }

    Ok(ScannedStatement {
        tokens: out,
        layout: BindLayout {
            occurrences,
            arity,
            declared: Vec::new(),
        },
    })
}

/// Refuse client text that spells a name the grammar passes add for themselves:
/// accepted, it would be read as the engine's own marker.
pub fn reject_reserved_markers(sql: &str, grammar: &dyn SqlpDialect) -> Result<(), DbError> {
    if !sql
        .as_bytes()
        .windows(4)
        .any(|window| window.eq_ignore_ascii_case(b"TRIX"))
        && !sql.contains("__NEW_ROW")
    {
        return Ok(());
    }
    for token in tokenize(sql, grammar)? {
        let reserved = match &token.token {
            Token::Word(word) => {
                let name = word.value.to_ascii_uppercase();
                ["TRIXDB$", "TRIX$", "__TRIXDB_"]
                    .iter()
                    .any(|prefix| name.starts_with(prefix))
                    || name == "__NEW_ROW"
            }
            Token::SingleQuotedString(text) => text.starts_with(trixdb_ir::json_spec::MARK),
            _ => false,
        };
        if reserved {
            return Err(DbError::Syntax(format!(
                "`{}` is a reserved name",
                token.token
            )));
        }
    }
    Ok(())
}

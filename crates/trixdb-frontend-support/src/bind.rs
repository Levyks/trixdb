//! Lexical bind-parameter layout.
//!
//! Every placeholder occurrence in a statement receives its slot here, once,
//! from the token stream, before the planner visits any expression. Join
//! pushdown, projection pruning, binder cloning, statement reuse and constant
//! folding can duplicate or reorder expressions — none of that can change a
//! slot, because slots are a pure function of the SQL text.
//!
//! Slot assignment rules (roadmap D2):
//!
//! - Oracle `:N` is explicit: `:1` = slot 0, `:2` = slot 1, even when the
//!   numbers appear out of order. Sparse numbering is legal and requires the
//!   caller to supply a slice through the largest slot.
//! - `:0`, numeric overflow and more than 65,535 slots are rejected.
//! - Named binds (`:name`, `$name`) reuse the slot of the first lexical
//!   occurrence of the same name. Unquoted names fold case; quoted names
//!   preserve it.
//! - `?` receives one new slot per occurrence.
//! - Explicit numeric positions are reserved first; names and anonymous
//!   occurrences then take free slots in left-to-right order.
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

/// Assign slots to lexical occurrences per the rules in the module docs.
/// Exposed for direct unit testing independent of the tokenizer.
pub fn assign_slots(raw: &[RawOccurrence2]) -> Result<Vec<u32>, DbError> {
    let mut reserved: Vec<bool> = vec![];
    let mut numbered_slot = std::collections::HashMap::new();
    // Pass 1: reserve explicit numeric positions.
    for item in raw {
        if let RawLabel::Numbered(number) = &item.label {
            if *number == 0 {
                return Err(DbError::Syntax(
                    "bind `:0` is invalid: Oracle bind positions are one-based".into(),
                ));
            }
            if *number > MAX_BIND_SLOTS {
                return Err(DbError::Syntax(format!(
                    "bind `:{number}` exceeds the maximum of {MAX_BIND_SLOTS} slots"
                )));
            }
            let slot = number - 1;
            numbered_slot.insert(*number, slot);
            if reserved.len() <= slot as usize {
                reserved.resize(slot as usize + 1, false);
            }
            reserved[slot as usize] = true;
        }
    }
    // Pass 2: names and anonymous occurrences take free slots left-to-right.
    let mut slots = Vec::with_capacity(raw.len());
    let mut named_slots: std::collections::HashMap<(String, bool), u32> =
        std::collections::HashMap::new();
    let mut next_free = 0u32;
    let take_free = |reserved: &mut Vec<bool>, next_free: &mut u32| -> Result<u32, DbError> {
        loop {
            if *next_free >= MAX_BIND_SLOTS {
                return Err(DbError::Syntax(format!(
                    "statement exceeds the maximum of {MAX_BIND_SLOTS} bind slots"
                )));
            }
            let taken = reserved.get(*next_free as usize).copied().unwrap_or(false);
            if !taken {
                if reserved.len() <= *next_free as usize {
                    reserved.resize(*next_free as usize + 1, false);
                }
                reserved[*next_free as usize] = true;
                let slot = *next_free;
                *next_free += 1;
                return Ok(slot);
            }
            *next_free += 1;
        }
    };
    for item in raw {
        let slot = match &item.label {
            RawLabel::Numbered(number) => numbered_slot[number],
            RawLabel::Named { key, quoted } => {
                let map_key = (key.clone(), *quoted);
                if let Some(slot) = named_slots.get(&map_key) {
                    *slot
                } else {
                    let slot = take_free(&mut reserved, &mut next_free)?;
                    named_slots.insert(map_key, slot);
                    slot
                }
            }
            RawLabel::Anonymous => take_free(&mut reserved, &mut next_free)?,
        };
        slots.push(slot);
    }
    Ok(slots)
}

/// Tokenizer-independent occurrence description used by [`assign_slots`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawOccurrence2 {
    pub label: RawLabel,
}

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
pub fn scan_statement(sql: &str, grammar: &dyn SqlpDialect) -> Result<ScannedStatement, DbError> {
    let tokens = Tokenizer::new(grammar, sql)
        .tokenize_with_location()
        .map_err(|error| DbError::Syntax(error.to_string()))?;
    scan_tokens(sql, tokens)
}

/// Separated from [`scan_statement`] for tests: scan an already-tokenized
/// stream. `sql` must be the exact text the tokens were produced from.
pub fn scan_tokens(sql: &str, tokens: Vec<TokenWithSpan>) -> Result<ScannedStatement, DbError> {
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
                } else if let Some(name) = text.strip_prefix('$') {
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
            Token::Colon => {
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
    let raw2: Vec<RawOccurrence2> = raw
        .iter()
        .map(|occ| RawOccurrence2 {
            label: match &occ.label {
                BindLabel::Numbered(n) => RawLabel::Numbered(*n),
                BindLabel::Named { spelling, quoted } => RawLabel::Named {
                    key: spelling.clone(),
                    quoted: *quoted,
                },
                BindLabel::Anonymous => RawLabel::Anonymous,
            },
        })
        .collect();
    let slots = assign_slots(&raw2)?;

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
    for token in scan_statement(sql, grammar)?.tokens {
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

#[cfg(test)]
mod tests {
    use super::*;
    use sqlparser::dialect::OracleDialect;

    fn slots_for(sql: &str) -> Vec<(u32, String)> {
        let scanned = scan_statement(sql, &OracleDialect {}).unwrap();
        scanned
            .layout
            .occurrences
            .iter()
            .map(|occ| (occ.slot, sql[occ.byte_start..occ.byte_end].to_string()))
            .collect()
    }

    #[test]
    fn anonymous_slots_are_lexical_not_visitation_order() {
        let slots = slots_for("SELECT ? AS x FROM items WHERE id = ?");
        assert_eq!(
            slots,
            vec![(0, "?".to_string()), (1, "?".to_string())],
            "projection placeholder is occurrence 0 regardless of binder visitation"
        );
    }

    #[test]
    fn numbered_binds_keep_explicit_positions_even_reversed() {
        let slots = slots_for("SELECT :2,:1,:2 FROM dual");
        assert_eq!(
            slots,
            vec![
                (1, ":2".to_string()),
                (0, ":1".to_string()),
                (1, ":2".to_string())
            ]
        );
    }

    #[test]
    fn repeated_names_share_one_slot_case_folded() {
        let slots = slots_for("SELECT :x,:X,:x FROM items WHERE id = :id");
        assert_eq!(slots[0].0, slots[1].0);
        assert_eq!(slots[0].0, slots[2].0);
        assert_ne!(slots[0].0, slots[3].0);
    }

    #[test]
    fn numbered_positions_are_reserved_before_anonymous() {
        // `:2` reserves slot 1 even though it appears textually after `?`.
        let scanned = scan_statement("SELECT ? , :2 FROM dual", &OracleDialect {}).unwrap();
        let slots: Vec<u32> = scanned.layout.occurrences.iter().map(|o| o.slot).collect();
        assert_eq!(slots, vec![0, 1]);
        // And in reversed order the same holds.
        let scanned = scan_statement("SELECT :2 , ? FROM dual", &OracleDialect {}).unwrap();
        let slots: Vec<u32> = scanned.layout.occurrences.iter().map(|o| o.slot).collect();
        assert_eq!(slots, vec![1, 0]);
        assert_eq!(scanned.layout.arity, 2);
    }

    #[test]
    fn sparse_numbering_extends_arity_through_largest_slot() {
        let scanned = scan_statement("SELECT :5 FROM dual", &OracleDialect {}).unwrap();
        assert_eq!(scanned.layout.arity, 5);
        assert_eq!(scanned.layout.occurrences[0].slot, 4);
    }

    #[test]
    fn zero_and_overflow_positions_are_rejected() {
        assert!(scan_statement("SELECT :0 FROM dual", &OracleDialect {}).is_err());
        let overflow = format!("SELECT :{} FROM dual", MAX_BIND_SLOTS + 1);
        assert!(scan_statement(&overflow, &OracleDialect {}).is_err());
    }

    #[test]
    fn question_marks_in_strings_and_comments_are_not_binds() {
        let scanned = scan_statement(
            "SELECT '?' AS s, ? FROM items /* ? */ WHERE id = ?",
            &OracleDialect {},
        )
        .unwrap();
        assert_eq!(scanned.layout.arity, 2);
    }

    fn sql_for_test() -> &'static str {
        "SELECT '?' AS s, ? FROM items /* ? */ WHERE id = ?"
    }

    #[test]
    fn question_marks_in_strings_byte_ranges_are_exact() {
        let sql = sql_for_test();
        let scanned = scan_statement(sql, &OracleDialect {}).unwrap();
        assert_eq!(scanned.layout.occurrences.len(), 2);
        for occ in &scanned.layout.occurrences {
            assert_eq!(&sql[occ.byte_start..occ.byte_end], "?");
        }
    }

    #[test]
    fn non_ascii_before_bind_maps_correct_byte_range() {
        let sql = "SELECT 'héllo' , :x FROM dual";
        let scanned = scan_statement(sql, &OracleDialect {}).unwrap();
        assert_eq!(scanned.layout.occurrences.len(), 1);
        let occ = &scanned.layout.occurrences[0];
        assert_eq!(&sql[occ.byte_start..occ.byte_end], ":x");
    }

    #[test]
    fn crlf_lines_map_correct_byte_range() {
        let sql = "SELECT 1\r\nFROM dual\r\nWHERE x = :v";
        let scanned = scan_statement(sql, &OracleDialect {}).unwrap();
        assert_eq!(scanned.layout.occurrences.len(), 1);
        let occ = &scanned.layout.occurrences[0];
        assert_eq!(&sql[occ.byte_start..occ.byte_end], ":v");
    }

    #[test]
    fn decimal_number_after_colon_is_not_a_bind() {
        // `:1.5` must not become slot 0 plus debris; the colon stays and the
        // parser will reject it, which is correct for unsupported syntax.
        let scanned = scan_statement("SELECT :1.5 FROM dual", &OracleDialect {}).unwrap();
        assert!(scanned.layout.occurrences.is_empty());
    }

    #[test]
    fn user_input_cannot_inject_internal_ids() {
        // The internal spelling starts with a control character. No `?` or
        // `$` placeholder can carry it, and colon syntax is never tokenized
        // as a placeholder at all, so nothing the user types collides.
        for sql in [
            "SELECT ? FROM dual",
            "SELECT $1 FROM dual",
            "SELECT :x FROM dual",
        ] {
            let scanned = scan_statement(sql, &OracleDialect {}).unwrap();
            for occ in &scanned.layout.occurrences {
                let spelling = BindLayout::internal_spelling(occ.id);
                assert!(spelling.starts_with('\u{1}'));
            }
        }
    }
}

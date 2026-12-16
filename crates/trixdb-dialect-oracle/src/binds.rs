//! Oracle bind numbering: `:N` is an explicit one-based position, a name
//! shares the slot of its first occurrence, and names and `?` take the free
//! slots from left to right. Sparse numbering is legal.

use std::collections::HashMap;

use trixdb_core::DbError;
use trixdb_frontend_support::bind::{BindRules, MAX_BIND_SLOTS, RawLabel, SlotAllocator};

/// The placeholders Oracle statements spell.
pub const RULES: BindRules = BindRules {
    colon: true,
    dollar: true,
    number,
};

fn number(labels: &[RawLabel]) -> Result<Vec<u32>, DbError> {
    let mut slots = SlotAllocator::default();
    // Explicit positions are reserved before anything takes a free slot.
    for label in labels {
        if let RawLabel::Numbered(number) = label {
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
            slots.reserve(number - 1);
        }
    }
    let mut named: HashMap<(&str, bool), u32> = HashMap::new();
    labels
        .iter()
        .map(|label| match label {
            RawLabel::Numbered(number) => Ok(number - 1),
            RawLabel::Named { key, quoted } => match named.get(&(key.as_str(), *quoted)) {
                Some(slot) => Ok(*slot),
                None => {
                    let slot = slots.take_free()?;
                    named.insert((key, *quoted), slot);
                    Ok(slot)
                }
            },
            RawLabel::Anonymous => slots.take_free(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::RULES;
    use sqlparser::dialect::OracleDialect;
    use trixdb_frontend_support::bind::{
        BindLayout, MAX_BIND_SLOTS, ScannedStatement, scan_statement,
    };

    fn scan(sql: &str) -> Result<ScannedStatement, trixdb_core::DbError> {
        scan_statement(sql, &OracleDialect {}, &RULES)
    }

    fn slots_for(sql: &str) -> Vec<(u32, String)> {
        let scanned = scan(sql).unwrap();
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
        let scanned = scan("SELECT ? , :2 FROM dual").unwrap();
        let slots: Vec<u32> = scanned.layout.occurrences.iter().map(|o| o.slot).collect();
        assert_eq!(slots, vec![0, 1]);
        // And in reversed order the same holds.
        let scanned = scan("SELECT :2 , ? FROM dual").unwrap();
        let slots: Vec<u32> = scanned.layout.occurrences.iter().map(|o| o.slot).collect();
        assert_eq!(slots, vec![1, 0]);
        assert_eq!(scanned.layout.arity, 2);
    }

    #[test]
    fn sparse_numbering_extends_arity_through_largest_slot() {
        let scanned = scan("SELECT :5 FROM dual").unwrap();
        assert_eq!(scanned.layout.arity, 5);
        assert_eq!(scanned.layout.occurrences[0].slot, 4);
    }

    #[test]
    fn zero_and_overflow_positions_are_rejected() {
        assert!(scan("SELECT :0 FROM dual").is_err());
        let overflow = format!("SELECT :{} FROM dual", MAX_BIND_SLOTS + 1);
        assert!(scan(&overflow).is_err());
    }

    #[test]
    fn question_marks_in_strings_and_comments_are_not_binds() {
        let scanned = scan("SELECT '?' AS s, ? FROM items /* ? */ WHERE id = ?")
        .unwrap();
        assert_eq!(scanned.layout.arity, 2);
    }

    fn sql_for_test() -> &'static str {
        "SELECT '?' AS s, ? FROM items /* ? */ WHERE id = ?"
    }

    #[test]
    fn question_marks_in_strings_byte_ranges_are_exact() {
        let sql = sql_for_test();
        let scanned = scan(sql).unwrap();
        assert_eq!(scanned.layout.occurrences.len(), 2);
        for occ in &scanned.layout.occurrences {
            assert_eq!(&sql[occ.byte_start..occ.byte_end], "?");
        }
    }

    #[test]
    fn non_ascii_before_bind_maps_correct_byte_range() {
        let sql = "SELECT 'héllo' , :x FROM dual";
        let scanned = scan(sql).unwrap();
        assert_eq!(scanned.layout.occurrences.len(), 1);
        let occ = &scanned.layout.occurrences[0];
        assert_eq!(&sql[occ.byte_start..occ.byte_end], ":x");
    }

    #[test]
    fn crlf_lines_map_correct_byte_range() {
        let sql = "SELECT 1\r\nFROM dual\r\nWHERE x = :v";
        let scanned = scan(sql).unwrap();
        assert_eq!(scanned.layout.occurrences.len(), 1);
        let occ = &scanned.layout.occurrences[0];
        assert_eq!(&sql[occ.byte_start..occ.byte_end], ":v");
    }

    #[test]
    fn decimal_number_after_colon_is_not_a_bind() {
        // `:1.5` must not become slot 0 plus debris; the colon stays and the
        // parser will reject it, which is correct for unsupported syntax.
        let scanned = scan("SELECT :1.5 FROM dual").unwrap();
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
            let scanned = scan(sql).unwrap();
            for token in &scanned.tokens {
                if let sqlparser::tokenizer::Token::Placeholder(text) = &token.token {
                    let id = BindLayout::decode_internal(text).expect("rewritten placeholder");
                    assert!(scanned.layout.occurrence(id).is_some());
                }
            }
        }
    }
}

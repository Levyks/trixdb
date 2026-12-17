//! Parser-independent SQL text helpers and internal type-name markers.

/// The text from its first significant character on. Clients often send a
/// comment before a statement, while what recognizes statements looks at their
/// first word. `/*!` is not a comment: MySQL runs what it contains.
pub fn skip_leading_comments(sql: &str) -> &str {
    let mut rest = sql.trim_start();
    loop {
        let end = if rest.starts_with("--") {
            rest.find('\n')
        } else if rest.starts_with("/*") && !rest.starts_with("/*!") {
            rest[2..].find("*/").map(|at| at + 4)
        } else {
            return rest;
        };
        rest = end.map_or("", |at| rest[at..].trim_start());
    }
}

/// The source text of each item in the select list of the outermost query of
/// `sql`, or `None` when the text is not a plain `SELECT` this scan can
/// split. Literals, quoted names, `q'...'` literals and comments are skipped
/// over; a comment after an item is part of it (Oracle heads the column with
/// it), one before it is not.
pub fn select_item_sources(sql: &str) -> Option<Vec<String>> {
    let bytes = sql.as_bytes();
    let mut i = 0;
    let mut depth = 0usize;
    let mut items: Vec<String> = Vec::new();
    let mut item_start: Option<usize> = None;
    let mut in_list = false;
    let word_at = |at: usize, word: &str| {
        bytes.len() >= at + word.len()
            && bytes[at..at + word.len()].eq_ignore_ascii_case(word.as_bytes())
            && (at == 0
                || !(bytes[at - 1].is_ascii_alphanumeric()
                    || matches!(bytes[at - 1], b'_' | b'$' | b'#')))
            && bytes
                .get(at + word.len())
                .is_none_or(|b| !(b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'#')))
    };
    let finish = |items: &mut Vec<String>, start: Option<usize>, end: usize| {
        if let Some(start) = start {
            items.push(sql[start..end].trim().to_string());
        }
    };
    while i < bytes.len() {
        let c = bytes[i];
        // Comments. MySQL requires whitespace or a control character after
        // `--`; otherwise the two minus signs are arithmetic.
        if c == b'-'
            && bytes.get(i + 1) == Some(&b'-')
            && bytes
                .get(i + 2)
                .is_none_or(|b| b.is_ascii_whitespace() || b.is_ascii_control())
        {
            let end = sql[i..].find('\n').map_or(bytes.len(), |n| i + n);
            if in_list && item_start.is_none() {
                i = end;
                continue;
            }
            i = end;
            continue;
        }
        if c == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let end = sql[i + 2..]
                .find("*/")
                .map_or(bytes.len(), |n| i + 2 + n + 2);
            // A hint right after SELECT is not part of the first heading.
            if in_list && item_start.is_none() {
                i = end;
                continue;
            }
            i = end;
            continue;
        }
        // Literals and quoted identifiers.
        if matches!(c, b'q' | b'Q' | b'n' | b'N') && bytes.get(i + 1) == Some(&b'\'')
            || (matches!(c, b'n' | b'N')
                && matches!(bytes.get(i + 1), Some(b'q' | b'Q'))
                && bytes.get(i + 2) == Some(&b'\''))
        {
            let quote = if bytes[i + 1] == b'\'' { i + 1 } else { i + 2 };
            let is_q = matches!(c, b'q' | b'Q') || quote == i + 2;
            if is_q && let Some(&open) = bytes.get(quote + 1) {
                let close = match open {
                    b'[' => b']',
                    b'{' => b'}',
                    b'(' => b')',
                    b'<' => b'>',
                    other => other,
                };
                let mut j = quote + 2;
                while j + 1 < bytes.len() && !(bytes[j] == close && bytes[j + 1] == b'\'') {
                    j += 1;
                }
                if in_list && item_start.is_none() {
                    item_start = Some(i);
                }
                i = (j + 2).min(bytes.len());
                continue;
            }
        }
        if c == b'\'' || c == b'"' {
            if in_list && item_start.is_none() {
                item_start = Some(i);
            }
            i += 1;
            while i < bytes.len() {
                if bytes[i] == c {
                    if bytes.get(i + 1) == Some(&c) {
                        i += 2;
                        continue;
                    }
                    break;
                }
                i += 1;
            }
            i += 1;
            continue;
        }
        match c {
            b'(' => {
                if in_list && item_start.is_none() {
                    item_start = Some(i);
                }
                depth += 1;
            }
            b')' => {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            }
            b',' if in_list && depth == 0 => {
                finish(&mut items, item_start.take(), i);
                i += 1;
                continue;
            }
            b';' if depth == 0 => break,
            _ if c.is_ascii_whitespace() => {}
            _ => {
                if depth == 0 && !in_list && word_at(i, "SELECT") {
                    in_list = true;
                    i += 6;
                    // DISTINCT / UNIQUE / ALL.
                    loop {
                        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                            i += 1;
                        }
                        if word_at(i, "DISTINCT") {
                            i += 8;
                        } else if word_at(i, "UNIQUE") {
                            i += 6;
                        } else if word_at(i, "ALL") {
                            i += 3;
                        } else {
                            break;
                        }
                    }
                    continue;
                }
                if in_list
                    && depth == 0
                    && (word_at(i, "FROM")
                        || word_at(i, "WHERE")
                        || word_at(i, "GROUP")
                        || word_at(i, "HAVING")
                        || word_at(i, "ORDER")
                        || word_at(i, "LIMIT")
                        || word_at(i, "OFFSET")
                        || word_at(i, "FETCH")
                        || word_at(i, "WINDOW")
                        || word_at(i, "FOR")
                        || word_at(i, "UNION")
                        || word_at(i, "INTERSECT")
                        || word_at(i, "MINUS")
                        || word_at(i, "EXCEPT"))
                {
                    finish(&mut items, item_start.take(), i);
                    return Some(items);
                }
                if in_list && item_start.is_none() {
                    item_start = Some(i);
                }
            }
        }
        i += 1;
    }
    if in_list {
        finish(&mut items, item_start.take(), bytes.len());
        return Some(items);
    }
    None
}

/// Internal type names emitted by the Oracle frontend's interval and
/// local-timestamp type rewriting.
pub const INTERVAL_YM_TYPE: &str = "TRIX$IYM";
pub const INTERVAL_DS_TYPE: &str = "TRIX$IDS";
pub const LOCAL_TIMESTAMP_TYPE: &str = "TRIX$LTZ";
pub const LONG_RAW_TYPE: &str = "TRIX$LRW";
/// `NUMBER(*, s)`, written with precision zero.
pub const STAR_NUMBER_TYPE: &str = "TRIX$N";
/// `NUMBER(p, -s)`, written with the scale's magnitude; precision zero again
/// stands for `*`.
pub const NEGATIVE_SCALE_TYPE: &str = "TRIX$M";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leading_comments_end_where_they_should() {
        assert_eq!(skip_leading_comments("/*/ a */ select 1"), "select 1");
        assert_eq!(skip_leading_comments("/* a"), "");
        assert_eq!(skip_leading_comments("/*! select 1 */"), "/*! select 1 */");
        assert_eq!(skip_leading_comments("-- café\r\n select 1"), "select 1");
    }
}

#[cfg(test)]
mod heading_scan_tests {
    use super::select_item_sources;

    #[test]
    fn splits_items() {
        assert_eq!(
            select_item_sources("SELECT q'[O'Reilly]' FROM DUAL"),
            Some(vec!["q'[O'Reilly]'".to_string()])
        );
        assert_eq!(
            select_item_sources("SELECT 1 /* it's */, f(a, b) x FROM DUAL"),
            Some(vec!["1 /* it's */".to_string(), "f(a, b) x".to_string()])
        );
    }
}

//! Oracle result column headings (G14.B).

use trixdb_syntax::{Dialect, Tk, lexer};

/// Oracle heads an unaliased expression column with its text, upper-cased and
/// without comments and white space; only quoted identifiers keep theirs.
pub fn heading(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let Ok(tokens) = lexer::lex(text, Dialect::Oracle) else {
        return text.to_uppercase();
    };
    for token in tokens {
        let written = token.text(text);
        if token.kind == Tk::QuotedName {
            out.push_str(written);
        } else {
            out.extend(
                written
                    .chars()
                    .filter(|c| !c.is_whitespace())
                    .flat_map(char::to_uppercase),
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::heading;

    #[test]
    fn an_expression_is_headed_by_what_was_written() {
        for (written, headed) in [
            ("a + /* one */ 1", "A+1"),
            ("max( \"My Col\" )", "MAX(\"My Col\")"),
            ("q'[it's]' || :b", "Q'[IT'S]'||:B"),
            ("cast(a as number(*, 2))", "CAST(AASNUMBER(*,2))"),
        ] {
            assert_eq!(heading(written), headed);
        }
    }
}

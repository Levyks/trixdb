//! Oracle result column headings (G14.B).

use trixdb_syntax::{Dialect, Tk, lexer};

/// Oracle heads an unaliased expression column with its text, comments
/// included, upper-cased and without white space; only quoted identifiers keep
/// theirs.
pub fn heading(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let fold = |out: &mut String, part: &str| {
        out.extend(
            part.chars()
                .filter(|c| !c.is_whitespace())
                .flat_map(char::to_uppercase),
        );
    };
    let mut folded = 0;
    for token in lexer::lex(text, Dialect::Oracle).unwrap_or_default() {
        if token.kind == Tk::QuotedName {
            fold(&mut out, &text[folded..token.start as usize]);
            out.push_str(token.text(text));
            folded = token.end as usize;
        }
    }
    fold(&mut out, &text[folded..]);
    out
}

#[cfg(test)]
mod tests {
    use super::heading;

    #[test]
    fn an_expression_is_headed_by_what_was_written() {
        for (written, headed) in [
            ("a + /* one */ 1", "A+/*ONE*/1"),
            ("max( \"My Col\" )", "MAX(\"My Col\")"),
            ("q'[it's]' || :b", "Q'[IT'S]'||:B"),
            ("cast(a as number(*, 2))", "CAST(AASNUMBER(*,2))"),
        ] {
            assert_eq!(heading(written), headed);
        }
    }
}

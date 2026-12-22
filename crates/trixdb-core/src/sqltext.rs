//! Parser-independent SQL text helpers.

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

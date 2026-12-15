//! MySQL identifier resolution rules (G14.B).
//!
//! Initial profile contract: unquoted and backtick-quoted MySQL names fold to
//! the shared upper-case resolution key (the catalog preserves declared
//! spelling separately); double-quoted identifiers keep exact spelling as in
//! the shared identifier policy. A case-sensitive MySQL profile is a future
//! resolution-policy variant, not a parse-fold change.

use sqlparser::ast::Ident;

/// Normalize one parsed MySQL identifier to its canonical lookup key.
pub fn normalize_ident(ident: &Ident) -> String {
    match ident.quote_style {
        Some('"') => ident.value.clone(),
        _ => ident.value.to_uppercase(),
    }
}

/// Fold an already textual, unquoted MySQL identifier.
pub fn fold_unquoted(name: &str) -> String {
    name.to_uppercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backtick_and_unquoted_share_fold_double_quote_is_exact() {
        assert_eq!(normalize_ident(&Ident::new("Mixed")), "MIXED");
        assert_eq!(normalize_ident(&Ident::with_quote('`', "Mixed")), "MIXED");
        assert_eq!(
            normalize_ident(&Ident::with_quote('"', "Mixed")),
            "Mixed"
        );
    }
}

//! Oracle identifier resolution rules (G14.B).
//!
//! Unquoted identifiers fold to upper case; double-quoted identifiers keep
//! their exact spelling and are matched case-sensitively. Declared spelling
//! is preserved separately by the catalog as identity metadata.

use sqlparser::ast::Ident;

/// Normalize one parsed Oracle identifier to its canonical lookup key.
pub fn normalize_ident(ident: &Ident) -> String {
    match ident.quote_style {
        Some('"') => ident.value.clone(),
        _ => ident.value.to_uppercase(),
    }
}

/// Fold an already textual, unquoted Oracle identifier.
pub fn fold_unquoted(name: &str) -> String {
    name.to_uppercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unquoted_folds_and_double_quoted_preserves_exact() {
        assert_eq!(normalize_ident(&Ident::new("mixed")), "MIXED");
        assert_eq!(
            normalize_ident(&Ident::with_quote('"', "Mixed")),
            "Mixed"
        );
    }
}

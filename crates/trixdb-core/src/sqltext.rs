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

/// Internal type names produced by [`rewrite_interval_types`].
pub const INTERVAL_YM_TYPE: &str = "TRIX$IYM";
pub const INTERVAL_DS_TYPE: &str = "TRIX$IDS";
pub const LOCAL_TIMESTAMP_TYPE: &str = "TRIX$LTZ";

/// Byte-accurate origin map from frontend node IDs or extension ordinals to
/// immutable source spans (G14.A/C). Recording rejects reversed, out-of-range
/// or colliding entries instead of silently overwriting an origin.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OriginMap {
    pub spans: Vec<(usize, crate::Span)>,
}

impl OriginMap {
    /// Record `node` at byte range `start..end` in a source of `source_len`
    /// bytes. Returns a syntax error on an invalid or colliding mapping.
    pub fn record(
        &mut self,
        node: usize,
        start: usize,
        end: usize,
        source_len: usize,
    ) -> Result<(), crate::DbError> {
        if start > end || end > source_len {
            return Err(crate::DbError::Syntax(format!(
                "origin span {start}..{end} is outside source length {source_len}"
            )));
        }
        let start = u32::try_from(start).map_err(|_| {
            crate::DbError::Syntax("origin span start exceeds u32 byte offset".into())
        })?;
        let end = u32::try_from(end).map_err(|_| {
            crate::DbError::Syntax("origin span end exceeds u32 byte offset".into())
        })?;
        let span = crate::Span { start, end };
        if let Some((_, existing)) = self.spans.iter().find(|(id, _)| *id == node) {
            if *existing == span {
                return Ok(());
            }
            return Err(crate::DbError::Syntax(format!(
                "origin node {node} collides with an existing source span"
            )));
        }
        self.spans.push((node, span));
        Ok(())
    }

    /// The span recorded for `node`, if any.
    pub fn span(&self, node: usize) -> Option<crate::Span> {
        self.spans
            .iter()
            .find(|(id, _)| *id == node)
            .map(|(_, span)| *span)
    }

    /// Byte range of `node` clamped to `source_len`, for safe slicing.
    pub fn byte_range(&self, node: usize, source_len: usize) -> Option<(usize, usize)> {
        let span = self.span(node)?;
        let start = (span.start as usize).min(source_len);
        let end = (span.end as usize).min(source_len).max(start);
        Some((start, end))
    }
}

#[cfg(test)]
mod origin_tests {
    use super::OriginMap;

    #[test]
    fn origin_map_rejects_invalid_and_colliding_spans() {
        let mut map = OriginMap::default();
        map.record(0, 0, 5, 5).unwrap();
        assert!(map.record(1, 4, 2, 5).is_err());
        assert!(map.record(1, 0, 6, 5).is_err());
        assert!(map.record(0, 0, 4, 5).is_err());
        assert_eq!(map.byte_range(0, 5), Some((0, 5)));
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

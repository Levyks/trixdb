//! MySQL InnoDB full-text search: tokenization, natural-language and boolean
//! query evaluation, blind query expansion and relevance ranking.
//!
//! The engine supplies the rows of a FULLTEXT index through [`FulltextSource`];
//! evaluation itself is synchronous, pure Rust and shared by every caller of
//! `MATCH ... AGAINST`.

use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;

use trixdb_core::{DbError, Value};

use super::MatchMode;
use crate::value::value_to_display_string;

/// InnoDB defaults: `innodb_ft_min_token_size` and `innodb_ft_max_token_size`.
const MIN_TOKEN_SIZE: usize = 3;
const MAX_TOKEN_SIZE: usize = 84;

/// `INFORMATION_SCHEMA.INNODB_FT_DEFAULT_STOPWORD` for MySQL 8.4.
const STOPWORDS: &[&str] = &[
    "a", "about", "an", "are", "as", "at", "be", "by", "com", "de", "en", "for", "from", "how",
    "i", "in", "is", "it", "la", "of", "on", "or", "that", "the", "this", "to", "und", "was",
    "what", "when", "where", "who", "will", "with", "www",
];

/// Text of an indexed column, kept in the order of the FULLTEXT index's key
/// parts.
#[derive(Debug, Clone)]
pub struct FulltextCorpus {
    pub total_docs: u64,
    documents: Vec<Vec<Vec<String>>>,
}

impl FulltextCorpus {
    /// Tokenize the rows of an index. Each row holds its indexed columns in
    /// index key order.
    pub fn from_rows(rows: Vec<Vec<Value>>) -> Self {
        let total_docs = rows.len() as u64;
        let documents = rows
            .into_iter()
            .map(|columns| {
                columns
                    .iter()
                    .map(|value| tokenize(&value_to_display_string(value)))
                    .collect()
            })
            .collect();
        Self {
            total_docs,
            documents,
        }
    }

    pub fn documents(&self) -> &[Vec<Vec<String>>] {
        &self.documents
    }
}

/// The table-row provider behind `MATCH ... AGAINST`. The implementation owns
/// statement snapshot access; the IR only asks for one index's corpus.
pub trait FulltextSource: Send + Sync + std::fmt::Debug {
    fn corpus(&self, table: u32, index: u32) -> Result<Arc<FulltextCorpus>, DbError>;
}

fn is_stopword(word: &str) -> bool {
    STOPWORDS.contains(&word)
}

fn eligible(word: &str) -> Option<String> {
    let lower = word.to_lowercase();
    let length = lower.chars().count();
    ((MIN_TOKEN_SIZE..=MAX_TOKEN_SIZE).contains(&length) && !is_stopword(&lower)).then_some(lower)
}

/// Split text on anything that is not a letter or digit, lowercase and keep
/// indexable tokens.
pub fn tokenize(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter_map(eligible)
        .collect()
}

fn query_words(text: &str) -> Vec<String> {
    tokenize(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn corpus(rows: &[&[&str]]) -> FulltextCorpus {
        FulltextCorpus::from_rows(
            rows.iter()
                .map(|row| {
                    row.iter()
                        .map(|text| Value::Varchar((*text).to_string()))
                        .collect()
                })
                .collect(),
        )
    }

    #[test]
    fn natural_language_matches_and_stopwords() {
        let index = corpus(&[
            &["mysql database engine"],
            &["oracle database"],
            &["unrelated text"],
        ]);
        let score = evaluate(
            MatchMode::NaturalLanguage,
            &index,
            Some("database"),
            &["mysql database engine".into()],
        );
        assert!(score > 0.0);
        assert_eq!(
            evaluate(
                MatchMode::NaturalLanguage,
                &index,
                Some("database"),
                &["unrelated text".into()]
            ),
            0.0
        );
        let short = corpus(&[&["a the database"]]);
        assert_eq!(
            evaluate(
                MatchMode::NaturalLanguage,
                &short,
                Some("the"),
                &["a the database".into()]
            ),
            0.0
        );
    }

    #[test]
    fn boolean_operators_phrase_and_prefix() {
        let index = corpus(&[&["mysql database"], &["oracle database"], &["mysql only"]]);
        assert!(
            evaluate(
                MatchMode::Boolean,
                &index,
                Some("+mysql -oracle"),
                &["mysql database".into()]
            ) > 0.0
        );
        assert_eq!(
            evaluate(
                MatchMode::Boolean,
                &index,
                Some("+mysql -oracle"),
                &["oracle database".into()]
            ),
            0.0
        );
        assert!(
            evaluate(
                MatchMode::Boolean,
                &index,
                Some("+mysql -oracle"),
                &["mysql only".into()]
            ) > 0.0
        );
        let phrase = corpus(&[&["mysql database engine"], &["database mysql engine"]]);
        assert!(
            evaluate(
                MatchMode::Boolean,
                &phrase,
                Some("\"mysql database\""),
                &["mysql database engine".into()]
            ) > 0.0
        );
        assert_eq!(
            evaluate(
                MatchMode::Boolean,
                &phrase,
                Some("\"mysql database\""),
                &["database mysql engine".into()]
            ),
            0.0
        );
        let prefixes = corpus(&[&["database"], &["datastore"]]);
        for document in ["database", "datastore"] {
            assert!(
                evaluate(
                    MatchMode::Boolean,
                    &prefixes,
                    Some("data*"),
                    &[document.into()]
                ) > 0.0
            );
        }
    }

    #[test]
    fn query_expansion_includes_terms_from_matches() {
        let index = corpus(&[&["mysql database"], &["database server"]]);
        assert!(
            evaluate(
                MatchMode::Expansion,
                &index,
                Some("mysql"),
                &["mysql database".into()]
            ) > 0.0
        );
        assert!(
            evaluate(
                MatchMode::Expansion,
                &index,
                Some("mysql"),
                &["database server".into()]
            ) > 0.0
        );
        assert_eq!(
            evaluate(
                MatchMode::NaturalLanguage,
                &index,
                Some("mysql"),
                &["database server".into()]
            ),
            0.0
        );
    }

    #[test]
    fn innodb_relevance_uses_float_rank_and_tiny_all_documents_idf() {
        let index = corpus(&[&["mysql mysql mysql"], &["mysql database"]]);
        let first = evaluate(
            MatchMode::NaturalLanguage,
            &index,
            Some("mysql"),
            &["mysql mysql mysql".into()],
        );
        let second = evaluate(
            MatchMode::NaturalLanguage,
            &index,
            Some("mysql"),
            &["mysql database".into()],
        );
        assert!(first > second && second > 0.0);
        let idf = 1.0001f64.log10();
        assert_eq!(first, f64::from((3.0 * idf * idf) as f32));
        assert_eq!(second, f64::from((1.0 * idf * idf) as f32));
        assert_eq!(first, 0.000000005657784907242558);
        assert_eq!(second, 0.000000001885928302414186);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum TermKind {
    Word(String),
    Prefix(String),
    Phrase(Vec<String>),
}

fn frequency(doc: &[Vec<String>], term: &TermKind) -> usize {
    match term {
        TermKind::Word(word) => doc
            .iter()
            .map(|column| column.iter().filter(|token| *token == word).count())
            .sum(),
        TermKind::Prefix(prefix) => doc
            .iter()
            .map(|column| {
                column
                    .iter()
                    .filter(|token| token.starts_with(prefix))
                    .count()
            })
            .sum(),
        TermKind::Phrase(words) => doc
            .iter()
            .map(|column| phrase_occurrences(column, words))
            .sum(),
    }
}

fn phrase_occurrences(column: &[String], words: &[String]) -> usize {
    if words.is_empty() || column.len() < words.len() {
        return 0;
    }
    column
        .windows(words.len())
        .filter(|window| *window == words)
        .count()
}

fn rank(corpus: &FulltextCorpus, terms: &[(TermKind, usize)]) -> f32 {
    let mut ranking = 0.0f32;
    let total_docs = corpus.total_docs as f64;
    for (term, occurrences) in terms {
        if *occurrences == 0 {
            continue;
        }
        let doc_count = corpus
            .documents
            .iter()
            .filter(|candidate| frequency(candidate, term) > 0)
            .count() as f64;
        if doc_count == 0.0 {
            continue;
        }
        let idf = if corpus.total_docs > 0 && (corpus.total_docs as f64) == doc_count {
            // InnoDB keeps a matched document's rank positive when a term is
            // in every row, where log10(1) would be zero.
            (1.0001f64).log10()
        } else {
            (total_docs / doc_count).log10()
        };
        let weight = *occurrences as f64 * idf;
        // InnoDB accumulates ranks as a 32-bit float after computing each
        // contribution in double precision.
        ranking += (weight * idf) as f32;
    }
    ranking
}

fn dedup_terms(terms: Vec<TermKind>) -> Vec<TermKind> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(terms.len());
    for term in terms {
        if seen.insert(term.clone()) {
            out.push(term);
        }
    }
    out
}

fn natural_evaluate(
    mode: MatchMode,
    corpus: &FulltextCorpus,
    query: &str,
    doc: &[Vec<String>],
) -> f64 {
    let original = dedup_terms(query_words(query).into_iter().map(TermKind::Word).collect());
    if original.is_empty() {
        return 0.0;
    }
    let mut terms = original.clone();
    if mode == MatchMode::Expansion {
        let searched: HashSet<&str> = original
            .iter()
            .filter_map(|term| match term {
                TermKind::Word(word) => Some(word.as_str()),
                _ => None,
            })
            .collect();
        let mut expanded = BTreeSet::new();
        for candidate in &corpus.documents {
            if original.iter().any(|term| frequency(candidate, term) > 0) {
                for column in candidate {
                    for token in column {
                        if !searched.contains(token.as_str()) {
                            expanded.insert(token.clone());
                        }
                    }
                }
            }
        }
        terms.extend(expanded.into_iter().map(TermKind::Word));
    }
    let matched: Vec<(TermKind, usize)> = terms
        .into_iter()
        .filter_map(|term| {
            let occurrences = frequency(doc, &term);
            (occurrences > 0).then_some((term, occurrences))
        })
        .collect();
    if matched.is_empty() {
        return 0.0;
    }
    f64::from(rank(corpus, &matched))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Requirement {
    Optional,
    Required,
    Excluded,
}

#[derive(Debug, Clone)]
struct BooleanItem {
    requirement: Requirement,
    term: TermKind,
    /// Phrases are checked as one unit but every word contributes to rank.
    score_terms: Vec<TermKind>,
}

fn parse_boolean(query: &str) -> Vec<BooleanItem> {
    let chars: Vec<char> = query.chars().collect();
    let mut items = Vec::new();
    let mut at = 0usize;
    while at < chars.len() {
        while at < chars.len() && chars[at].is_whitespace() {
            at += 1;
        }
        if at >= chars.len() {
            break;
        }
        let mut requirement = Requirement::Optional;
        match chars[at] {
            '+' => {
                requirement = Requirement::Required;
                at += 1;
            }
            '-' => {
                requirement = Requirement::Excluded;
                at += 1;
            }
            '~' | '>' | '<' => {
                at += 1;
            }
            _ => {}
        }
        if at >= chars.len() {
            break;
        }
        if chars[at] == '"' {
            at += 1;
            let mut text = String::new();
            while at < chars.len() && chars[at] != '"' {
                text.push(chars[at]);
                at += 1;
            }
            if at < chars.len() {
                at += 1;
            }
            let words = query_words(&text);
            if words.is_empty() {
                continue;
            }
            let score_terms = words
                .iter()
                .cloned()
                .map(TermKind::Word)
                .collect::<Vec<_>>();
            items.push(BooleanItem {
                requirement,
                term: TermKind::Phrase(words),
                score_terms,
            });
            continue;
        }
        let start = at;
        while at < chars.len() && !chars[at].is_whitespace() && chars[at] != '"' {
            at += 1;
        }
        let raw: String = chars[start..at].iter().collect();
        if raw.is_empty() {
            continue;
        }
        if let Some(prefix) = raw.strip_suffix('*') {
            if let Some(word) = eligible(prefix) {
                items.push(BooleanItem {
                    requirement,
                    term: TermKind::Prefix(word.clone()),
                    score_terms: vec![TermKind::Prefix(word)],
                });
            }
            continue;
        }
        for word in query_words(&raw) {
            let term = TermKind::Word(word);
            items.push(BooleanItem {
                requirement,
                term: term.clone(),
                score_terms: vec![term],
            });
        }
    }
    items
}

fn boolean_evaluate(corpus: &FulltextCorpus, query: &str, doc: &[Vec<String>]) -> f64 {
    let items = parse_boolean(query);
    if items.is_empty() {
        return 0.0;
    }
    let mut any_required = false;
    let mut any_positive = false;
    let mut required_ok = true;
    let mut positive_ok = false;
    let mut score_terms: Vec<(TermKind, usize)> = Vec::new();
    for item in items {
        let matched = frequency(doc, &item.term);
        match item.requirement {
            Requirement::Excluded => {
                if matched > 0 {
                    return 0.0;
                }
            }
            Requirement::Required => {
                any_required = true;
                if matched == 0 {
                    required_ok = false;
                } else {
                    for term in item.score_terms {
                        let occurrences = frequency(doc, &term);
                        if occurrences > 0 {
                            score_terms.push((term, occurrences));
                        }
                    }
                }
            }
            Requirement::Optional => {
                any_positive = true;
                if matched > 0 {
                    positive_ok = true;
                    for term in item.score_terms {
                        let occurrences = frequency(doc, &term);
                        if occurrences > 0 {
                            score_terms.push((term, occurrences));
                        }
                    }
                }
            }
        }
    }
    if !required_ok {
        return 0.0;
    }
    if !any_required && (!any_positive || !positive_ok) {
        return 0.0;
    }
    let score_terms = dedup_terms_with_counts(score_terms);
    f64::from(rank(corpus, &score_terms))
}

fn dedup_terms_with_counts(terms: Vec<(TermKind, usize)>) -> Vec<(TermKind, usize)> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(terms.len());
    for (term, count) in terms {
        if seen.insert(term.clone()) {
            out.push((term, count));
        }
    }
    out
}

/// The relevance of the current row's document for `MATCH` query text.
/// Non-matching documents and invalid/short/stopword queries return 0.
pub fn evaluate(
    mode: MatchMode,
    corpus: &FulltextCorpus,
    query: Option<&str>,
    columns: &[String],
) -> f64 {
    let Some(query) = query else {
        return 0.0;
    };
    let doc: Vec<Vec<String>> = columns.iter().map(|text| tokenize(text)).collect();
    match mode {
        MatchMode::NaturalLanguage | MatchMode::Expansion => {
            natural_evaluate(mode, corpus, query, &doc)
        }
        MatchMode::Boolean => boolean_evaluate(corpus, query, &doc),
    }
}

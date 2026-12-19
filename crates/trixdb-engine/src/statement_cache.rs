//! The statements a session parsed and the programs compiled for them.
//!
//! A text resolves to one immutable [`Statement`]; the statement's entry keeps
//! the program last compiled for it. A query whose literals were replaced by
//! binds is an alias: its own entry holds only those values and the text it
//! normalizes to, so every spelling shares one statement and one program.
//!
//! Entries and bytes are bounded together. Each entry owns what it is charged
//! for, and room is made before anything is kept.

use std::collections::HashMap;
use std::sync::Arc;

use trixdb_compiler_port::{Program, Statement};
use trixdb_core::{DataType, Language, Value};
use trixdb_ir::Validity;

use crate::config::LanguageState;
use crate::cursor::value_cost;
use crate::prepared::Prepared;

/// What, besides its text, decides how a statement parses and normalizes. A
/// session runs stored units in their definition language, so one text can
/// have two parses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ParseLanguage {
    language: Language,
    empty_string_as_null: bool,
}

impl ParseLanguage {
    pub(crate) fn of(config: &LanguageState) -> Self {
        Self {
            language: config.source_language(),
            empty_string_as_null: config.empty_string_as_null,
        }
    }
}

enum Body {
    Statement {
        statement: Arc<Statement>,
        program: Option<Arc<Program>>,
    },
    Alias {
        text: Arc<str>,
        binds: Arc<[Value]>,
    },
}

struct Entry {
    language: ParseLanguage,
    body: Body,
    tick: u64,
    bytes: usize,
}

struct TypedEntry {
    prepared: Prepared,
    declared: Vec<Option<DataType>>,
    tick: u64,
    bytes: usize,
}

/// What a text resolved to.
pub(crate) struct Resolved {
    pub statement: Arc<Statement>,
    /// The literals the text wrote where the shared statement has binds.
    pub literals: Option<Arc<[Value]>>,
}

/// Counters of one cache, for tests and diagnostics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CacheStats {
    pub hits: u64,
    pub misses: u64,
    /// Programs dropped because the catalog or the context moved.
    pub invalidations: u64,
    pub entries: usize,
    pub bytes: usize,
}

#[derive(Default)]
pub(crate) struct StatementCache {
    entries: HashMap<Arc<str>, Entry>,
    typed: Vec<TypedEntry>,
    /// The text each held statement is stored under, by its address. An entry
    /// keeps its statement alive, so an address names one statement.
    texts: HashMap<usize, Arc<str>>,
    bytes: usize,
    tick: u64,
    hits: u64,
    misses: u64,
    invalidations: u64,
}

impl StatementCache {
    pub(crate) const MAX_ENTRIES: usize = 128;
    pub(crate) const MAX_BYTES: usize = 2 * 1024 * 1024;
    const ENTRY_OVERHEAD: usize = 96;
    const MAX_TYPED: usize = 64;

    pub(crate) fn stats(&self) -> CacheStats {
        CacheStats {
            hits: self.hits,
            misses: self.misses,
            invalidations: self.invalidations,
            entries: self.entries.len() + self.typed.len(),
            bytes: self.bytes,
        }
    }

    /// Find a specialization without allocating a SQL key or a type vector.
    pub(crate) fn typed(
        &mut self,
        sql: &str,
        matches: impl Fn(&[Option<DataType>]) -> bool,
    ) -> Option<Prepared> {
        let found = self
            .typed
            .iter()
            .position(|entry| entry.prepared.sql() == sql && matches(&entry.declared));
        if let Some(index) = found {
            self.tick += 1;
            self.typed[index].tick = self.tick;
            self.hits += 1;
            return Some(self.typed[index].prepared.clone());
        }
        self.misses += 1;
        None
    }

    pub(crate) fn forget_typed(
        &mut self,
        sql: &str,
        matches: impl Fn(&[Option<DataType>]) -> bool,
    ) {
        self.typed.retain(|entry| {
            let remove = entry.prepared.sql() == sql && matches(&entry.declared);
            if remove {
                self.bytes -= entry.bytes;
            }
            !remove
        });
    }

    /// Specializations share the ordinary cache's byte and entry limits.
    pub(crate) fn store_typed(&mut self, prepared: &Prepared, declared: Vec<Option<DataType>>) {
        let types = declared.iter().fold(0usize, |bytes, ty| {
            let nested = match ty {
                Some(DataType::Enum { members } | DataType::Set { members }) => {
                    members.iter().fold(
                        members.len().saturating_mul(std::mem::size_of::<String>()),
                        |size, member| size.saturating_add(member.len()),
                    )
                }
                _ => 0,
            };
            bytes
                .saturating_add(std::mem::size_of::<Option<DataType>>())
                .saturating_add(nested)
        });
        let bytes = prepared
            .retained_bytes()
            .saturating_add(types)
            .saturating_add(Self::ENTRY_OVERHEAD);
        if bytes > Self::MAX_BYTES {
            return;
        }
        self.forget_typed(prepared.sql(), |types| types == declared);
        if self.typed.len() >= Self::MAX_TYPED {
            let victim = self
                .typed
                .iter()
                .enumerate()
                .min_by_key(|(_, entry)| entry.tick)
                .unwrap()
                .0;
            self.bytes -= self.typed.swap_remove(victim).bytes;
        }
        self.reserve(bytes);
        self.tick += 1;
        self.bytes += bytes;
        self.typed.push(TypedEntry {
            prepared: prepared.clone(),
            declared,
            tick: self.tick,
            bytes,
        });
    }

    /// The statement `text` parsed to earlier, through its alias if it has one.
    pub(crate) fn resolve(&mut self, text: &str, language: ParseLanguage) -> Option<Resolved> {
        let resolved = match self.touch(text, language) {
            Some(Body::Statement { statement, .. }) => Some(Resolved {
                statement: Arc::clone(statement),
                literals: None,
            }),
            Some(Body::Alias { text, binds }) => {
                let (text, binds) = (Arc::clone(text), Arc::clone(binds));
                // The shared statement may have been evicted on its own.
                match self.touch(&text, language) {
                    Some(Body::Statement { statement, .. }) => Some(Resolved {
                        statement: Arc::clone(statement),
                        literals: Some(binds),
                    }),
                    _ => None,
                }
            }
            None => None,
        };
        if resolved.is_some() {
            self.hits += 1;
        } else {
            self.misses += 1;
        }
        resolved
    }

    fn touch(&mut self, text: &str, language: ParseLanguage) -> Option<&Body> {
        self.tick += 1;
        let tick = self.tick;
        let entry = self
            .entries
            .get_mut(text)
            .filter(|entry| entry.language == language)?;
        entry.tick = tick;
        Some(&entry.body)
    }

    pub(crate) fn store(
        &mut self,
        text: &str,
        language: ParseLanguage,
        statement: &Arc<Statement>,
    ) {
        let bytes = statement.retained_bytes();
        self.insert(
            Arc::from(text),
            language,
            Body::Statement {
                statement: Arc::clone(statement),
                program: None,
            },
            bytes,
        );
    }

    /// Remember that `text` means the statement stored under `normalized` with
    /// these binds.
    pub(crate) fn store_alias(
        &mut self,
        text: &str,
        language: ParseLanguage,
        normalized: &str,
        binds: Arc<[Value]>,
    ) {
        let Some((normalized, _)) = self.entries.get_key_value(normalized) else {
            return;
        };
        let normalized = Arc::clone(normalized);
        let bytes = binds
            .iter()
            .map(|value| std::mem::size_of::<Value>() + value_cost(value))
            .fold(0, usize::saturating_add);
        self.insert(
            Arc::from(text),
            language,
            Body::Alias {
                text: normalized,
                binds,
            },
            bytes,
        );
    }

    /// The program kept for `statement` if it is still `valid`. One that is
    /// not is dropped.
    pub(crate) fn program(
        &mut self,
        statement: &Arc<Statement>,
        valid: impl FnOnce(&Validity) -> bool,
    ) -> Option<Arc<Program>> {
        let key = self.key_of(statement)?;
        let entry = self.entries.get_mut(&key)?;
        let Body::Statement { program: slot, .. } = &mut entry.body else {
            return None;
        };
        let program = slot.as_ref()?;
        if valid(&program.validity) {
            return Some(Arc::clone(program));
        }
        let bytes = program.retained_bytes;
        *slot = None;
        entry.bytes -= bytes;
        self.bytes -= bytes;
        self.invalidations += 1;
        None
    }

    pub(crate) fn store_program(&mut self, statement: &Arc<Statement>, program: &Arc<Program>) {
        let Some(key) = self.key_of(statement) else {
            return;
        };
        // Taken out while room is made, so it cannot be its own victim.
        let Some(entry) = self.remove(&key) else {
            return;
        };
        let replaced = match &entry.body {
            Body::Statement {
                program: Some(program),
                ..
            } => program.retained_bytes,
            _ => 0,
        };
        let statement_bytes = entry.bytes - replaced;
        let bytes = statement_bytes.saturating_add(program.retained_bytes);
        // A program too large to keep costs the cache its statement no room.
        let (program, bytes) = if bytes <= Self::MAX_BYTES {
            (Some(Arc::clone(program)), bytes)
        } else {
            (None, statement_bytes)
        };
        self.reserve(bytes);
        self.bytes += bytes;
        self.texts.insert(address(statement), Arc::clone(&key));
        self.entries.insert(
            key,
            Entry {
                body: Body::Statement {
                    statement: Arc::clone(statement),
                    program,
                },
                bytes,
                ..entry
            },
        );
    }

    /// The key of the entry that holds exactly this statement.
    fn key_of(&self, statement: &Arc<Statement>) -> Option<Arc<str>> {
        self.texts.get(&address(statement)).cloned()
    }

    fn insert(&mut self, key: Arc<str>, language: ParseLanguage, body: Body, bytes: usize) {
        let bytes = bytes
            .saturating_add(key.len())
            .saturating_add(Self::ENTRY_OVERHEAD);
        self.remove(&key);
        if bytes > Self::MAX_BYTES {
            return;
        }
        self.reserve(bytes);
        self.tick += 1;
        self.bytes += bytes;
        if let Body::Statement { statement, .. } = &body {
            self.texts.insert(address(statement), Arc::clone(&key));
        }
        self.entries.insert(
            key,
            Entry {
                language,
                body,
                tick: self.tick,
                bytes,
            },
        );
    }

    fn remove(&mut self, key: &str) -> Option<Entry> {
        let entry = self.entries.remove(key)?;
        self.bytes -= entry.bytes;
        if let Body::Statement { statement, .. } = &entry.body {
            self.texts.remove(&address(statement));
        }
        Some(entry)
    }

    /// Evict the least recently used entries until one of `bytes` fits.
    fn reserve(&mut self, bytes: usize) {
        while self.entries.len() + self.typed.len() >= Self::MAX_ENTRIES
            || self.bytes.saturating_add(bytes) > Self::MAX_BYTES
        {
            let ordinary = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.tick)
                .map(|(key, entry)| (Arc::clone(key), entry.tick));
            let typed = self
                .typed
                .iter()
                .enumerate()
                .min_by_key(|(_, entry)| entry.tick)
                .map(|(index, entry)| (index, entry.tick));
            match (ordinary, typed) {
                (Some((_, tick)), Some((index, typed_tick))) if typed_tick < tick => {
                    self.bytes -= self.typed.swap_remove(index).bytes;
                }
                (Some((key, _)), _) => {
                    self.remove(&key);
                }
                (None, Some((index, _))) => {
                    self.bytes -= self.typed.swap_remove(index).bytes;
                }
                (None, None) => return,
            }
        }
    }
}

fn address(statement: &Arc<Statement>) -> usize {
    Arc::as_ptr(statement) as usize
}

#[cfg(test)]
mod tests {
    use super::*;
    use trixdb_compiler_port::{BindLayout, StatementAction, StatementClass, TxnAction};

    const LANGUAGE: ParseLanguage = ParseLanguage {
        language: Language {
            dialect: trixdb_core::Dialect::Oracle,
            release: trixdb_core::Release::Current,
            modes: trixdb_core::SqlModes::DEFAULT,
        },
        empty_string_as_null: true,
    };

    fn statement(text: &str) -> Arc<Statement> {
        Arc::new(Statement {
            source: Arc::from(text),
            layout: BindLayout::default(),
            class: StatementClass::default(),
            family: "test",
            preparable: false,
            action: StatementAction::Transaction(TxnAction::Commit),
        })
    }

    fn assert_accounted(cache: &StatementCache) {
        let held: usize = cache.entries.values().map(|entry| entry.bytes).sum();
        assert_eq!(cache.bytes, held);
        let statements = cache
            .entries
            .values()
            .filter(|entry| matches!(entry.body, Body::Statement { .. }))
            .count();
        assert_eq!(cache.texts.len(), statements);
        assert!(cache.entries.len() <= StatementCache::MAX_ENTRIES);
        assert!(cache.bytes <= StatementCache::MAX_BYTES);
    }

    #[test]
    fn aliases_share_one_statement_and_stay_within_both_limits() {
        let mut cache = StatementCache::default();
        let shared = "SELECT id FROM t WHERE id = :1";
        let parsed = statement(shared);
        cache.store(shared, LANGUAGE, &parsed);
        for index in 0..300 {
            let text = format!("SELECT id FROM t WHERE id = {index}{}", " ".repeat(1024));
            // Keep the shared statement recent, as running it would.
            assert!(cache.resolve(shared, LANGUAGE).is_some());
            cache.store_alias(
                &text,
                LANGUAGE,
                shared,
                Arc::from(vec![Value::Varchar("y".repeat(1024))]),
            );
            assert_accounted(&cache);
            let resolved = cache.resolve(&text, LANGUAGE).unwrap();
            assert!(Arc::ptr_eq(&resolved.statement, &parsed));
            assert_eq!(resolved.literals.unwrap().len(), 1);
        }
        assert!(cache.entries.len() > 1);
    }

    #[test]
    fn an_alias_of_an_evicted_statement_is_a_miss() {
        let mut cache = StatementCache::default();
        cache.store("a", LANGUAGE, &statement("a"));
        cache.store_alias("b", LANGUAGE, "a", Arc::from(vec![Value::Int64(1)]));
        cache.remove("a");
        assert!(cache.resolve("b", LANGUAGE).is_none());
        assert_accounted(&cache);
    }

    #[test]
    fn an_entry_larger_than_the_cache_is_not_kept() {
        let mut cache = StatementCache::default();
        cache.store("kept", LANGUAGE, &statement("kept"));
        let large = "x".repeat(StatementCache::MAX_BYTES);
        cache.store(&large, LANGUAGE, &statement(&large));
        assert!(cache.resolve(&large, LANGUAGE).is_none());
        assert!(cache.resolve("kept", LANGUAGE).is_some());
        assert_accounted(&cache);
    }

    #[test]
    fn a_text_parsed_in_another_language_is_a_miss() {
        let mut cache = StatementCache::default();
        cache.store("a", LANGUAGE, &statement("a"));
        let mysql = ParseLanguage {
            language: Language {
                dialect: trixdb_core::Dialect::MySql,
                release: trixdb_core::Release::Current,
                modes: trixdb_core::SqlModes::DEFAULT,
            },
            empty_string_as_null: false,
        };
        assert!(cache.resolve("a", mysql).is_none());
        cache.store("a", mysql, &statement("a"));
        assert!(cache.resolve("a", LANGUAGE).is_none());
        assert_accounted(&cache);
    }
}

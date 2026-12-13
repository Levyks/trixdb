path = "crates/trixdb-sql/src/session.rs"
src = open(path, encoding="utf-8").read()

# 1. TextCacheEntry gains the validated statement text as Arc<str>.
old = """struct TextCacheEntry {
    parsed: Arc<ParsedStatement>,
    usage: Option<Arc<QueryColumnUsage>>,
    simple_plan: Option<(u64, Arc<SimpleSelectPlan>)>,
    tick: u64,
    estimated_bytes: usize,
}"""
new = """struct TextCacheEntry {
    parsed: Arc<ParsedStatement>,
    /// The validated single-statement text of the cached form, shared
    /// allocation-free on hits so hot text execution never copies the SQL.
    text: Arc<str>,
    usage: Option<Arc<QueryColumnUsage>>,
    simple_plan: Option<(u64, Arc<SimpleSelectPlan>)>,
    tick: u64,
    estimated_bytes: usize,
}"""
assert src.count(old) == 1, "entry"
src = src.replace(old, new)

# 2. Single-lookup parsed() probing plus text retrieval in one entry visit.
old = """    fn parsed(&mut self, sql: &str) -> Option<Arc<ParsedStatement>> {
        if self.entries.contains_key(sql) {
            self.hits += 1;
            self.touch(sql);
            return self.entries.get(sql).map(|entry| Arc::clone(&entry.parsed));
        }
        self.misses += 1;
        None
    }"""
new = """    fn parsed(&mut self, sql: &str) -> Option<Arc<ParsedStatement>> {
        self.probe(sql).map(|(parsed, _)| parsed)
    }

    /// One hash lookup per probe: parse output and validated statement text
    /// ride the same entry, recency updates through the same mutable visit.
    fn probe(&mut self, sql: &str) -> Option<(Arc<ParsedStatement>, Arc<str>)> {
        self.tick += 1;
        let tick = self.tick;
        if let Some(entry) = self.entries.get_mut(sql) {
            self.hits += 1;
            entry.tick = tick;
            return Some((Arc::clone(&entry.parsed), Arc::clone(&entry.text)));
        }
        self.misses += 1;
        None
    }"""
assert src.count(old) == 1, "parsed"
src = src.replace(old, new)

# 3. insert() records the validated statement text.
old = """    fn insert(&mut self, sql: &str, parsed: &Arc<ParsedStatement>) {
        let estimated = Self::estimate(sql);
        if estimated > Self::MAX_BYTES {
            return; // oversized keys are never cached
        }
        self.compilations += 1;
        self.tick += 1;
        let tick = self.tick;
        if let Some(existing) = self.entries.get_mut(sql) {
            existing.parsed = Arc::clone(parsed);
            existing.tick = tick;
            return;
        }
        self.total_bytes += estimated;
        self.entries.insert(
            sql.to_string(),
            TextCacheEntry {
                parsed: Arc::clone(parsed),
                usage: None,
                simple_plan: None,
                tick,
                estimated_bytes: estimated,
            },
        );
        self.evict_within_limits();
    }"""
new = """    fn insert(&mut self, sql: &str, text: Arc<str>, parsed: &Arc<ParsedStatement>) {
        let estimated = Self::estimate(sql);
        if estimated > Self::MAX_BYTES {
            return; // oversized keys are never cached
        }
        self.compilations += 1;
        self.tick += 1;
        let tick = self.tick;
        if let Some(existing) = self.entries.get_mut(sql) {
            existing.parsed = Arc::clone(parsed);
            existing.text = text;
            existing.tick = tick;
            return;
        }
        self.total_bytes += estimated;
        self.entries.insert(
            sql.to_string(),
            TextCacheEntry {
                parsed: Arc::clone(parsed),
                text,
                usage: None,
                simple_plan: None,
                tick,
                estimated_bytes: estimated,
            },
        );
        self.evict_within_limits();
    }"""
assert src.count(old) == 1, "insert"
src = src.replace(old, new)

# 4. parse_statement_cached populates with the statement text.
old = """    fn parse_statement_cached(&mut self, sql: &str) -> Result<Arc<ParsedStatement>, DbError> {
        if self.instrumentation.controls.disable_cache {
            return Ok(Arc::new(parse_statement(sql, self.config.dialect)?));
        }
        if let Some(parsed) = self.text_cache.parsed(sql) {
            self.instrumentation
                .stats
                .count(&self.instrumentation.stats.parse_cache_hits, 1);
            return Ok(parsed);
        }
        let parsed = Arc::new(parse_statement(sql, self.config.dialect)?);
        self.text_cache.insert(sql, &parsed);
        Ok(parsed)
    }"""
new = """    fn parse_statement_cached(
        &mut self,
        key: &str,
        sql: &str,
    ) -> Result<Arc<ParsedStatement>, DbError> {
        if self.instrumentation.controls.disable_cache {
            return Ok(Arc::new(parse_statement(sql, self.config.dialect)?));
        }
        if let Some(parsed) = self.text_cache.parsed(key) {
            self.instrumentation
                .stats
                .count(&self.instrumentation.stats.parse_cache_hits, 1);
            return Ok(parsed);
        }
        let parsed = Arc::new(parse_statement(sql, self.config.dialect)?);
        self.text_cache.insert(key, Arc::from(sql), &parsed);
        Ok(parsed)
    }"""
assert src.count(old) == 1, "parse_cached"
src = src.replace(old, new)

# 5. prepare_execution: probe the exact original text before any splitting
#    or allocation; only miss pays split + validation + parse.
old = """    async fn prepare_execution(
        &mut self,
        sql: &str,
        binds: &[Value],
    ) -> Result<(String, Arc<ParsedStatement>), DbError> {
        let statements = split_statements(sql)?;
        if statements.len() != 1 {
            return Err(DbError::Syntax(format!(
                "expected one SQL statement, got {}",
                statements.len()
            )));
        }
        self.repair_pending_statement().await?;
"""
new = """    async fn prepare_execution(
        &mut self,
        sql: &str,
        binds: &[Value],
    ) -> Result<(Arc<str>, Arc<ParsedStatement>), DbError> {
        // Probe the exact original text before allocating anything (P2/E9a):
        // a hit means this identical text already passed single-statement
        // validation and parsing, so the hot path performs one hash lookup
        // and no string copies. Repair and bind validation below run
        // regardless of hits.
        if !self.instrumentation.controls.disable_cache
            && let Some((parsed, text)) = self.text_cache.probe(sql)
        {
            self.instrumentation
                .stats
                .count(&self.instrumentation.stats.parse_cache_hits, 1);
            if binds.len() < parsed.bind_layout.arity {
                return Err(DbError::TypeMismatch(format!(
                    "statement requires {} bind values, but only {} were supplied",
                    parsed.bind_layout.arity,
                    binds.len()
                )));
            }
            if binds
                .iter()
                .any(|value| matches!(value, Value::Float64(v) if !v.is_finite()))
            {
                return Err(DbError::TypeMismatch(
                    "non-finite FLOAT bind values are not supported".to_string(),
                ));
            }
            self.repair_pending_statement().await?;
            return Ok((text, parsed));
        }
        let statements = split_statements(sql)?;
        if statements.len() != 1 {
            return Err(DbError::Syntax(format!(
                "expected one SQL statement, got {}",
                statements.len()
            )));
        }
        self.repair_pending_statement().await?;
"""
assert src.count(old) == 1, "prep head"
src = src.replace(old, new)

# 6. prepare_execution miss path: key the cache by the exact original text,
#    parse the split statement, return shared text.
old = """        let initially_parsed = self.parse_statement_cached(&statements[0])?;"""
new = """        let initially_parsed = self.parse_statement_cached(sql, &statements[0])?;"""
assert src.count(old) == 1, "miss parse"
src = src.replace(old, new)

old = """        let parsed = initially_parsed;

        Ok((statements[0].clone(), parsed))
    }"""
new = """        let parsed = initially_parsed;

        Ok((Arc::from(statements[0].as_str()), parsed))
    }"""
assert src.count(old) == 1, "tail"
src = src.replace(old, new)

open(path, "w", encoding="utf-8", newline="\n").write(src)
print("patched")

# DbSaci SQL corpus port analysis for TrixDB

**Status:** port-planning analysis. **Source corpus:** `C:\Users\Levyks\dev\libs\sybil\tests\corpus` plus parser/runner `tests/corpus.rs`. **Deliverable audience:** the TrixDB Oracle-compatibility work described in `review/oracle/FINISH.md` §§1.2-1.4.

No DbSaci corpus file was modified. This report is the only repository artifact produced by the analysis.

## 1. Executive summary

The corpus contains **729 cases across 46 `.sql` files**. It is a strong source of Oracle-visible expectations, but it is **not drop-in portable**. It was written for a very specific stack: `oracle-rs` -> DbSaci TNS proxy -> PostgreSQL/orafce or MariaDB oracle mode. Consequently it mixes four different kinds of tests:

1. genuine Oracle SQL/server semantics (the majority);
2. valid Oracle syntax chosen specifically because it stresses DbSaci's translator;
3. backend-specific PostgreSQL/MariaDB scaffolding or expectations;
4. wire/client/driver framing and throughput probes that have no meaning for an embedded SQL engine.

Using a permissive planning classification, **about 684 of 729 cases (94%) carry portable Oracle semantic value** after mechanical fixture/setup neutralization, and **45 cases (6%) should be excluded as authored**. These are estimates, not a claim that all 684 statements execute byte-for-byte unchanged on Oracle. The detailed tables below flag the version gates, wrong expectations, and mechanical rewrites.

Important caveats behind that estimate:

* "Portable" means the asserted Oracle-visible behavior is worth preserving. It does **not** mean PostgreSQL fixture SQL can run unchanged. Fixtures are intentionally PostgreSQL in the source corpus.
* Some otherwise portable cases need a small correction to the asserted SQL or expectation. Examples: `BINARY_DOUBLE` instead of `DOUBLE PRECISION` for NaN, `DBMS_LOB` calls without invalid casts, real-Oracle catalog contents instead of empty facade stubs. At least 13 of the 684 are in this correction-needed bucket even before version-lane decisions; they are itemized in §6 rather than counted as permanent exclusions because the underlying Oracle feature remains valuable.
* Oracle-version gates matter. XE 11.2 cannot validate 12c+/19c+/23ai features even when those features are correct for the TrixDB 19c target.
* `result_streaming.sql` and `unimplemented.sql` should not be treated as Oracle semantic files at all.

Evidence for suspicious classifications was checked against live Oracle containers where possible: XE 11.2 (`oracle-xe-11`) and Oracle Free 23.4 (`trixdb-bench-oracle`). Notable empirical findings are collected in §10.

## 2. Exact corpus format and execution semantics

### 2.1 Authoritative format documentation

The following is the format contract from `tests/corpus/README.md` lines 59-92, quoted verbatim:

> `#` lines are comments. `-- fixture: <SQL>` lines before the first case run once
> on a **direct PostgreSQL connection** (no translation — use PostgreSQL DDL) to
> build extra scaffolding.
>
> ```
> -- case: <unique name within the file>
> -- tag: skip                    (optional) do not run — reserve for connection-wedging cases
> -- setup: <SQL>                 (optional, repeatable) run before the body, not asserted
> -- bind: <type> <value>         (optional, repeatable) positional binds :1 :2 …
> <SQL body — one statement, trailing ; optional>
> <exactly one expectation>
> -- teardown: <SQL>             (optional, repeatable) run after, on the direct connection, errors ignored
> -- verify: <SQL> => <scalar>   (optional) run on an independent connection; asserts one committed scalar
> -- end
> ```
>
> Backend gaps (`# known-gap (mariadb): …`) are comments only. The case still
> runs; list it in `expected-failures.<backend>` until it is mapped.
>
> ### Expectations
>
> | directive | meaning |
> |-----------|---------|
> | `-- expect:` … `-- end` | the rows returned, one per line, columns joined by ` \| `, `NULL` written as `NULL`, bytes as `0x…`; an empty block means no rows |
> | `-- rowcount: <n>` | DML; assert *n* rows affected |
> | `-- error: <token>` | fails with error text containing `<token>` (case-insensitive) — e.g. `ORA-00001` |
> | `-- expect-regex: <pattern>` | rendered result matches a small regex (`^ $ . \d [...] * + \|`) |
> | `-- ok` | succeeds; rows not inspected |
>
> ### Bind types
>
> `int`, `float`, `str`, `null`, `bytes <hex>`, `date <YYYY-MM-DD[ HH:MM:SS]>`.

The parser in `tests/corpus.rs` lines 1178-1338 implements a few details not documented in that block:

* `-- rows: N` means exactly `N` rows are returned, without inspecting values (`Expect::RowsExactly`, lines 1143-1147 and 859-865). It is used only for streaming-scale probes.
* `-- setup?: <SQL>` is a setup statement allowed to fail. There is one use, in `transactions::statement_error_does_not_roll_back_prior_work`.
* `-- concurrent: <SQL>` executes on the direct/admin connection in the middle of setup. There are three uses, all in `transactions_concurrency.sql`.
* `-- error: <token>` supports a forbidden suffix: `-- error: <must contain> ~ <must NOT contain>` (lines 879-902).
* `# requires-pg: N` is a PostgreSQL-backend floor, not an Oracle-version marker. Only `merge_upsert.sql` uses it (`N=15`, because PostgreSQL MERGE arrived in PG15).
* Duplicate case names inside a file are rejected. The body must be nonempty and exactly one expectation is required.
* A trailing semicolon is stripped from the one-statement SQL body.

### 2.2 Real examples of every important shape

Plain exact rows (`ansi_aggregates::count_star`):

```sql
-- case: count_star
SELECT COUNT(*) FROM people
-- expect:
4
-- end
```

Typed positional bind (`binds::positional_number_bind`):

```sql
-- case: positional_number_bind
-- bind: int 3
SELECT name FROM people WHERE id = :1
-- expect:
Linus
-- end
```

Independent committed-state verification (`dml::commit_makes_insert_visible_to_other_connection`):

```sql
-- case: commit_makes_insert_visible_to_other_connection
-- setup: INSERT INTO people (id, name, team_id) VALUES (21, 'Committed', 2)
-- setup: COMMIT
-- teardown: DELETE FROM people WHERE id = 21
SELECT name FROM people WHERE id = 21
-- verify: SELECT count(*) FROM people WHERE id = 21 => 1
-- expect:
Committed
-- end
```

Concurrent second session (`transactions_concurrency::committed_row_visible_to_next_statement`):

```sql
-- case: committed_row_visible_to_next_statement
# A session that has read once (a transaction is open) still sees another
# session's later commit on its next statement — it must not be pinned to the
# snapshot of its first read.
-- setup: CREATE TABLE cc_vis (n NUMBER)
-- setup: SELECT COUNT(*) FROM cc_vis
-- concurrent: INSERT INTO corpus.cc_vis VALUES (1)
-- teardown: DROP TABLE IF EXISTS cc_vis
SELECT COUNT(*) FROM cc_vis
-- expect:
1
-- end
```

Error token with forbidden backend token (`error_codes::error_message_has_no_sqlstate_prefix`):

```sql
-- case: error_message_has_no_sqlstate_prefix
INSERT INTO people (id, name, team_id) VALUES (1, 'Dup', 1)
-- error: ORA-00001 ~ 23505
-- end
```

Count-only streaming expectation (`result_streaming::fifty_rows`):

```sql
-- case: fifty_rows
SELECT n FROM streaming_rows WHERE n <= 50 ORDER BY n
-- rows: 50
-- end
```

### 2.3 Runner/isolation behavior that the format implicitly depends on

The source harness is not a collection of independent test scripts. Its behavior is part of the format:

* One backend container and one DbSaci proxy are shared for a run; cases execute serially (`README` lines 16-20).
* A committed baseline exists in every session: `teams` `(1 Engineering, 2 Sales, 3 Marketing)` and `people` `(1 Ada/1, 2 Grace/1, 3 Linus/2, 4 Margaret/NULL)`. The exact PostgreSQL bootstrap is `tests/corpus.rs` lines 923-939.
* The Oracle-visible login is user `corpus`; Oracle-style folding means expectations such as `USER` are `CORPUS`.
* A mutating case is rolled back and then reconnected (`tests/corpus.rs` lines 698-735). `-- teardown:` runs on the direct admin/backend connection and errors are ignored. `-- verify:` also runs on that independent backend connection.
* The mutating-case detector is lexical (`INSERT`, `UPDATE`, `DELETE`, `CREATE`, `DROP`, `ALTER`, `MERGE`, `TRUNCATE`, `COMMIT`, `ROLLBACK`, `GRANT`, `REVOKE`, `SET`, `SAVEPOINT`, `RELEASE`, any setup/teardown/verify, or rowcount), lines 741-774. A neutral TrixDB runner should use explicit metadata rather than copying this heuristic exactly.
* `-- concurrent:` currently runs through the admin backend connection, not through a second Oracle-facing session. For TrixDB it should mean a second independent embedded/engine session.
* DbSaci's rollback/reconnect behavior is influenced by proxy implementation details (temporary catalog views, statement savepoints). Do not copy those mechanics; copy only the test isolation contract: cases must be order-independent and committed state must not leak.

### 2.4 Value rendering is part of the golden format

`tests/corpus.rs` lines 1350-1424 render rows as text: columns joined by ` | `, `NULL` as `NULL`, bytes as lowercase `0x` hex, booleans as `true/false`, timestamps using a custom ISO-like rendering. This is a wire-value rendering contract, not SQL itself.

TrixDB should not compare raw display strings produced independently by two engines. For a differential embedded runner, implement a **canonical typed comparison layer**:

* compare nullness, logical type, numeric value/scale, string bytes/code points, raw bytes, date/time fields, interval sign/fields, and time-zone offset/region explicitly;
* only then use the legacy text rendering as a stable serialization for goldens;
* never use Oracle `TO_CHAR` implicit session formatting as the comparison substrate;
* store provenance (`sybil:<file>::<case>`), expectation kind, and any adaptation notes with each ported case.

Row order is a separate golden-stability issue. Oracle does not guarantee result ordering without `ORDER BY`; several corpus queries rely on small-table/insertion scan order or on ROWNUM generation order. Keep the SQL when the point is ROWNUM evaluation, but prefer count-only assertions, ordered derived tables, or explicitly tagged implementation-order-sensitive goldens. Do not let TrixDB "match Oracle" by accident of one scan plan.

## 3. Corpus-wide counts

### 3.1 Files, cases, fixtures, and portable estimates

The `portable` column is the semantic-value estimate described in §1. `excluded as authored` is `cases - portable`. It is a planning estimate, not a claim that no SQL text in the portable bucket needs adaptation.

| file | cases | fixtures | portable estimate | excluded as authored | classification |
|---|---:|---:|---:|---:|---|
| `ansi_aggregates.sql` | 13 | 0 | 11 | 2 | A+B/V |
| `ansi_conditional.sql` | 10 | 0 | 10 | 0 | A |
| `ansi_joins.sql` | 15 | 0 | 15 | 0 | A+V |
| `ansi_select.sql` | 28 | 0 | 27 | 1 | A+B/V |
| `ansi_setops.sql` | 6 | 0 | 6 | 0 | A |
| `ansi_subqueries.sql` | 10 | 0 | 10 | 0 | A |
| `ansi_window.sql` | 23 | 0 | 23 | 0 | A |
| `binds.sql` | 22 | 0 | 20 | 2 | A+W/B |
| `cte.sql` | 6 | 0 | 6 | 0 | A |
| `data_dictionary.sql` | 29 | 4 | 22 | 7 | A+B/E |
| `dml.sql` | 25 | 0 | 22 | 3 | A+B/V |
| `error_codes.sql` | 21 | 0 | 18 | 3 | A+B/W |
| `hierarchical.sql` | 15 | 6 | 15 | 0 | A+T |
| `hr_schema.sql` | 6 | 11 | 6 | 0 | A |
| `identifier_case.sql` | 11 | 0 | 11 | 0 | A |
| `intervals.sql` | 12 | 0 | 12 | 0 | A+E/B-adapt |
| `mariadb_oracle_mode.sql` | 1 | 0 | 1 | 0 | A (backend lane origin) |
| `merge_upsert.sql` | 8 | 3 | 8 | 0 | A |
| `multi_table_insert.sql` | 5 | 2 | 5 | 0 | A+B-fixture |
| `null_semantics.sql` | 12 | 0 | 12 | 0 | A |
| `numeric_semantics.sql` | 26 | 0 | 26 | 0 | A+T |
| `oracle_conversion.sql` | 21 | 0 | 21 | 0 | A+E |
| `oracle_dates.sql` | 36 | 0 | 36 | 0 | A+E |
| `oracle_ddl.sql` | 35 | 0 | 34 | 1 | A+B/V/E |
| `oracle_dialect.sql` | 19 | 0 | 17 | 2 | A+T+B/V |
| `oracle_numbers.sql` | 16 | 0 | 16 | 0 | A |
| `oracle_nvl_decode.sql` | 16 | 0 | 16 | 0 | A+B-adapt |
| `oracle_strings.sql` | 36 | 0 | 36 | 0 | A+V |
| `outer_join.sql` | 14 | 6 | 14 | 0 | A+T |
| `pagination.sql` | 20 | 1 | 20 | 0 | A+T+V/E |
| `pivot.sql` | 5 | 6 | 5 | 0 | A |
| `plsql.sql` | 23 | 0 | 23 | 0 | A+B-fixture |
| `pseudocolumns_session.sql` | 13 | 0 | 13 | 0 | A+B/E |
| `quoting_identifiers.sql` | 15 | 0 | 15 | 0 | A |
| `regexp.sql` | 11 | 0 | 11 | 0 | A |
| `result_streaming.sql` | 11 | 1 | 0 | 11 | W/B/X |
| `schemas.sql` | 11 | 7 | 9 | 2 | A+B/E |
| `sequences.sql` | 10 | 0 | 10 | 0 | A+V |
| `time_zones.sql` | 11 | 3 | 8 | 3 | A/W/B/E |
| `transactions.sql` | 12 | 0 | 12 | 0 | A |
| `transactions_concurrency.sql` | 6 | 0 | 6 | 0 | A+H |
| `translator_review.sql` | 25 | 8 | 25 | 0 | T/A+V |
| `triggers.sql` | 8 | 4 | 8 | 0 | A+B-fixture |
| `types.sql` | 41 | 0 | 35 | 6 | A/W/B/V |
| `unimplemented.sql` | 2 | 0 | 0 | 2 | X |
| `views.sql` | 8 | 6 | 8 | 0 | A |
| **total** | **729** | **68** | **684** | **45** | |

Classification letters: **A** portable Oracle semantics; **T** translation/proxy-shaped probe but valid Oracle surface; **W** wire/client/driver probe; **B** backend-specific SQL/expectation; **V** Oracle-version-gated; **E** environment/privilege/NLS/time-zone dependent; **X** corpus/harness artifact; **H** harness concurrency requirement.

### 3.2 Directive and expectation totals

| directive | count | notes |
|---|---:|---|
| `-- fixture` | 68 | file-level direct-backend DDL/DML, not per-case setup |
| `-- setup` | 320 | repeatable per-case pre-statements |
| `-- setup?` | 1 | one tolerate-failure setup statement |
| `-- concurrent` | 3 | three second-session statements |
| `-- teardown` | 58 | best-effort admin/direct-connection cleanup |
| `-- bind` | 30 | typed bind declarations across 22 bind cases and a few others |
| `-- verify` | 4 | independent committed scalar checks |
| `-- expect` | 641 | exact row-value golden blocks |
| `-- expect-regex` | 4 | small-regex row rendering checks |
| `-- rows` | 11 | exact row count only, values ignored |
| `-- rowcount` | 20 | DML rows-affected checks |
| `-- error` | 37 | case-insensitive error substring checks |
| `-- ok` | 16 | success-only checks |

The six expectation forms sum to **729**, exactly the number of cases. There are **729 `-- case:` directives**; `-- rows:` is distinct from `-- expect:` even though both concern result rows.

## 4. Per-file inventory and portability notes

Each subsection lists every case name exactly as authored, then quotes two or three representative cases verbatim. The quoted cases are examples of format and semantics, not a statement that every line is valid Oracle as written.

### 4.1 `ansi_aggregates.sql` — 13 cases

* Classification: **A+B/V**; portable estimate **11/13**.
* Directive use: fixtures 0, setup 0, teardown 0, binds 0, verify 0, exact expects 13, errors 0, rowcounts 0.
* Port assessment: Core aggregate semantics are portable. `STRING_AGG` is PostgreSQL spelling; Oracle uses `LISTAGG`. `group_by_expression` projects a boolean predicate (`dummy = 'X'`), which is not valid pre-23ai Oracle and does not produce numeric 1/0 in 23ai.

<details><summary>Full case index (13)</summary>

```text
count_star
count_column_skips_null
sum
avg_is_fractional
min_max
group_by_counts
group_by_having
count_distinct
aggregate_over_empty_set_is_null
count_over_empty_set_is_zero
group_by_expression
sum_filtered
string_agg_ordered
```
</details>

Representative verbatim cases:

```sql
-- case: count_star
SELECT COUNT(*) FROM people
-- expect:
4
-- end
```

```sql
-- case: group_by_counts
SELECT team_id, COUNT(*) FROM people WHERE team_id IS NOT NULL GROUP BY team_id ORDER BY team_id
-- expect:
1 | 2
2 | 1
-- end
```

```sql
-- case: string_agg_ordered
SELECT STRING_AGG(name, ',' ORDER BY id) FROM people WHERE team_id = 1
-- expect:
Ada,Grace
-- end
```

### 4.2 `ansi_conditional.sql` — 10 cases

* Classification: **A**; portable estimate **10/10**.
* Directive use: fixtures 0, setup 0, teardown 0, binds 0, verify 0, exact expects 10, errors 0, rowcounts 0.
* Port assessment: Portable Oracle conditional/scalar functions. `CASE`, `COALESCE`, `NULLIF`, `GREATEST`, and `LEAST` are all relevant TrixDB semantics.

<details><summary>Full case index (10)</summary>

```text
searched_case
simple_case
case_no_else_is_null
case_over_rows
coalesce_first_non_null
nullif_equal_gives_null
nullif_unequal_gives_first
greatest
least
greatest_of_strings
```
</details>

Representative verbatim cases:

```sql
-- case: searched_case
SELECT CASE WHEN 1 = 1 THEN 'Y' ELSE 'N' END FROM DUAL
-- expect:
Y
-- end
```

```sql
-- case: greatest
SELECT GREATEST(3, 9, 1, 7) FROM DUAL
-- expect:
9
-- end
```

### 4.3 `ansi_joins.sql` — 15 cases

* Classification: **A+V**; portable estimate **15/15**.
* Directive use: fixtures 0, setup 0, teardown 0, binds 0, verify 0, exact expects 14, errors 0, rowcounts 0.
* Port assessment: Ordinary ANSI joins are portable. `lateral_join` requires Oracle 12c+ and cannot be checked on XE 11.2.

<details><summary>Full case index (15)</summary>

```text
inner_join
inner_join_explicit_keyword
left_join_keeps_unmatched_left
right_join_keeps_unmatched_right
full_outer_join
cross_join_cardinality
three_way_join
join_with_aggregate
self_join_pairs
natural_join
join_using
anti_join_via_not_exists
semi_join_via_in
lateral_join
three_table_join_with_filter
```
</details>

Representative verbatim cases:

```sql
-- case: left_join_keeps_unmatched_left
SELECT p.name, t.name FROM people p LEFT JOIN teams t ON p.team_id = t.id ORDER BY p.id
-- expect:
Ada | Engineering
Grace | Engineering
Linus | Sales
Margaret | NULL
-- end
```

```sql
-- case: lateral_join
SELECT p.name, x.c FROM people p CROSS JOIN LATERAL (SELECT COUNT(*) c FROM people q WHERE q.team_id = p.team_id) x WHERE p.id = 1
-- expect:
Ada | 2
-- end
```

### 4.4 `ansi_select.sql` — 28 cases

* Classification: **A+B/V**; portable estimate **27/28**.
* Directive use: fixtures 0, setup 0, teardown 0, binds 0, verify 0, exact expects 28, errors 0, rowcounts 0.
* Port assessment: Mostly portable projection/filter/order/distinct semantics. `boolean_comparison_scalar` is the one PostgreSQL boolean-projection case. Alias resolution inside expressions and `ORDER BY` edge cases are useful Oracle parser/binder tests.

<details><summary>Full case index (28)</summary>

```text
integer_literal
string_literal
quoted_apostrophe_literal
null_literal
addition
subtraction
multiplication
exact_division
fractional_division
parenthesised_precedence
string_concat_operator
multi_column_projection
where_true
where_false_returns_no_rows
order_by_desc
where_and
where_or
where_in_list
where_between
where_like_prefix
where_is_null
where_is_not_null
distinct_values
column_alias
boolean_comparison_scalar
not_in_list
concat_number_coerces_to_text
order_by_alias_inside_expression
```
</details>

Representative verbatim cases:

```sql
-- case: integer_literal
SELECT 1 FROM DUAL
-- expect:
1
-- end
```

```sql
-- case: boolean_comparison_scalar
SELECT 1 = 1 FROM DUAL
-- expect:
1
-- end
```

```sql
-- case: order_by_alias_inside_expression
SELECT name nm FROM people ORDER BY LENGTH(nm) DESC, nm
-- expect:
Margaret
Grace
Linus
Ada
-- end
```

### 4.5 `ansi_setops.sql` — 6 cases

* Classification: **A**; portable estimate **6/6**.
* Directive use: fixtures 0, setup 0, teardown 0, binds 0, verify 0, exact expects 6, errors 0, rowcounts 0.
* Port assessment: Portable set-operation semantics, including Oracle `MINUS`, union deduplication, union-all multiplicity, intersect, ordering, and NULL treatment.

<details><summary>Full case index (6)</summary>

```text
union_deduplicates
union_all_keeps_duplicates
intersect
except
minus_is_rewritten_to_except
union_of_literals
```
</details>

Representative verbatim cases:

```sql
-- case: minus_is_rewritten_to_except
SELECT id FROM teams MINUS SELECT team_id FROM people WHERE team_id IS NOT NULL ORDER BY 1
-- expect:
3
-- end
```

```sql
-- case: union_deduplicates
SELECT team_id FROM people WHERE team_id IS NOT NULL UNION SELECT id FROM teams ORDER BY 1
-- expect:
1
2
3
-- end
```

### 4.6 `ansi_subqueries.sql` — 10 cases

* Classification: **A**; portable estimate **10/10**.
* Directive use: fixtures 0, setup 0, teardown 0, binds 0, verify 0, exact expects 10, errors 0, rowcounts 0.
* Port assessment: Portable nested-query and correlation coverage: EXISTS, IN/NOT IN, scalar subqueries, nested subqueries, and comparison against ALL/ANY-style shapes.

<details><summary>Full case index (10)</summary>

```text
in_subquery
not_in_subquery
exists_correlated
not_exists
scalar_subquery_in_where
scalar_subquery_in_projection
correlated_scalar_projection
derived_table
derived_table_with_filter
in_subquery_max
```
</details>

Representative verbatim cases:

```sql
-- case: exists_correlated
SELECT p.name FROM people p WHERE EXISTS (SELECT 1 FROM teams t WHERE t.id = p.team_id) ORDER BY p.id
-- expect:
Ada
Grace
Linus
-- end
```

```sql
-- case: correlated_scalar_projection
SELECT p.name, (SELECT t.name FROM teams t WHERE t.id = p.team_id) FROM people p ORDER BY p.id
-- expect:
Ada | Engineering
Grace | Engineering
Linus | Sales
Margaret | NULL
-- end
```

### 4.7 `ansi_window.sql` — 23 cases

* Classification: **A**; portable estimate **23/23**.
* Directive use: fixtures 0, setup 0, teardown 0, binds 0, verify 0, exact expects 23, errors 0, rowcounts 0.
* Port assessment: Portable analytic-function coverage. Keep this group intact: analytic ordering, framing, KEEP, ratios, percentiles, LAG/LEAD, and aggregates-as-analytics are high-value embedded-engine semantics.

<details><summary>Full case index (23)</summary>

```text
row_number
rank_with_ties
dense_rank_with_ties
count_over_partition
running_sum
lag
lead
partitioned_row_number
sum_over_partition
lag_with_offset_and_default
first_value
last_value_with_frame
ntile
running_sum_rows_frame
rank_keep_dense_rank_first
ratio_to_report
count_distinct_over_is_rejected_without_window
listagg_as_analytic
percentile_cont_median
percentile_disc
median_function
cume_dist_over_order
nth_value_window
```
</details>

Representative verbatim cases:

```sql
-- case: row_number
SELECT name, ROW_NUMBER() OVER (ORDER BY id) FROM people ORDER BY id
-- expect:
Ada | 1
Grace | 2
Linus | 3
Margaret | 4
-- end
```

```sql
-- case: rank_keep_dense_rank_first
SELECT MAX(name) KEEP (DENSE_RANK FIRST ORDER BY id) FROM people
-- expect:
Ada
-- end
```

```sql
-- case: percentile_cont_median
SELECT PERCENTILE_CONT(0.5) WITHIN GROUP (ORDER BY id) FROM people
-- expect:
2.5
-- end
```

### 4.8 `binds.sql` — 22 cases

* Classification: **A+W/B**; portable estimate **20/22**.
* Directive use: fixtures 0, setup 1, teardown 0, binds 29, verify 0, exact expects 21, errors 0, rowcounts 1.
* Port assessment: The scalar bind-type cases are portable if TrixDB's neutral runner has typed binds. The repeated/named placeholder cases expose oracle-rs/DbSaci framing quirks but still encode useful binder semantics. `surplus_bind_values_are_ignored` contradicts normal Oracle/driver count checking and should be dropped or inverted into an error test.

<details><summary>Full case index (22)</summary>

```text
positional_number_bind
two_positional_binds
same_value_two_placeholders
string_bind_with_apostrophe_is_escaped
number_bind_arithmetic
float_bind
null_bind_becomes_sql_null
date_bind_roundtrip
bytes_bind_roundtrip
placeholder_inside_string_literal_is_not_a_bind
bind_in_where_and_projection
bind_used_in_insert
bind_insert_lands_in_table
null_bind_is_real_null_through_coalesce
single_placeholder_referenced_twice
named_bind
bind_in_like_pattern
bind_in_in_list
bind_value_that_looks_like_a_placeholder
string_bind_with_single_quote_and_placeholder
named_bind_reused_twice
surplus_bind_values_are_ignored
```
</details>

Representative verbatim cases:

```sql
-- case: positional_number_bind
-- bind: int 3
SELECT name FROM people WHERE id = :1
-- expect:
Linus
-- end
```

```sql
-- case: date_bind_roundtrip
-- bind: date 2024-02-29 13:14:15
SELECT :1 FROM DUAL
-- expect:
2024-02-29 13:14:15
-- end
```

```sql
-- case: surplus_bind_values_are_ignored
-- bind: int 7
-- bind: int 99
SELECT :1 FROM DUAL
-- expect:
7
-- end
```

### 4.9 `cte.sql` — 6 cases

* Classification: **A**; portable estimate **6/6**.
* Directive use: fixtures 0, setup 2, teardown 0, binds 0, verify 0, exact expects 6, errors 0, rowcounts 0.
* Port assessment: Portable WITH clause coverage, including recursive CTEs and use of a CTE in DML. Oracle syntax details (no `RECURSIVE` keyword in the canonical spelling) should be checked when authoring TrixDB cases.

<details><summary>Full case index (6)</summary>

```text
simple_with
with_multiple_ctes
with_aggregate_then_join
recursive_with_counter
recursive_with_hierarchy
with_referenced_twice
```
</details>

Representative verbatim cases:

```sql
-- case: recursive_with_counter
WITH nums (n) AS (
  SELECT 1 FROM DUAL
  UNION ALL
  SELECT n + 1 FROM nums WHERE n < 5
)
SELECT n FROM nums ORDER BY n
-- expect:
1
2
3
4
5
-- end

# Oracle allows a self-referencing CTE without the RECURSIVE keyword.
```

```sql
-- case: recursive_with_hierarchy
-- setup: CREATE TABLE cte_tree (id INT PRIMARY KEY, parent INT)
-- setup: INSERT INTO cte_tree VALUES (1, NULL), (2, 1), (3, 2), (4, 2)
WITH walk (id, depth) AS (
  SELECT id, 1 FROM cte_tree WHERE parent IS NULL
  UNION ALL
  SELECT c.id, w.depth + 1 FROM cte_tree c JOIN walk w ON c.parent = w.id
)
SELECT id, depth FROM walk ORDER BY id
-- expect:
1 | 1
2 | 2
3 | 3
4 | 3
-- end
```

### 4.10 `data_dictionary.sql` — 29 cases

* Classification: **A+B/E**; portable estimate **22/29**.
* Directive use: fixtures 4, setup 7, teardown 0, binds 0, verify 0, exact expects 27, errors 0, rowcounts 0.
* Port assessment: The dictionary surface is real Oracle surface, but many expectations are PostgreSQL-facade artifacts: owner `PUBLIC`, empty stub views, and fixed product/version contents. Port the view-resolution and shape tests, but re-author expectations from real Oracle or make them relational/count/shape assertions. Privileges strongly affect `V$` and `ALL_*` visibility.

<details><summary>Full case index (29)</summary>

```text
dual_is_one_row
user_tables_lists_table
all_tables_has_owner
user_tab_columns_names
all_tab_columns_alias
user_objects_lists_table
user_constraints_has_primary_key
user_indexes_lists_index
user_sequences_lists_sequence
all_sequences_lists_sequence
user_tab_comments
v_version_banner
nls_session_parameters_has_date_format
nls_session_parameters_reflects_date_format_setting
nls_session_parameters_reflects_numeric_and_comparison_settings
user_tables_absent_object
user_tables_sees_new_table_created_in_session
all_tables_owner_is_connected_user_for_session_table
all_users_lists_connected_user
user_tab_columns_counts_people_columns
all_mview_logs_is_queryable_and_empty
all_mview_comments_is_queryable_and_empty
all_object_tables_is_queryable_and_empty
all_indexes_has_domain_index_columns
all_ind_expressions_is_queryable_and_empty
all_triggers_reports_timing_event_action_type
ide_introspection_stub_views_all_resolve_empty
product_component_version_has_a_row
global_name_view_resolves
```
</details>

Representative verbatim cases:

```sql
-- case: user_tables_lists_table
SELECT table_name FROM user_tables WHERE table_name = 'DD_DEMO'
-- expect:
DD_DEMO
-- end
```

```sql
-- case: nls_session_parameters_reflects_date_format_setting
-- setup: ALTER SESSION SET NLS_DATE_FORMAT = 'YYYY-MM-DD'
SELECT value FROM nls_session_parameters WHERE parameter = 'NLS_DATE_FORMAT'
-- expect:
YYYY-MM-DD
-- end
```

```sql
-- case: product_component_version_has_a_row
SELECT status FROM sys.product_component_version
-- expect:
Production
-- end
```

### 4.11 `dml.sql` — 25 cases

* Classification: **A+B/V**; portable estimate **22/25**.
* Directive use: fixtures 0, setup 25, teardown 1, binds 1, verify 2, exact expects 12, errors 3, rowcounts 10.
* Port assessment: Portable DML/transaction visibility coverage. `RETURNING` in the oracle-rs client shape is client/wire-specific here even though Oracle supports the server feature; the two returning cases are excluded as authored. Multi-row `VALUES` is 23ai-only, not valid for the XE 11/19c baseline.

<details><summary>Full case index (25)</summary>

```text
insert_reports_one_row
inserted_row_is_visible_in_session
update_reports_affected_rows
update_changes_value_in_session
delete_reports_affected_rows
delete_removes_row_in_session
update_no_match_reports_zero
unique_violation_surfaces_as_error
foreign_key_violation_surfaces_as_error
not_null_violation_surfaces_as_error
session_recovers_after_statement_error
uncommitted_insert_not_visible_to_other_connection
commit_makes_insert_visible_to_other_connection
rollback_discards_insert
insert_select_copies_rows
insert_multi_row_values
update_from_subquery
correlated_update_only_touches_matches
delete_with_subquery
update_with_returning_clause
insert_with_returning_clause
truncate_empties_table
update_all_rows
delete_all_rows_reports_count
insert_with_default_and_explicit_mix
```
</details>

Representative verbatim cases:

```sql
-- case: insert_reports_one_row
INSERT INTO people (id, name, team_id) VALUES (10, 'Inserted', 2)
-- rowcount: 1
-- end
```

```sql
-- case: commit_makes_insert_visible_to_other_connection
-- setup: INSERT INTO people (id, name, team_id) VALUES (21, 'Committed', 2)
-- setup: COMMIT
-- teardown: DELETE FROM people WHERE id = 21
SELECT name FROM people WHERE id = 21
-- verify: SELECT count(*) FROM people WHERE id = 21 => 1
-- expect:
Committed
-- end
```

```sql
-- case: insert_with_returning_clause
-- setup: CREATE TABLE ret_demo (id NUMBER GENERATED ALWAYS AS IDENTITY, v VARCHAR2(10))
INSERT INTO ret_demo (v) VALUES ('x') RETURNING id
-- rowcount: 1
-- end
```

### 4.12 `error_codes.sql` — 21 cases

* Classification: **A+B/W**; portable estimate **18/21**.
* Directive use: fixtures 0, setup 4, teardown 0, binds 0, verify 0, exact expects 1, errors 20, rowcounts 0.
* Port assessment: Mostly portable Oracle error-code semantics. `pg_sleep` is PostgreSQL-only, SQLSTATE absence is a proxy-formatting concern, and the invalid-regex token is wrong for real Oracle (observed ORA-12725, not ORA-12726). The remaining ORA-nnnnn cases are especially valuable for TrixDB's error mapper.

<details><summary>Full case index (21)</summary>

```text
unique_constraint_violation
foreign_key_violation
not_null_violation
table_does_not_exist
invalid_identifier
invalid_number_conversion
value_too_large_for_column
divisor_is_zero
check_constraint_violation
subquery_returns_too_many_rows
not_enough_values
duplicate_object_name
drop_missing_object
value_larger_than_precision
invalid_datetime_conversion
error_message_has_no_sqlstate_prefix
statement_timeout_is_user_cancel
statement_timeout_recovers_session
ambiguous_column_reference
column_not_a_group_by_expression
invalid_regular_expression
```
</details>

Representative verbatim cases:

```sql
-- case: unique_constraint_violation
INSERT INTO people (id, name, team_id) VALUES (1, 'Dup', 1)
-- error: ORA-00001
-- end
```

```sql
-- case: statement_timeout_is_user_cancel
# known-gap (mariadb): tracked in expected-failures.mariadb — no statement-timeout to ORA-01013 mapping
SELECT pg_sleep(3) FROM DUAL
-- error: ORA-01013
-- end
```

```sql
-- case: invalid_regular_expression
SELECT REGEXP_SUBSTR('abc', '(') FROM DUAL
-- error: ORA-12726
-- end
```

### 4.13 `hierarchical.sql` — 15 cases

* Classification: **A+T**; portable estimate **15/15**.
* Directive use: fixtures 6, setup 1, teardown 1, binds 0, verify 0, exact expects 15, errors 0, rowcounts 0.
* Port assessment: CONNECT BY coverage is pure Oracle semantics and high priority. The `numeric_key_*` cases were originally type-lowering regression probes for DbSaci, but their Oracle-visible behavior is still valid and should be retained.

<details><summary>Full case index (15)</summary>

```text
level_from_dual
walk_down_from_root
level_column
sys_connect_by_path
connect_by_root
connect_by_isleaf
order_siblings_by
walk_up_to_root
level_times_two_from_dual
connect_by_isleaf_in_select_list
connect_by_iscycle_with_nocycle
numeric_key_walk_down
numeric_key_path_and_level
numeric_key_order_siblings
numeric_key_isleaf
```
</details>

Representative verbatim cases:

```sql
-- case: level_from_dual
SELECT LEVEL FROM DUAL CONNECT BY LEVEL <= 4
-- expect:
1
2
3
4
-- end
```

```sql
-- case: sys_connect_by_path
SELECT SYS_CONNECT_BY_PATH(name, '/') AS path
FROM emp_tree START WITH id = 1 CONNECT BY PRIOR id = mgr
ORDER BY id
-- expect:
/King
/King/Jones
/King/Jones/Scott
/King/Jones/Scott/Adams
/King/Blake
/King/Blake/Allen
-- end
```

```sql
-- case: numeric_key_walk_down
SELECT name FROM emp_num START WITH mgr IS NULL CONNECT BY PRIOR id = mgr ORDER BY id
-- expect:
King
Jones
Scott
Adams
Blake
Allen
-- end
```

### 4.14 `hr_schema.sql` — 6 cases

* Classification: **A**; portable estimate **6/6**.
* Directive use: fixtures 11, setup 0, teardown 0, binds 0, verify 0, exact expects 5, errors 0, rowcounts 1.
* Port assessment: Small HR-like integration schema. Portable once the file-level fixture is rewritten as Oracle DDL and single-row inserts. Useful as an end-to-end smoke test, less important than the feature-specific groups.

<details><summary>Full case index (6)</summary>

```text
hr_employee_count
hr_president_salary
hr_join_department
hr_nvl_commission_style
hr_decode_job
hr_insert_and_rollback
```
</details>

Representative verbatim cases:

```sql
-- case: hr_join_department
SELECT e.last_name, d.department_name FROM hr_employees e JOIN hr_departments d ON d.department_id = e.department_id WHERE e.employee_id = 100
-- expect:
King | Administration
-- end
```

```sql
-- case: hr_insert_and_rollback
INSERT INTO hr_employees (employee_id, first_name, last_name, email, hire_date, job_id, salary, department_id) VALUES (200, 'Jennifer', 'Whalen', 'JWHALEN', DATE '2003-09-17', 'AD_ASST', 4400, 10)
-- rowcount: 1
-- end
```

### 4.15 `identifier_case.sql` — 11 cases

* Classification: **A**; portable estimate **11/11**.
* Directive use: fixtures 0, setup 15, teardown 11, binds 0, verify 0, exact expects 9, errors 0, rowcounts 1.
* Port assessment: Portable Oracle identifier-folding semantics. This is critical TrixDB surface: unquoted identifiers fold uppercase, quoted identifiers preserve case, and dictionary exposure must match.

<details><summary>Full case index (11)</summary>

```text
mixed_case_spellings_reach_one_table
drop_table_with_other_spelling
view_name_resolves_in_any_case
foreign_key_reference_in_other_case
sequence_in_other_case
table_alias_in_other_case
quoted_mixed_case_name_is_exact
quoted_upper_case_is_the_unquoted_name
dictionary_reports_oracle_names
hibernate_sequence_probe
sys_qualified_dictionary_view
```
</details>

Representative verbatim cases:

```sql
-- case: mixed_case_spellings_reach_one_table
-- setup: CREATE TABLE IdCase_T (Id NUMBER, Name VARCHAR2(10))
-- setup: INSERT INTO idcase_t VALUES (1, 'a')
-- teardown: DROP TABLE IF EXISTS idcase_t
SELECT ID, name FROM IDCASE_T
-- expect:
1 | a
-- end
```

```sql
-- case: quoted_upper_case_is_the_unquoted_name
-- setup: CREATE TABLE idc_q (v NUMBER)
-- setup: INSERT INTO idc_q VALUES (3)
-- teardown: DROP TABLE IF EXISTS idc_q
SELECT "V" FROM "IDC_Q"
-- expect:
3
-- end
```

### 4.16 `intervals.sql` — 12 cases

* Classification: **A+E**; portable estimate **12/12**.
* Directive use: fixtures 0, setup 0, teardown 0, binds 0, verify 0, exact expects 12, errors 0, rowcounts 0.
* Port assessment: Portable Oracle interval arithmetic and extraction, with one important wrong expectation: `numtoyminterval_months` expects clamping of 2024-01-31 plus one month to 2024-02-29, but real XE11 raises ORA-01839 for that exact expression. Re-author it as an error case or choose a date where the result exists. Raw interval text rendering also needs canonical typed comparison because Oracle's display width/precision differs from the corpus string shape.

<details><summary>Full case index (12)</summary>

```text
interval_day_to_second_add
interval_hour_add
interval_year_to_month
interval_minute_literal
numtodsinterval_hours
numtoyminterval_months
sysdate_minus_days_is_a_date
fraction_of_day_arithmetic
interval_difference_of_timestamps
interval_day_to_second_result_column
interval_year_to_month_result_column
negative_interval_result_column
```
</details>

Representative verbatim cases:

```sql
-- case: interval_year_to_month
SELECT TO_CHAR(DATE '2024-01-15' + INTERVAL '1-6' YEAR TO MONTH, 'YYYY-MM-DD') FROM DUAL
-- expect:
2025-07-15
-- end
```

```sql
-- case: interval_day_to_second_result_column
SELECT CAST('9 06:30:00' AS INTERVAL DAY TO SECOND) FROM DUAL
-- expect:
+09 06:30:00.000000
-- end
```

### 4.17 `mariadb_oracle_mode.sql` — 1 cases

* Classification: **A (backend lane origin)**; portable estimate **1/1**.
* Directive use: fixtures 0, setup 2, teardown 0, binds 0, verify 0, exact expects 1, errors 0, rowcounts 0.
* Port assessment: Despite the file name, the asserted behavior (`DBMS_OUTPUT.PUT_LINE` as an Oracle package call) is valid Oracle surface. In DbSaci it is a MariaDB-oracle-mode lane test; for TrixDB treat it as an Oracle package/procedure case.

<details><summary>Full case index (1)</summary>

```text
oracle_package_function
```
</details>

Representative verbatim cases:

```sql
-- case: oracle_package_function
-- setup: CREATE OR REPLACE PACKAGE dbsaci_pkg AS FUNCTION answer RETURN NUMBER; END;
-- setup: CREATE OR REPLACE PACKAGE BODY dbsaci_pkg AS FUNCTION answer RETURN NUMBER AS BEGIN RETURN 42; END; END;
SELECT dbsaci_pkg.answer() FROM DUAL
-- expect:
42
-- end
```

### 4.18 `merge_upsert.sql` — 8 cases

* Classification: **A**; portable estimate **8/8**.
* Directive use: fixtures 3, setup 26, teardown 0, binds 0, verify 0, exact expects 7, errors 0, rowcounts 1.
* Port assessment: Portable Oracle MERGE coverage. PG15 is only a DbSaci backend floor (`# requires-pg: 15`) and irrelevant to TrixDB. Rowcount semantics and matched/delete/insert branches are valuable.

<details><summary>Full case index (8)</summary>

```text
merge_update_reports_rowcount
merge_updates_the_row
merge_inserts_when_not_matched
merge_both_branches
merge_matched_delete_clause
merge_without_unique_key_honours_on
merge_update_where_and_insert_where
merge_delete_only_updated_rows
```
</details>

Representative verbatim cases:

```sql
-- case: merge_update_reports_rowcount
-- setup: TRUNCATE mtgt
-- setup: INSERT INTO mtgt (id, val) VALUES (1, 'old')
MERGE INTO mtgt d USING (SELECT 1 AS id, 'new' AS val FROM DUAL) s ON (d.id = s.id)
WHEN MATCHED THEN UPDATE SET d.val = s.val
-- rowcount: 1
-- end
```

```sql
-- case: merge_matched_delete_clause
-- setup: TRUNCATE mtgt
-- setup: INSERT INTO mtgt (id, val) VALUES (1, 'keep'), (2, 'drop')
-- setup: MERGE INTO mtgt d USING (SELECT 2 AS id FROM DUAL) s ON (d.id = s.id) WHEN MATCHED THEN UPDATE SET d.val = 'updated' DELETE WHERE d.val = 'updated'
SELECT id FROM mtgt ORDER BY id
-- expect:
1
-- end

# MERGE semantics from the 0.3.0 translator review (no unique key on the
# target, UPDATE/INSERT WHERE filters, DELETE WHERE after UPDATE).
```

### 4.19 `multi_table_insert.sql` — 5 cases

* Classification: **A+B-fixture**; portable estimate **5/5**.
* Directive use: fixtures 2, setup 12, teardown 0, binds 0, verify 0, exact expects 5, errors 0, rowcounts 0.
* Port assessment: Oracle multitable INSERT semantics are portable. Some setup uses PostgreSQL `generate_series`; replace it with `CONNECT BY LEVEL` or another Oracle row generator without changing the asserted INSERT ALL/FIRST behavior.

<details><summary>Full case index (5)</summary>

```text
insert_all_unconditional
insert_all_two_rows_land
insert_all_into_two_tables
insert_first_conditional
insert_all_from_select
```
</details>

Representative verbatim cases:

```sql
-- case: insert_all_unconditional
-- setup: TRUNCATE mti_a
-- setup: INSERT ALL INTO mti_a (id, v) VALUES (1, 'x') INTO mti_a (id, v) VALUES (2, 'y') SELECT 1 FROM DUAL
SELECT id, v FROM mti_a ORDER BY id
-- expect:
1 | x
2 | y
-- end
```

```sql
-- case: insert_first_conditional
-- setup: TRUNCATE mti_a
-- setup: TRUNCATE mti_b
-- setup: INSERT FIRST WHEN id <= 2 THEN INTO mti_a (id, v) VALUES (id, v) ELSE INTO mti_b (id, v) VALUES (id, v) SELECT g AS id, 'r' AS v FROM generate_series(1,4) g
SELECT count(*) FROM mti_a
-- expect:
2
-- end
```

### 4.20 `null_semantics.sql` — 12 cases

* Classification: **A**; portable estimate **12/12**.
* Directive use: fixtures 0, setup 2, teardown 0, binds 0, verify 0, exact expects 12, errors 0, rowcounts 0.
* Port assessment: Core Oracle three-valued-logic and empty-string-as-NULL coverage. This file should be ported essentially verbatim apart from fixture typing.

<details><summary>Full case index (12)</summary>

```text
empty_string_is_null
empty_string_literal_is_null_in_predicate
concat_ignores_null_operand
concat_function_ignores_null
length_of_empty_string_is_null
nvl_type_unification_number_to_string
not_in_with_null_yields_no_rows
null_compared_with_equals_is_unknown
coalesce_still_distinguishes_null_from_empty
insert_empty_string_stores_null
order_by_nulls_last_default_desc
aggregate_ignores_nulls
```
</details>

Representative verbatim cases:

```sql
-- case: empty_string_is_null
SELECT NVL('', 'was null') FROM DUAL
-- expect:
was null
-- end
```

```sql
-- case: not_in_with_null_yields_no_rows
SELECT COUNT(*) FROM people WHERE team_id NOT IN (1, NULL)
-- expect:
0
-- end
```

### 4.21 `numeric_semantics.sql` — 26 cases

* Classification: **A+T**; portable estimate **26/26**.
* Directive use: fixtures 0, setup 2, teardown 0, binds 0, verify 0, exact expects 24, errors 2, rowcounts 0.
* Port assessment: Oracle NUMBER semantics are portable and high priority. Several small-fraction cases began as PostgreSQL NUMERIC wire-decoder probes, but the expected arithmetic results are still correct Oracle-visible behavior and should be kept as engine tests.

<details><summary>Full case index (26)</summary>

```text
division_is_always_float
integer_operands_still_divide_as_float
division_result_of_evenly_divisible
modulo_of_negative
remainder_function
round_half_away_from_zero
round_to_negative_scale
trunc_to_negative_scale
number_trailing_zeros_are_trimmed
number_rounds_to_declared_scale
large_number_precision
division_by_zero_raises
string_to_number_implicit
non_numeric_string_arithmetic_errors
power_returns_number
exact_decimal_sum
small_fraction_five_hundredths
small_fraction_nine_cents
small_fraction_one_thousandth
fraction_with_leading_zero_group
fraction_tiny
money_like_value
negative_small_fraction
very_large_number_across_many_groups
large_number_with_fraction
sum_of_cents_stays_exact
```
</details>

Representative verbatim cases:

```sql
-- case: division_is_always_float
SELECT 10 / 4 FROM DUAL
-- expect:
2.5
-- end
```

```sql
-- case: small_fraction_five_hundredths
SELECT CAST(0.05 AS NUMBER(10,2)) FROM DUAL
-- expect:
0.05
-- end
```

```sql
-- case: sum_of_cents_stays_exact
-- setup: CREATE TABLE cents (amt NUMBER(10,2))
-- setup: INSERT INTO cents (amt) VALUES (0.01), (0.02), (0.03), (0.09)
SELECT SUM(amt) FROM cents
-- expect:
0.15
-- end
```

### 4.22 `oracle_conversion.sql` — 21 cases

* Classification: **A+E**; portable estimate **21/21**.
* Directive use: fixtures 0, setup 0, teardown 0, binds 0, verify 0, exact expects 21, errors 0, rowcounts 0.
* Port assessment: Mostly portable conversion functions. Cases depending on implicit string-to-date conversion are NLS/session-format sensitive; pin `NLS_DATE_FORMAT` in setup or rewrite to explicit `TO_DATE`/DATE literals. RAW/HEX conversion is portable.

<details><summary>Full case index (21)</summary>

```text
to_char_integer
to_char_negative
to_char_date_format
to_char_date_month_name
to_number_text
to_number_decimal_text
to_date_iso
to_date_custom_format
cast_text_to_number
cast_number_to_float
cast_string_to_date
implicit_number_to_string_in_concat
implicit_string_to_number_in_where
implicit_string_to_date_comparison
to_number_with_format_mask
to_number_currency
to_char_number_leading_zero
to_char_number_rounds
cast_number_to_varchar2
cast_timestamp_to_date_drops_fraction
hextoraw_and_rawtohex_roundtrip
```
</details>

Representative verbatim cases:

```sql
-- case: to_date_custom_format
SELECT TO_DATE('02/29/2024', 'MM/DD/YYYY') FROM DUAL
-- expect:
2024-02-29
-- end
```

```sql
-- case: implicit_string_to_date_comparison
SELECT COUNT(*) FROM (SELECT DATE '2024-01-01' d FROM DUAL) WHERE d = '2024-01-01'
-- expect:
1
-- end
```

```sql
-- case: hextoraw_and_rawtohex_roundtrip
SELECT RAWTOHEX(HEXTORAW('DEADBEEF')) FROM DUAL
-- expect:
DEADBEEF
-- end
```

### 4.23 `oracle_dates.sql` — 36 cases

* Classification: **A+E**; portable estimate **36/36**.
* Directive use: fixtures 0, setup 0, teardown 0, binds 0, verify 0, exact expects 33, errors 0, rowcounts 0.
* Port assessment: Large, valuable Oracle DATE semantics group. Most cases are portable. Formatting and day/month language output must pin NLS settings; implicit string/date comparisons need explicit formats for reproducibility.

<details><summary>Full case index (36)</summary>

```text
add_months_forward
add_months_backward
add_months_end_of_month_clamps
add_months_leap_year
last_day_february_leap
last_day_february_common
next_day_named
months_between_shape
months_between_whole
extract_year
extract_month
date_plus_integer
date_difference_in_days
trunc_date_to_month
trunc_date_to_year
sysdate_returns_a_value
current_date_returns_a_value
date_literal_roundtrip
timestamp_literal_has_time
sysdate_minus_number_is_days
to_char_full_timestamp
to_char_day_of_week_number
to_char_iso_week
to_char_quarter
to_char_julian
to_char_fm_number_mask
to_char_currency_mask
to_date_with_time
to_date_month_abbrev
trunc_date_to_day_strips_time
trunc_date_to_iso_year
round_date_to_month_up
last_day_of_month_plus_days
months_between_same_day
greatest_of_dates
extract_from_timestamp
```
</details>

Representative verbatim cases:

```sql
-- case: add_months_end_of_month_clamps
SELECT ADD_MONTHS(DATE '2003-01-31', 1) FROM DUAL
-- expect:
2003-02-28
-- end
```

```sql
-- case: months_between_shape
SELECT MONTHS_BETWEEN(DATE '2003-07-01', DATE '2003-03-14') FROM DUAL
-- expect-regex: ^3\.58
-- end
```

```sql
-- case: to_char_day_of_week_number
SELECT TO_CHAR(DATE '2024-03-04', 'D') FROM DUAL
-- expect:
2
-- end
```

### 4.24 `oracle_ddl.sql` — 35 cases

* Classification: **A+B/V/E**; portable estimate **34/35**.
* Directive use: fixtures 0, setup 71, teardown 7, binds 0, verify 0, exact expects 25, errors 4, rowcounts 4.
* Port assessment: Mostly portable Oracle DDL surface. `default_on_null` is 12c+. `REFRESH MATERIALIZED VIEW` is PostgreSQL syntax and must become `DBMS_MVIEW.REFRESH`/atomic refresh or be rewritten. Some idempotent-redeclare behavior is DbSaci compatibility policy rather than native Oracle DDL and needs review before porting. Two error expectations are PostgreSQL-worded rather than Oracle-worded: `varchar2_length_enforced` should use ORA-12899/`value too large`, and `unique_function_based_index` should use ORA-00001/`unique constraint`, not the substring `duplicate`.

<details><summary>Full case index (35)</summary>

```text
create_table_with_oracle_types
oracle_typed_table_accepts_insert
oracle_typed_table_roundtrips_values
number_column_reports_as_number
date_default_populates
date_column_keeps_time_of_day
not_null_enable_inline_constraint
create_then_drop
varchar2_length_enforced
varchar2_char_semantics_length
timestamp_with_precision
number_star_is_float
default_on_null
virtual_column
add_column
modify_column_type
create_table_as_select
composite_primary_key
comment_on_column
materialized_view_build_and_refresh
rename_column
drop_parenthesised_columns
set_unused_hides_columns
modify_default
add_and_drop_constraint
physical_storage_clauses_ignored
synonym_is_a_view_over_target
create_or_replace_synonym
drop_synonym
global_temporary_table_delete_rows
global_temporary_table_redeclare_is_idempotent
comment_on_table_and_column
function_based_index_upper
function_based_index_expression
unique_function_based_index
```
</details>

Representative verbatim cases:

```sql
-- case: create_table_with_oracle_types
CREATE TABLE ddl_types (id NUMBER(10) PRIMARY KEY, label VARCHAR2(30) NOT NULL, note CLOB, created_at DATE DEFAULT SYSDATE)
-- rowcount: 0
-- end
```

```sql
-- case: materialized_view_build_and_refresh
-- setup: CREATE MATERIALIZED VIEW ddl_mv AS SELECT id, name FROM people WHERE team_id = 1
-- setup: REFRESH MATERIALIZED VIEW ddl_mv
SELECT name FROM ddl_mv ORDER BY id
-- expect:
Ada
Grace
-- end
```

```sql
-- case: global_temporary_table_redeclare_is_idempotent
-- setup: CREATE GLOBAL TEMPORARY TABLE gtt_idem (id NUMBER) ON COMMIT PRESERVE ROWS
CREATE GLOBAL TEMPORARY TABLE gtt_idem (id NUMBER) ON COMMIT PRESERVE ROWS
-- ok
-- teardown: DROP TABLE IF EXISTS gtt_idem
-- end
```

### 4.25 `oracle_dialect.sql` — 19 cases

* Classification: **A+T+B/V**; portable estimate **17/19**.
* Directive use: fixtures 0, setup 4, teardown 0, binds 0, verify 0, exact expects 18, errors 1, rowcounts 0.
* Port assessment: A mixture of real Oracle dialect (`ROWNUM`, DUAL, hierarchical operators, parenthesised queries) and DbSaci routing/size probes. Keep valid Oracle SQL even when the original motivation was a translator bug. `fetch_first` is 12c+. `large_result_set_streams_back` is a small scale/streaming probe with PostgreSQL `generate_series`, not needed for semantic parity. `session_survives_a_statement_error` is excluded as authored because live XE11 accepts `SELECT COUNT(*) ... ORDER BY id`; no Oracle error occurs. Its sibling `recovers_after_prior_error` is also weak unless re-authored to cause its own failure first.

<details><summary>Full case index (19)</summary>

```text
dual_scalar
rownum_limits_result
rownum_strict_less_than
rownum_one_row
rownum_then_order_by_applies_rownum_first
legacy_outer_join_left
legacy_outer_join_with_filter
minus_operator
session_survives_a_statement_error
recovers_after_prior_error
fetch_first_rows_only
large_result_set_streams_back
dual_schema_qualified
dual_with_alias
dual_in_multi_table_from
parenthesised_select_is_still_a_query
parenthesised_union
column_named_like_a_keyword
unquoted_column_named_date
```
</details>

Representative verbatim cases:

```sql
-- case: rownum_then_order_by_applies_rownum_first
SELECT name FROM people WHERE ROWNUM <= 2 ORDER BY id
-- expect:
Ada
Grace
-- end
```

```sql
-- case: parenthesised_select_is_still_a_query
(SELECT 1 FROM DUAL)
-- expect:
1
-- end
```

```sql
-- case: large_result_set_streams_back
SELECT COUNT(*) FROM (SELECT generate_series(1, 500) FROM DUAL) q
-- expect:
500
-- end

# --- Probes of the DUAL rewrite (only bare unaliased single `dual` in from[0]
# is dropped) and the first-keyword query/DML routing in server.rs.
```

### 4.26 `oracle_numbers.sql` — 16 cases

* Classification: **A**; portable estimate **16/16**.
* Directive use: fixtures 0, setup 0, teardown 0, binds 0, verify 0, exact expects 16, errors 0, rowcounts 0.
* Port assessment: Portable numeric functions: rounding/truncation, sign/ceil/floor/mod/power, bit operations, width/scale behavior. High-value oracle for TrixDB NUMBER implementation.

<details><summary>Full case index (16)</summary>

```text
mod
abs
ceil
floor
power
sqrt
sign_negative
sign_zero
round_half
round_no_scale
trunc_scale
trunc_no_scale
bitand
negative_literal
large_integer
negative_decimal
```
</details>

Representative verbatim cases:

```sql
-- case: round_half
SELECT ROUND(12.345, 2) FROM DUAL
-- expect:
12.35
-- end
```

```sql
-- case: bitand
SELECT BITAND(5, 1), BITAND(5, 2), BITAND(5, 4) FROM DUAL
-- expect:
1 | 0 | 4
-- end
```

### 4.27 `oracle_nvl_decode.sql` — 16 cases

* Classification: **A+B-adapt**; portable estimate **16/16**.
* Directive use: fixtures 0, setup 0, teardown 0, binds 0, verify 0, exact expects 16, errors 0, rowcounts 0.
* Port assessment: NVL/NVL2/DECODE/LNNVL/COALESCE semantics are portable. `NANVL(CAST('NaN' AS DOUBLE PRECISION), ...)` is not valid Oracle spelling/behavior on XE 11.2; use `BINARY_DOUBLE` for the NaN case. That is a small authored-SQL correction, not a reason to discard the group.

<details><summary>Full case index (16)</summary>

```text
nvl_returns_fallback_on_null
nvl_returns_value_when_present
nvl_numeric
nvl_over_column
nvl2_non_null_picks_second
nvl2_null_picks_third
decode_match_first
decode_match_second
decode_default
decode_no_default_no_match_is_null
decode_matches_null_argument
decode_over_rows
lnnvl_filters_false_and_null_rows
nanvl_passes_number
nanvl_replaces_nan
coalesce_multi
```
</details>

Representative verbatim cases:

```sql
-- case: decode_match_first
SELECT DECODE(1, 1, 'one', 2, 'two', 'other') FROM DUAL
-- expect:
one
-- end
```

```sql
-- case: nanvl_replaces_nan
# known-gap (mariadb): tracked in expected-failures.mariadb — MariaDB has no NaN value in DOUBLE arithmetic
SELECT NANVL(CAST('NaN' AS DOUBLE PRECISION), 1) FROM DUAL
-- expect:
1
-- end
```

### 4.28 `oracle_strings.sql` — 36 cases

* Classification: **A+V**; portable estimate **36/36**.
* Directive use: fixtures 0, setup 0, teardown 0, binds 0, verify 0, exact expects 36, errors 0, rowcounts 0.
* Port assessment: Portable Oracle string-function coverage. `LISTAGG(DISTINCT ...)` is version-gated (19c-era feature; absent in XE 11.2), while ordinary LISTAGG and the rest are broadly portable.

<details><summary>Full case index (36)</summary>

```text
upper
lower
initcap
length
substr_positive
substr_to_end
instr_basic
instr_nth_occurrence
instr_not_found
instr_from_negative_start
lpad
rpad
ltrim_set
rtrim_set
trim_both
replace
translate
reverse
ascii
chr
concat_two_args
concat_pipes_three
substr_negative_start
substr_negative_start_to_end
instr_negative_start
trim_leading_char
trim_trailing_char
trim_both_char
listagg_basic
listagg_grouped
listagg_distinct
translate_remove_chars
substr_with_length_beyond_end
rpad_truncates_when_shorter
ascii_of_multichar_takes_first
nvl_on_empty_concat
```
</details>

Representative verbatim cases:

```sql
-- case: instr_nth_occurrence
SELECT INSTR('abcabcabc', 'bc', 1, 2) FROM DUAL
-- expect:
5
-- end
```

```sql
-- case: listagg_distinct
SELECT LISTAGG(DISTINCT team_id, ',') WITHIN GROUP (ORDER BY team_id) FROM people WHERE team_id IS NOT NULL
-- expect:
1,2
-- end
```

```sql
-- case: translate_remove_chars
SELECT TRANSLATE('a1b2c3', '0123456789', ' ') FROM DUAL
-- expect:
abc
-- end
```

### 4.29 `outer_join.sql` — 14 cases

* Classification: **A+T**; portable estimate **14/14**.
* Directive use: fixtures 6, setup 0, teardown 0, binds 0, verify 0, exact expects 14, errors 0, rowcounts 0.
* Port assessment: Legacy `(+)` outer-join semantics are pure Oracle surface and should be ported. Several formatting/literal cases were adversarial tests for DbSaci's text rewrite, but they remain valid Oracle parser inputs and are useful robustness cases.

<details><summary>Full case index (14)</summary>

```text
single_predicate_left
single_predicate_with_filter
marker_on_left_is_right_join
two_predicate_outer_join
outer_join_with_constant_predicate
three_table_mixed_joins
outer_join_in_predicate
count_with_outer_join
single_predicate_but_lowercase_keywords
single_predicate_with_newlines
single_predicate_extra_whitespace
outer_join_with_third_non_joined_table
subquery_in_from_beside_outer_join
string_literal_containing_from_keyword
```
</details>

Representative verbatim cases:

```sql
-- case: single_predicate_left
SELECT e.name, d.name FROM oj_emp e, oj_dept d WHERE e.dept_id = d.id (+) ORDER BY e.id
-- expect:
Ada | Eng
Grace | Eng
Linus | Sales
Nobody | NULL
-- end
```

```sql
-- case: two_predicate_outer_join
SELECT e.name, d.name FROM oj_emp e, oj_dept d
WHERE e.dept_id = d.id (+) AND e.region = d.region (+)
ORDER BY e.id
-- expect:
Ada | Eng
Grace | Eng
Linus | Sales
Nobody | NULL
-- end
```

```sql
-- case: string_literal_containing_from_keyword
SELECT e.name, 'hired from agency' AS note FROM oj_emp e, oj_dept d
WHERE e.dept_id = d.id (+) AND e.id = 1
-- expect:
Ada | hired from agency
-- end
```

### 4.30 `pagination.sql` — 20 cases

* Classification: **A+T+V/E**; portable estimate **20/20**.
* Directive use: fixtures 1, setup 0, teardown 0, binds 0, verify 0, exact expects 18, errors 0, rowcounts 0.
* Port assessment: Classic ROWNUM pagination is portable and important. `FETCH FIRST/OFFSET/WITH TIES` cases are 12c+ and cannot run on XE 11.2. Some `rownum_*` shapes are translator-rewrite probes; keep them because Oracle must parse and evaluate those predicates honestly. Fixture `generate_series` must be replaced. Be careful with cases that filter ROWNUM before any ORDER BY: Oracle does not guarantee a base-table scan order, so exact row identity can be access-path dependent even though row-count behavior is stable. Prefer deterministic ordered subqueries where row identity is asserted.

<details><summary>Full case index (20)</summary>

```text
rownum_le_limits
rownum_lt_is_one_based
rownum_equals_one
rownum_equals_one_with_predicate
rownum_greater_than_one_is_always_empty
rownum_in_projection
classic_nested_rownum_pagination
top_n_by_order
rownum_alias_then_filter
fetch_first_rows_only
offset_fetch
fetch_first_with_ties
rownum_before_order_by_desc
rownum_between_two_other_predicates
rownum_as_second_operand_of_and
rownum_then_order_by_runs_in_oracle
rownum_operands_reversed
rownum_between
rownum_in_a_parenthesised_group
rownum_plus_expression
```
</details>

Representative verbatim cases:

```sql
-- case: classic_nested_rownum_pagination
SELECT label FROM (
  SELECT a.*, ROWNUM rn FROM (
    SELECT label FROM nums ORDER BY n
  ) a WHERE ROWNUM <= 20
) WHERE rn > 15
-- expect:
row 16
row 17
row 18
row 19
row 20
-- end
```

```sql
-- case: fetch_first_with_ties
SELECT team_id FROM people ORDER BY team_id NULLS LAST FETCH FIRST 1 ROW WITH TIES
-- expect:
1
1
-- end

# ROWNUM applied before ORDER BY: rows 1..3 scanned, then sorted descending.
```

```sql
-- case: rownum_plus_expression
SELECT n FROM nums WHERE ROWNUM - 1 < 3 ORDER BY n
-- expect:
1
2
3
-- end
```

### 4.31 `pivot.sql` — 5 cases

* Classification: **A**; portable estimate **5/5**.
* Directive use: fixtures 6, setup 2, teardown 0, binds 0, verify 0, exact expects 5, errors 0, rowcounts 0.
* Port assessment: Portable Oracle 11g-era PIVOT/UNPIVOT coverage. Fixtures are PostgreSQL-flavored and need Oracle DDL/single-row inserts.

<details><summary>Full case index (5)</summary>

```text
pivot_sum_by_quarter
pivot_without_correlation_name
unpivot_columns_to_rows
unpivot_excludes_nulls_by_default
unpivot_include_nulls_keeps_them
```
</details>

Representative verbatim cases:

```sql
-- case: pivot_sum_by_quarter
SELECT * FROM (SELECT region, quarter, amt FROM sales_q) src
PIVOT (SUM(amt) FOR quarter IN ('Q1' AS q1, 'Q2' AS q2))
ORDER BY region
-- expect:
East | 10 | 20
West | 5 | 7
-- end
```

```sql
-- case: unpivot_include_nulls_keeps_them
-- setup: INSERT INTO wide_scores VALUES ('Zoe', NULL, 42)
SELECT student, subject, score
FROM wide_scores
UNPIVOT INCLUDE NULLS (score FOR subject IN (math AS 'MATH', sci AS 'SCI'))
WHERE student = 'Zoe'
ORDER BY subject
-- expect:
Zoe | MATH | NULL
Zoe | SCI | 42
-- end
```

### 4.32 `plsql.sql` — 23 cases

* Classification: **A+B-fixture**; portable estimate **23/23**.
* Directive use: fixtures 0, setup 34, teardown 13, binds 0, verify 0, exact expects 17, errors 0, rowcounts 0.
* Port assessment: Anonymous blocks, functions, procedures, cursors, exceptions, autonomous transactions, and PRAGMAs are core Oracle server semantics. Some setup uses PostgreSQL `TEXT`; mechanically use VARCHAR2/CLOB. This is a high-value but later-milestone group for TrixDB.

<details><summary>Full case index (23)</summary>

```text
anonymous_block_noop
anonymous_block_with_dbms_output
block_declares_and_assigns
execute_immediate_ddl
create_and_call_function
create_and_call_procedure
block_select_into
pragma_autonomous_transaction_block
block_with_exception_handler
block_exception_dup_val_on_index
block_exception_no_data_found
block_numeric_for_loop
function_param_anchored_type
block_rowtype_variable
block_explicit_cursor_for_loop
block_explicit_cursor_open_fetch_close
block_cursor_where_current_of
pragma_exception_init_custom_error
block_cursor_for_loop_inline_query
block_while_loop
block_loop_exit_when
block_case_statement
block_nested_block_scope
```
</details>

Representative verbatim cases:

```sql
-- case: create_and_call_function
-- setup: CREATE OR REPLACE FUNCTION add_one(p NUMBER) RETURN NUMBER IS BEGIN RETURN p + 1; END;
SELECT add_one(41) FROM DUAL
-- expect:
42
-- end
```

```sql
-- case: block_exception_dup_val_on_index
-- setup: CREATE TABLE plq_u (id INT PRIMARY KEY)
-- setup: INSERT INTO plq_u VALUES (1)
-- setup: BEGIN INSERT INTO plq_u VALUES (1); EXCEPTION WHEN DUP_VAL_ON_INDEX THEN INSERT INTO plq_u VALUES (2); END;
-- teardown: DROP TABLE plq_u
SELECT COUNT(*) FROM plq_u
-- expect:
2
-- end
```

```sql
-- case: block_explicit_cursor_open_fetch_close
-- setup: CREATE TABLE plq_of (v TEXT)
-- setup: DECLARE CURSOR c IS SELECT name FROM people ORDER BY id; nm people.name%TYPE; BEGIN OPEN c; FETCH c INTO nm; CLOSE c; INSERT INTO plq_of VALUES (nm); END;
-- teardown: DROP TABLE plq_of
SELECT v FROM plq_of
-- expect:
Ada
-- end
```

### 4.33 `pseudocolumns_session.sql` — 13 cases

* Classification: **A+B/E**; portable estimate **13/13**.
* Directive use: fixtures 0, setup 5, teardown 0, binds 0, verify 0, exact expects 10, errors 0, rowcounts 0.
* Port assessment: Mostly portable pseudocolumn/session semantics. `USER` results depend on connecting as user `corpus` (rendered uppercase). The `pg_catalog` current-schema case is a PostgreSQL-only object name and must be re-authored against an Oracle schema/user. Time-zone output depends on pinned session settings.

<details><summary>Full case index (13)</summary>

```text
user_function
user_lowercase_context
current_schema_context
alter_session_current_schema_changes_userenv
alter_session_time_zone_applies_to_current_timestamp
harmless_alter_session_setting_is_accepted
uid_is_numeric
sysdate_shape
systimestamp_shape
rowid_pseudocolumn
rownum_pseudocolumn
current_date_shape
sysdate_used_as_default_audit_column
```
</details>

Representative verbatim cases:

```sql
-- case: user_function
SELECT USER FROM DUAL
-- expect:
CORPUS
-- end
```

```sql
-- case: alter_session_current_schema_changes_userenv
# known-gap (mariadb): tracked in expected-failures.mariadb — uses pg_catalog, a PostgreSQL-only schema
-- setup: ALTER SESSION SET CURRENT_SCHEMA = pg_catalog
SELECT SYS_CONTEXT('USERENV', 'CURRENT_SCHEMA') FROM DUAL
-- expect:
PG_CATALOG
-- end
```

```sql
-- case: rowid_pseudocolumn
# known-gap (mariadb): expected-failures.mariadb — no ROWID (no id-column shim)
SELECT COUNT(ROWID) FROM people
-- expect:
4
-- end
```

### 4.34 `quoting_identifiers.sql` — 15 cases

* Classification: **A**; portable estimate **15/15**.
* Directive use: fixtures 0, setup 11, teardown 0, binds 0, verify 0, exact expects 15, errors 0, rowcounts 0.
* Port assessment: Portable lexical semantics: q quoting, doubled quotes, quoted identifier case, unicode text, and keyword-like identifiers. High value for parser correctness.

<details><summary>Full case index (15)</summary>

```text
doubled_apostrophe_literal
q_quote_brackets
q_quote_braces
q_quote_angle
q_quote_parens
q_quote_custom_delimiter
nq_quote
quoted_identifier_case_preserved
unquoted_identifier_folds_to_lower_for_backend
uppercase_quoted_identifier_equals_unquoted
uppercase_quoted_column_join_matches_unquoted
string_with_embedded_newline_has_expected_length
q_quote_uppercase_Q
q_quote_nested_braces
q_quote_bracket_pairs_angle
```
</details>

Representative verbatim cases:

```sql
-- case: q_quote_brackets
SELECT q'[O'Reilly]' FROM DUAL
-- expect:
O'Reilly
-- end
```

```sql
-- case: uppercase_quoted_identifier_equals_unquoted
-- setup: CREATE TABLE "UP_QUOTED" ("COL_A" NUMBER, "COL_B" VARCHAR2(10))
-- setup: INSERT INTO up_quoted (col_a, col_b) VALUES (5, 'x')
-- setup: INSERT INTO "UP_QUOTED" ("COL_A", "COL_B") VALUES (6, 'y')
SELECT col_a, "COL_B" FROM "UP_QUOTED" ORDER BY col_a
-- expect:
5 | x
6 | y
-- end
```

### 4.35 `regexp.sql` — 11 cases

* Classification: **A**; portable estimate **11/11**.
* Directive use: fixtures 0, setup 0, teardown 0, binds 0, verify 0, exact expects 11, errors 0, rowcounts 0.
* Port assessment: Portable Oracle regular-expression function coverage. Error-code exactness is covered in `error_codes`; here the positive semantics are portable.

<details><summary>Full case index (11)</summary>

```text
regexp_like_in_where
regexp_like_case_insensitive
regexp_replace_basic
regexp_replace_with_backref
regexp_substr_basic
regexp_substr_nth
regexp_substr_group
regexp_instr_position
regexp_count
regexp_replace_strip_non_digits
regexp_like_anchored_digits
```
</details>

Representative verbatim cases:

```sql
-- case: regexp_replace_with_backref
SELECT REGEXP_REPLACE('John Smith', '(\w+) (\w+)', '\2, \1') FROM DUAL
-- expect:
Smith, John
-- end
```

```sql
-- case: regexp_substr_group
SELECT REGEXP_SUBSTR('id=42;', 'id=([0-9]+)', 1, 1, NULL, 1) FROM DUAL
-- expect:
42
-- end
```

### 4.36 `result_streaming.sql` — 11 cases

* Classification: **W/B/X**; portable estimate **0/11**.
* Directive use: fixtures 1, setup 0, teardown 0, binds 0, verify 0, exact expects 2, errors 0, rowcounts 0.
* Port assessment: This is an oracle-rs/DbSaci streaming and prefetch stress group, not Oracle SQL semantics. It uses `-- rows: N` precisely to avoid golden values. Exclude from the semantic corpus port; if desired, write separate TrixDB performance/stream tests. The fixture depends on PostgreSQL `generate_series`.

<details><summary>Full case index (11)</summary>

```text
fifty_rows
five_hundred_rows
two_thousand_rows
ten_thousand_rows
twenty_thousand_rows
wide_rows_many_columns
large_result_via_fetch_loop
large_result_first_and_last_correct
streamed_rows_keep_order
result_larger_than_one_packet
one_million_row_stream
```
</details>

Representative verbatim cases:

```sql
-- case: fifty_rows
SELECT n FROM streaming_rows WHERE n <= 50 ORDER BY n
-- rows: 50
-- end
```

```sql
-- case: one_million_row_stream
SELECT g FROM generate_series(1, 1000000) g
-- rows: 1000000
-- end
```

### 4.37 `schemas.sql` — 11 cases

* Classification: **A+B/E**; portable estimate **9/11**.
* Directive use: fixtures 7, setup 5, teardown 0, binds 0, verify 0, exact expects 11, errors 0, rowcounts 0.
* Port assessment: Oracle user/schema ownership semantics are portable, but PostgreSQL `CREATE SCHEMA`/`public` semantics are not. `PUBLIC` is a role/pseudo-user in Oracle, not a schema containing user tables. Port user/schema/qualification tests after converting fixtures to users and grants; drop or rewrite the public-search-path cases. The `DBMS_METADATA.GET_DDL` substring assertion also needs correction because real Oracle emits quoted `"OWNER"."OBJECT"` names.

<details><summary>Full case index (11)</summary>

```text
session_schema_is_the_connected_user
all_users_lists_the_connected_user
table_created_in_session_is_owned_by_the_user
table_created_in_session_is_not_in_public
user_tables_shows_only_the_users_own
another_schema_is_visible_in_all_tables
cross_schema_qualified_read
public_is_the_search_path_fallback_unqualified
public_reachable_when_explicitly_qualified
alter_session_current_schema_redirects_unqualified_names
get_ddl_resolves_in_the_user_schema
```
</details>

Representative verbatim cases:

```sql
-- case: session_schema_is_the_connected_user
SELECT sys_context('USERENV', 'CURRENT_SCHEMA') FROM dual
-- expect:
CORPUS
-- end
```

```sql
-- case: public_is_the_search_path_fallback_unqualified
SELECT v FROM corpus_shared_ref WHERE k = 'env'
-- expect:
prod
-- end
```

```sql
-- case: get_ddl_resolves_in_the_user_schema
# The DDL names the table in the user's schema (identifier case is the
# backend's: compare case-insensitively).
-- setup: CREATE TABLE ddl_probe (id NUMBER PRIMARY KEY, label VARCHAR2(20))
SELECT CASE WHEN UPPER(dbms_metadata.get_ddl('TABLE', 'DDL_PROBE', 'CORPUS')) LIKE '%CORPUS.DDL_PROBE%'
            THEN 'ok' ELSE 'miss' END FROM dual
-- expect:
ok
-- end
```

### 4.38 `sequences.sql` — 10 cases

* Classification: **A+V**; portable estimate **10/10**.
* Directive use: fixtures 0, setup 17, teardown 0, binds 0, verify 0, exact expects 7, errors 1, rowcounts 2.
* Port assessment: Sequence semantics are portable. Identity columns are Oracle 12c+ and outside XE 11.2. `CURRVAL` before `NEXTVAL` error behavior is important and portable.

<details><summary>Full case index (10)</summary>

```text
create_sequence
nextval_from_dual
nextval_then_currval
nextval_increments
nextval_in_insert
nextval_increment_by_ten
identity_column_autofills
identity_by_default
drop_sequence
currval_before_nextval_errors
```
</details>

Representative verbatim cases:

```sql
-- case: nextval_then_currval
-- setup: CREATE SEQUENCE s2 START WITH 5
-- setup: SELECT s2.NEXTVAL FROM DUAL
SELECT s2.CURRVAL FROM DUAL
-- expect:
5
-- end
```

```sql
-- case: identity_column_autofills
-- setup: CREATE TABLE id_tbl (id NUMBER GENERATED ALWAYS AS IDENTITY PRIMARY KEY, label VARCHAR2(20))
-- setup: INSERT INTO id_tbl (label) VALUES ('a')
-- setup: INSERT INTO id_tbl (label) VALUES ('b')
SELECT id, label FROM id_tbl ORDER BY id
-- expect:
1 | a
2 | b
-- end
```

```sql
-- case: currval_before_nextval_errors
-- setup: CREATE SEQUENCE s7
SELECT s7.CURRVAL FROM DUAL
-- error: currval
-- end
```

### 4.39 `time_zones.sql` — 11 cases

* Classification: **A/W/B/E**; portable estimate **8/11**.
* Directive use: fixtures 3, setup 8, teardown 0, binds 0, verify 0, exact expects 11, errors 0, rowcounts 0.
* Port assessment: Session time-zone functions are portable after pinning environment. PostgreSQL `timestamptz` storage semantics are not Oracle `TIMESTAMP WITH TIME ZONE`: Oracle TSTZ preserves the original offset/region, while PostgreSQL normalizes and renders in session zone. `SYS_CONTEXT('USERENV','SESSIONTIMEZONE')` is invalid on XE 11.2. The two raw-wire cases are client encoding probes, not SQL semantics.

<details><summary>Full case index (11)</summary>

```text
sessiontimezone_defaults_to_utc
dbtimezone_is_utc
sys_context_sessiontimezone
alter_session_set_time_zone_region
alter_session_set_time_zone_offset
timestamptz_rendered_in_session_zone
timestamptz_binary_value_follows_session_zone
timestamptz_offset_zone
plain_timestamp_is_not_shifted
raw_timestamptz_carries_session_offset_region
raw_timestamptz_carries_session_offset_fixed
```
</details>

Representative verbatim cases:

```sql
-- case: sessiontimezone_defaults_to_utc
SELECT SESSIONTIMEZONE FROM dual
-- expect:
+00:00
-- end
```

```sql
-- case: timestamptz_rendered_in_session_zone
# known-gap (mariadb): tracked in expected-failures.mariadb — MariaDB has no TIMESTAMP WITH TIME ZONE type
-- setup: ALTER SESSION SET TIME_ZONE = 'America/Sao_Paulo'
SELECT TO_CHAR(ts, 'YYYY-MM-DD HH24:MI TZH:TZM') FROM tz_corpus WHERE id = 1
-- expect:
2026-06-15 09:00 -03:00
-- end
```

```sql
-- case: raw_timestamptz_carries_session_offset_region
# known-gap (mariadb): tracked in expected-failures.mariadb — MariaDB has no TIMESTAMP WITH TIME ZONE type
-- setup: ALTER SESSION SET TIME_ZONE = 'America/Sao_Paulo'
SELECT ts FROM tz_corpus WHERE id = 1
-- expect:
2026-06-15 12:00:00 -03:00
-- end
```

### 4.40 `transactions.sql` — 12 cases

* Classification: **A**; portable estimate **12/12**.
* Directive use: fixtures 0, setup 13, teardown 3, binds 0, verify 2, exact expects 10, errors 0, rowcounts 0.
* Port assessment: Portable transaction semantics: commit/rollback, savepoints, implicit DDL commit, statement-error atomicity, locking syntax, and transaction state. This is a core TrixDB group.

<details><summary>Full case index (12)</summary>

```text
rollback_discards_insert
commit_persists_insert
uncommitted_change_invisible_to_other_session
savepoint_then_rollback_to
ddl_implicitly_commits
statement_error_does_not_roll_back_prior_work
set_transaction_read_only
set_transaction_isolation_read_committed
select_for_update_locks_row
select_for_update_of_column_drops_column_list
select_for_update_wait_n_is_accepted
select_for_update_skip_locked
```
</details>

Representative verbatim cases:

```sql
-- case: savepoint_then_rollback_to
-- setup: INSERT INTO people (id, name, team_id) VALUES (63, 'A', 2)
-- setup: SAVEPOINT sp1
-- setup: INSERT INTO people (id, name, team_id) VALUES (64, 'B', 2)
-- setup: ROLLBACK TO sp1
SELECT id FROM people WHERE id IN (63, 64) ORDER BY id
-- expect:
63
-- end
```

```sql
-- case: ddl_implicitly_commits
-- setup: INSERT INTO people (id, name, team_id) VALUES (65, 'BeforeDDL', 2)
-- setup: CREATE TABLE ddl_commit_probe (x NUMBER)
-- setup: ROLLBACK
-- teardown: DROP TABLE IF EXISTS ddl_commit_probe
-- teardown: DELETE FROM people WHERE id = 65
SELECT name FROM people WHERE id = 65
-- expect:
BeforeDDL
-- end
```

```sql
-- case: select_for_update_wait_n_is_accepted
SELECT name FROM people WHERE id = 3 FOR UPDATE WAIT 3
-- expect:
Linus
-- end
```

### 4.41 `transactions_concurrency.sql` — 6 cases

* Classification: **A+H**; portable estimate **6/6**.
* Directive use: fixtures 0, setup 13, teardown 5, binds 0, verify 0, exact expects 4, errors 2, rowcounts 0.
* Port assessment: Portable read-consistency/isolation semantics, but requires a runner capable of independent concurrent sessions. The `-- concurrent:` statements must execute on a truly separate session, ideally autocommitting. Schema qualification in fixtures should be neutralized.

<details><summary>Full case index (6)</summary>

```text
committed_row_visible_to_next_statement
committed_row_visible_after_own_uncommitted_write
serializable_transaction_reads_its_snapshot
set_transaction_after_dml_is_rejected
read_only_transaction_rejects_writes
alter_session_survives_rollback
```
</details>

Representative verbatim cases:

```sql
-- case: committed_row_visible_to_next_statement
# A session that has read once (a transaction is open) still sees another
# session's later commit on its next statement — it must not be pinned to the
# snapshot of its first read.
-- setup: CREATE TABLE cc_vis (n NUMBER)
-- setup: SELECT COUNT(*) FROM cc_vis
-- concurrent: INSERT INTO corpus.cc_vis VALUES (1)
-- teardown: DROP TABLE IF EXISTS cc_vis
SELECT COUNT(*) FROM cc_vis
-- expect:
1
-- end
```

```sql
-- case: serializable_transaction_reads_its_snapshot
# Oracle SERIALIZABLE is a transaction-level snapshot: later commits by other
# sessions stay invisible until this transaction ends.
-- setup: CREATE TABLE cc_ser (n NUMBER)
-- setup: SET TRANSACTION ISOLATION LEVEL SERIALIZABLE
-- setup: SELECT COUNT(*) FROM cc_ser
-- concurrent: INSERT INTO corpus.cc_ser VALUES (1)
-- teardown: DROP TABLE IF EXISTS cc_ser
SELECT COUNT(*) FROM cc_ser
-- expect:
0
-- end
```

### 4.42 `translator_review.sql` — 25 cases

* Classification: **T/A+V**; portable estimate **25/25**.
* Directive use: fixtures 8, setup 5, teardown 0, binds 0, verify 0, exact expects 24, errors 1, rowcounts 0.
* Port assessment: This file is explicitly a DbSaci translator regression suite, but nearly every case is still valid Oracle SQL/semantics. Port the Oracle-visible expectations and tag them as translator-robustness provenance; do not copy any DbSaci implementation-specific expectations blindly. `fetch_first` shapes are 12c+.

<details><summary>Full case index (25)</summary>

```text
literal_text_is_not_rewritten
comment_with_apostrophe
column_names_containing_dual_and_uid
string_plus_number_keeps_precedence
date_difference_keeps_fraction
outer_join_marker_in_subquery
outer_join_marker_with_or_is_ora_01719
full_join_in_subquery
full_join_or_condition_no_duplicates
full_join_grouped
desc_nulls_first_with_fetch
positional_order_desc_nulls_first
to_char_month_abbrev_upper
to_char_day_is_blank_padded
to_char_ff3
to_char_quarter_and_literal
to_char_number_keeps_decimals
regexp_like_is_case_sensitive
regexp_like_i_keeps_class_escapes
for_update_wait
listagg_default_delimiter_is_empty
order_siblings_by_is_numeric
recursive_cte_with_recursive_named_column
insert_first_null_condition_goes_to_else
insert_first_inserts_each_row_once
```
</details>

Representative verbatim cases:

```sql
-- case: literal_text_is_not_rewritten
SELECT 'use TO_NUMBER(x) here, SYSDATE - 1, dual' FROM DUAL
-- expect:
use TO_NUMBER(x) here, SYSDATE - 1, dual
-- end
```

```sql
-- case: outer_join_marker_with_or_is_ora_01719
SELECT p.name FROM people p, teams t WHERE p.team_id = t.id(+) OR p.id = 1
-- error: ORA-01719
-- end
```

```sql
-- case: to_char_ff3
SELECT TO_CHAR(TIMESTAMP '2024-03-05 14:07:09.123456', 'HH24:MI:SS.FF3') FROM DUAL
-- expect:
14:07:09.123
-- end
```

### 4.43 `triggers.sql` — 8 cases

* Classification: **A+B-fixture**; portable estimate **8/8**.
* Directive use: fixtures 4, setup 20, teardown 17, binds 0, verify 0, exact expects 7, errors 1, rowcounts 0.
* Port assessment: Portable trigger semantics. PostgreSQL `TEXT` in setup/fixtures and PostgreSQL-flavored teardown must be mechanically converted. Useful later-milestone coverage after TrixDB DDL/DML execution is stable.

<details><summary>Full case index (8)</summary>

```text
before_insert_row_trigger_modifies_new
after_insert_trigger_writes_audit_row
before_update_trigger_with_when_clause
raise_application_error_in_trigger_blocks_dml
trigger_referencing_clause_custom_alias
trigger_body_with_if_statement
instead_of_trigger_on_view_redirects_insert
before_insert_trigger_multi_event
```
</details>

Representative verbatim cases:

```sql
-- case: before_insert_row_trigger_modifies_new
-- setup: CREATE OR REPLACE TRIGGER trg_upper BEFORE INSERT ON trg_people FOR EACH ROW BEGIN :NEW.name := UPPER(:NEW.name); END;
-- setup: INSERT INTO trg_people (id, name) VALUES (1, 'alice')
-- teardown: DROP TRIGGER IF EXISTS trg_upper ON trg_people
-- teardown: DELETE FROM trg_people
SELECT name FROM trg_people WHERE id = 1
-- expect:
ALICE
-- end
```

```sql
-- case: instead_of_trigger_on_view_redirects_insert
# known-gap (mariadb): tracked in expected-failures.mariadb — MariaDB has no INSTEAD OF triggers
-- setup: CREATE TABLE trg_base (id INT, name TEXT)
-- setup: CREATE VIEW trg_v AS SELECT id, name FROM trg_base
-- setup: CREATE OR REPLACE TRIGGER trg_io INSTEAD OF INSERT ON trg_v FOR EACH ROW BEGIN INSERT INTO trg_base (id, name) VALUES (:NEW.id, UPPER(:NEW.name)); END;
-- setup: INSERT INTO trg_v (id, name) VALUES (1, 'ada')
-- teardown: DROP VIEW IF EXISTS trg_v
-- teardown: DROP TABLE IF EXISTS trg_base
SELECT name FROM trg_base WHERE id = 1
-- expect:
ADA
-- end
```

### 4.44 `types.sql` — 41 cases

* Classification: **A/W/B/V**; portable estimate **35/41**.
* Directive use: fixtures 0, setup 4, teardown 0, binds 0, verify 0, exact expects 41, errors 0, rowcounts 0.
* Port assessment: A mixed type/result-encoding group. Core Oracle NUMBER/DATE/TIMESTAMP/CLOB/RAW/NVARCHAR2/ROWID cases are valuable. PostgreSQL type names (`BIGINT`, `TEXT`, `BYTEA`) and boolean-projection expectations are not portable. `date_type` and `timestamp_type` cast strings using implicit NLS formats and fail under a default XE session; rewrite them with DATE/TIMESTAMP literals or pin compatible NLS formats. Several timestamp/timestamptz cases are wire-encoding probes; re-author them as typed TIMESTAMP/TSTZ cases. `DBMS_LOB` calls need canonical Oracle expressions rather than invalid casts.

<details><summary>Full case index (41)</summary>

```text
small_integer
regular_integer
big_integer
negative_integer
zero
numeric_decimal
numeric_negative_decimal
double_precision
real
text
ascii_text_roundtrip
empty_string_reads_back_as_null
null_number
null_text
date_type
timestamp_type
bytea_type
multi_column_mixed_types
non_ascii_latin_roundtrip
non_ascii_cyrillic_roundtrip
nvarchar2_declared_column_roundtrip
emoji_roundtrip
length_counts_characters_not_bytes
clob_column_roundtrip
number_negative_scale_roundtrip
timestamp_fractional_seconds_preserved
timestamp_native_fractional_seconds
timestamp_native_millis
timestamptz_native_subsecond_survives
computed_double_stays_number
timestamptz_keeps_offset
timestamptz_value_not_shifted_to_utc
empty_string_between_populated_columns
null_and_empty_in_same_projection_are_both_null
date_year_below_1000
rowid_pseudocolumn_is_stable_within_query
rowid_round_trips_for_refetch
boolean_result_maps_to_number_one_zero
dbms_lob_getlength
dbms_lob_substr
dbms_lob_instr
```
</details>

Representative verbatim cases:

```sql
-- case: big_integer
SELECT CAST(9223372036854775807 AS BIGINT) FROM DUAL
-- expect:
9223372036854775807
-- end
```

```sql
-- case: timestamp_native_fractional_seconds
SELECT CAST(TIMESTAMP '2024-02-29 13:14:15.123456' AS TIMESTAMP) FROM DUAL
-- expect:
2024-02-29 13:14:15.123456
-- end
```

```sql
-- case: rowid_round_trips_for_refetch
# known-gap (mariadb): expected-failures.mariadb — no ROWID (no id-column shim)
SELECT name FROM people WHERE ROWID = (SELECT ROWID FROM people WHERE id = 3)
-- expect:
Linus
-- end
```

```sql
-- case: dbms_lob_getlength
SELECT DBMS_LOB.GETLENGTH(CAST('hello world' AS CLOB)) FROM DUAL
-- expect:
11
-- end
```

### 4.45 `unimplemented.sql` — 2 cases

* Classification: **X**; portable estimate **0/2**.
* Directive use: fixtures 0, setup 0, teardown 0, binds 0, verify 0, exact expects 0, errors 2, rowcounts 0.
* Port assessment: These are DbSaci honest-failure contract tests, not Oracle semantics. Real Oracle supports SYS_REFCURSOR and pipelined functions. Do not port as positive Oracle expectations; either drop them or invert/re-author them as supported-feature cases once TrixDB implements those features.

<details><summary>Full case index (2)</summary>

```text
sys_refcursor_is_ora_3001
pipelined_function_is_ora_3001
```
</details>

Representative verbatim cases:

```sql
-- case: sys_refcursor_is_ora_3001
CREATE PROCEDURE open_emp (c OUT SYS_REFCURSOR) AS BEGIN OPEN c FOR SELECT 1 FROM dual; END;
-- error: ORA-03001
-- end
```

```sql
-- case: pipelined_function_is_ora_3001
CREATE FUNCTION pipe_ids RETURN sys.odcinumberlist PIPELINED AS BEGIN NULL; END;
-- error: ORA-03001
-- end
```

### 4.46 `views.sql` — 8 cases

* Classification: **A**; portable estimate **8/8**.
* Directive use: fixtures 6, setup 9, teardown 0, binds 0, verify 0, exact expects 8, errors 0, rowcounts 0.
* Port assessment: Portable view/CTAS semantics, including nested views, DECODE in views, legacy outer joins in view definitions, and dependency behavior. Fixtures need Oracle DDL conversion.

<details><summary>Full case index (8)</summary>

```text
plain_view
view_over_dual
view_over_legacy_outer_join
view_over_rownum
view_over_decode
create_or_replace_view
ctas_over_oracle_sql
view_with_column_list
```
</details>

Representative verbatim cases:

```sql
-- case: view_over_legacy_outer_join
-- setup: CREATE VIEW v_oj AS SELECT e.name AS ename, d.name AS dname FROM v_emp e, v_dept d WHERE e.dept_id = d.id (+)
SELECT ename, dname FROM v_oj ORDER BY ename
-- expect:
Ada | Eng
Grace | Eng
Nobody | NULL
-- end
```

```sql
-- case: ctas_over_oracle_sql
-- setup: CREATE TABLE v_ctas AS SELECT e.name AS ename, NVL(TO_CHAR(e.dept_id), 'none') AS dep FROM v_emp e
SELECT ename, dep FROM v_ctas ORDER BY ename
-- expect:
Ada | 1
Grace | 1
Nobody | none
-- end
```

## 5. Fixture and baseline-data analysis

### 5.1 Baseline data

Nearly every case implicitly depends on the runner-created baseline, even files that do not mention it. The source bootstrap is PostgreSQL-specific (`tests/corpus.rs` lines 925-939):

```sql
CREATE EXTENSION IF NOT EXISTS orafce;
DROP ROLE IF EXISTS corpus;
CREATE ROLE corpus WITH LOGIN PASSWORD 'corpus' SUPERUSER;
DROP TABLE IF EXISTS people, teams CASCADE;
CREATE TABLE teams (id INTEGER PRIMARY KEY, name TEXT NOT NULL);
CREATE TABLE people (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    team_id INTEGER REFERENCES teams(id)
);
INSERT INTO teams (id, name) VALUES (1, 'Engineering'), (2, 'Sales'), (3, 'Marketing');
INSERT INTO people (id, name, team_id) VALUES
    (1, 'Ada', 1), (2, 'Grace', 1), (3, 'Linus', 2), (4, 'Margaret', NULL);
```

A pre-23ai Oracle equivalent must use single-row inserts:

```sql
CREATE TABLE teams (id NUMBER PRIMARY KEY, name VARCHAR2(255) NOT NULL);
CREATE TABLE people (
  id NUMBER PRIMARY KEY,
  name VARCHAR2(255) NOT NULL,
  team_id NUMBER REFERENCES teams(id)
);
INSERT INTO teams (id, name) VALUES (1, 'Engineering');
INSERT INTO teams (id, name) VALUES (2, 'Sales');
INSERT INTO teams (id, name) VALUES (3, 'Marketing');
INSERT INTO people (id, name, team_id) VALUES (1, 'Ada', 1);
INSERT INTO people (id, name, team_id) VALUES (2, 'Grace', 1);
INSERT INTO people (id, name, team_id) VALUES (3, 'Linus', 2);
INSERT INTO people (id, name, team_id) VALUES (4, 'Margaret', NULL);
COMMIT;
```

The `CREATE EXTENSION`/role pieces are proxy/bootstrap details. In the differential harness, an admin connection should create a dedicated `CORPUS` user/schema once and grant only the privileges needed by the corpus. TrixDB's embedded runner should reproduce the same logical objects and user-visible schema name, not PostgreSQL roles.

### 5.2 Why file fixtures cannot be copied verbatim

`-- fixture:` lines intentionally run on a direct PostgreSQL connection; the README explicitly instructs authors to use PostgreSQL DDL. Therefore fixture SQL is not evidence of Oracle syntax. Mechanical conversion rules:

| PostgreSQL construct in fixture/setup/teardown | Oracle/TrixDB porting rule |
|---|---|
| `TEXT` | use `VARCHAR2(n)` for ordinary names/codes; use `CLOB` only when large-object semantics are part of the test |
| `INT`/`INTEGER` | usually valid/compatible as integer-like NUMBER behavior, but prefer explicit `NUMBER` or `NUMBER(*,0)` for stable metadata |
| `timestamptz` | decide deliberately: `TIMESTAMP WITH TIME ZONE` preserves offset/region; `TIMESTAMP WITH LOCAL TIME ZONE` converts to session zone. PostgreSQL semantics are closer to TSLTZ display behavior, not TSTZ preservation |
| `CREATE TABLE IF NOT EXISTS` | not available in pre-23ai Oracle; either use unique names per run or drop first while ignoring ORA-00942/ORA-00955 as appropriate |
| multi-row `INSERT ... VALUES (...), (...)` | invalid before 23ai; split into one insert per row |
| ISO date strings inserted into DATE columns (for example the HR fixture) | use `DATE 'YYYY-MM-DD'` literals or explicit `TO_DATE`; bare strings are NLS-dependent and commonly raise ORA-01861 under a default XE session |
| `generate_series(1,n)` | use `SELECT LEVEL AS g FROM dual CONNECT BY LEVEL <= n`, or a small explicit values/union fixture |
| `CREATE SCHEMA name` | Oracle schemas are users; create users with admin privileges and grants, or qualify objects in a small fixed set of test users |
| `public.<object>` / `PUBLIC` as owner | PostgreSQL search-path artifact. Oracle `PUBLIC` is not a normal schema for user tables; `SELECT ... FROM public.dual` raises ORA-00903 on XE 11.2 |
| `REFRESH MATERIALIZED VIEW` | PostgreSQL syntax; use `DBMS_MVIEW.REFRESH` or recreate the materialized view |
| `pg_sleep` / `pg_catalog` | PostgreSQL-only; replace with Oracle-specific timing/catalog constructs or exclude |
| `TRUNCATE` in setup | valid Oracle DDL, but remember that it implicitly commits and requires suitable privileges |

Fixture scope is per-file/per-group and fixtures run once before the group. In Oracle/TrixDB, prefer a fresh schema per group or deterministic object names plus explicit drop/create. This avoids needing nonstandard idempotent DDL.

The **58 teardown directives need the same treatment** because they also execute outside the Oracle translation path in DbSaci. They break down roughly as 34 table drops, 11 deleting baseline/fixture rows, 7 trigger drops, 4 view drops, and 2 sequence drops. Many use PostgreSQL `DROP ... IF EXISTS`; trigger teardowns use PostgreSQL's `DROP TRIGGER ... ON table` form. Since source-harness teardown errors are ignored, blindly copying those strings into an Oracle runner would silently leak objects. Normalize teardowns to Oracle `DROP TABLE name`, `DROP VIEW name`, `DROP SEQUENCE name`, `DROP TRIGGER name`, or controlled delete statements, with ORA-00942/ORA-04043 tolerated explicitly.

### 5.3 Complete fixture inventory

There are **68 fixture directives across 14 files**. Counts by file: `data_dictionary` 4, `hierarchical` 6, `hr_schema` 11, `merge_upsert` 3, `multi_table_insert` 2, `outer_join` 6, `pagination` 1, `pivot` 6, `result_streaming` 1, `schemas` 7, `time_zones` 3, `translator_review` 8, `triggers` 4, `views` 6.

<details><summary><code>data_dictionary.sql</code> fixture lines (4)</summary>

```sql
CREATE TABLE IF NOT EXISTS dd_demo (id integer PRIMARY KEY, label varchar(40) NOT NULL, amount numeric(10,2))
COMMENT ON TABLE dd_demo IS 'demo table'
CREATE INDEX IF NOT EXISTS dd_demo_label_ix ON dd_demo (label)
CREATE SEQUENCE IF NOT EXISTS dd_demo_seq
```
</details>

<details><summary><code>hierarchical.sql</code> fixture lines (6)</summary>

```sql
CREATE TABLE IF NOT EXISTS emp_tree (id INT PRIMARY KEY, name TEXT, mgr INT)
TRUNCATE emp_tree
INSERT INTO emp_tree VALUES (1,'King',NULL),(2,'Jones',1),(3,'Scott',2),(4,'Adams',3),(5,'Blake',1),(6,'Allen',5)
CREATE TABLE IF NOT EXISTS emp_num (id NUMERIC(4) PRIMARY KEY, name TEXT, mgr NUMERIC(4))
TRUNCATE emp_num
INSERT INTO emp_num VALUES (1,'King',NULL),(2,'Jones',1),(3,'Scott',2),(4,'Adams',3),(5,'Blake',1),(6,'Allen',5)
```
</details>

<details><summary><code>hr_schema.sql</code> fixture lines (11)</summary>

```sql
CREATE TABLE hr_regions (region_id INTEGER PRIMARY KEY, region_name VARCHAR(25) NOT NULL)
CREATE TABLE hr_countries (country_id CHAR(2) PRIMARY KEY, country_name VARCHAR(40), region_id INTEGER REFERENCES hr_regions(region_id))
CREATE TABLE hr_departments (department_id INTEGER PRIMARY KEY, department_name VARCHAR(30) NOT NULL, manager_id INTEGER)
CREATE TABLE hr_employees (employee_id INTEGER PRIMARY KEY, first_name VARCHAR(20), last_name VARCHAR(25) NOT NULL, email VARCHAR(25) NOT NULL, hire_date DATE NOT NULL, job_id VARCHAR(10) NOT NULL, salary NUMERIC(8,2), department_id INTEGER REFERENCES hr_departments(department_id))
INSERT INTO hr_regions VALUES (1, 'Europe'), (2, 'Americas')
INSERT INTO hr_countries VALUES ('DE', 'Germany', 1), ('US', 'United States of America', 2)
INSERT INTO hr_departments VALUES (10, 'Administration', 200), (50, 'Shipping', 121), (80, 'Sales', 145)
INSERT INTO hr_employees VALUES (100, 'Steven', 'King', 'SKING', '2003-06-17', 'AD_PRES', 24000, 10)
INSERT INTO hr_employees VALUES (101, 'Neena', 'Kochhar', 'NKOCHHAR', '2005-09-21', 'AD_VP', 17000, 10)
INSERT INTO hr_employees VALUES (121, 'Adam', 'Fripp', 'AFRIPP', '2005-04-10', 'ST_MAN', 8200, 50)
INSERT INTO hr_employees VALUES (145, 'John', 'Russell', 'JRUSSEL', '2004-10-01', 'SA_MAN', 14000, 80)
```
</details>

<details><summary><code>merge_upsert.sql</code> fixture lines (3)</summary>

```sql
CREATE TABLE IF NOT EXISTS mtgt (id INT PRIMARY KEY, val TEXT)
CREATE TABLE IF NOT EXISTS msrc (id INT PRIMARY KEY, val TEXT)
CREATE TABLE IF NOT EXISTS rv_mt (id INT, v VARCHAR(10))
```
</details>

<details><summary><code>multi_table_insert.sql</code> fixture lines (2)</summary>

```sql
CREATE TABLE IF NOT EXISTS mti_a (id INT, v TEXT)
CREATE TABLE IF NOT EXISTS mti_b (id INT, v TEXT)
```
</details>

<details><summary><code>outer_join.sql</code> fixture lines (6)</summary>

```sql
CREATE TABLE IF NOT EXISTS oj_dept (id INT PRIMARY KEY, name TEXT, region TEXT)
CREATE TABLE IF NOT EXISTS oj_emp (id INT PRIMARY KEY, name TEXT, dept_id INT, region TEXT)
TRUNCATE oj_emp
TRUNCATE oj_dept
INSERT INTO oj_dept VALUES (1,'Eng','US'),(2,'Sales','EU'),(3,'Ops','US')
INSERT INTO oj_emp VALUES (1,'Ada',1,'US'),(2,'Grace',1,'US'),(3,'Linus',2,'EU'),(4,'Nobody',NULL,'US')
```
</details>

<details><summary><code>pagination.sql</code> fixture lines (1)</summary>

```sql
CREATE TABLE IF NOT EXISTS nums AS SELECT g AS n, 'row ' || g AS label FROM generate_series(1, 50) g
```
</details>

<details><summary><code>pivot.sql</code> fixture lines (6)</summary>

```sql
CREATE TABLE IF NOT EXISTS sales_q (region VARCHAR(10), quarter VARCHAR(2), amt INT)
TRUNCATE sales_q
INSERT INTO sales_q VALUES ('East','Q1',10),('East','Q2',20),('West','Q1',5),('West','Q2',7)
CREATE TABLE IF NOT EXISTS wide_scores (student VARCHAR(10), math INT, sci INT)
TRUNCATE wide_scores
INSERT INTO wide_scores VALUES ('Ann',90,85),('Bo',70,95)
```
</details>

<details><summary><code>result_streaming.sql</code> fixture lines (1)</summary>

```sql
CREATE TABLE IF NOT EXISTS streaming_rows AS SELECT g AS n FROM generate_series(1, 20000) g
```
</details>

<details><summary><code>schemas.sql</code> fixture lines (7)</summary>

```sql
CREATE SCHEMA IF NOT EXISTS corpus_hr
CREATE TABLE IF NOT EXISTS corpus_hr.regions (region_id integer PRIMARY KEY, region_name text)
TRUNCATE corpus_hr.regions
INSERT INTO corpus_hr.regions VALUES (1, 'Europe'), (2, 'Americas'), (3, 'Asia')
CREATE TABLE IF NOT EXISTS public.corpus_shared_ref (k text PRIMARY KEY, v text)
TRUNCATE public.corpus_shared_ref
INSERT INTO public.corpus_shared_ref VALUES ('env', 'prod'), ('region', 'eu')
```
</details>

<details><summary><code>time_zones.sql</code> fixture lines (3)</summary>

```sql
CREATE TABLE IF NOT EXISTS tz_corpus (id int PRIMARY KEY, ts timestamptz, plain timestamp)
TRUNCATE tz_corpus
INSERT INTO tz_corpus VALUES (1, TIMESTAMPTZ '2026-06-15 12:00:00+00', TIMESTAMP '2026-06-15 12:00:00')
```
</details>

<details><summary><code>translator_review.sql</code> fixture lines (8)</summary>

```sql
CREATE TABLE IF NOT EXISTS rv_tree (id INT PRIMARY KEY, name TEXT, mgr INT)
TRUNCATE rv_tree
INSERT INTO rv_tree VALUES (1,'root',NULL),(2,'a',1),(9,'n9',1),(10,'n10',1)
CREATE TABLE IF NOT EXISTS rv_flags (id INT, dual_flag INT, uid_x INT)
TRUNCATE rv_flags
INSERT INTO rv_flags VALUES (1, 7, 8)
CREATE TABLE IF NOT EXISTS rv_a (x INT)
CREATE TABLE IF NOT EXISTS rv_b (x INT)
```
</details>

<details><summary><code>triggers.sql</code> fixture lines (4)</summary>

```sql
CREATE TABLE IF NOT EXISTS trg_people (id INT, name TEXT, team_id INT)
TRUNCATE trg_people
CREATE TABLE IF NOT EXISTS trg_audit (op TEXT)
TRUNCATE trg_audit
```
</details>

<details><summary><code>views.sql</code> fixture lines (6)</summary>

```sql
CREATE TABLE IF NOT EXISTS v_dept (id INT PRIMARY KEY, name TEXT)
CREATE TABLE IF NOT EXISTS v_emp (id INT PRIMARY KEY, name TEXT, dept_id INT)
TRUNCATE v_emp
TRUNCATE v_dept
INSERT INTO v_dept VALUES (1,'Eng'),(2,'Sales')
INSERT INTO v_emp VALUES (1,'Ada',1),(2,'Grace',1),(3,'Nobody',NULL)
```
</details>

## 6. Exclusions and re-authoring list

The 45 cases counted as excluded as-authored are listed below. Some are permanent exclusions; others should be re-authored rather than literally dropped. The distinction is stated per row.

| group | cases | disposition |
|---|---|---|
| `ansi_aggregates` | `group_by_expression`; `string_agg_ordered` | `group_by_expression` projects a boolean predicate and is not valid for the pre-23ai target (and would be boolean, not numeric, in 23ai); `STRING_AGG` is PostgreSQL spelling. Rewrite the latter as `LISTAGG` if desired. |
| `ansi_select` | `boolean_comparison_scalar` | PostgreSQL boolean-in-select-list behavior. Exclude from the 11g/19c corpus; a separate 23ai boolean lane may test real Oracle booleans. |
| `binds` | `placeholder_inside_string_literal_is_not_a_bind`; `surplus_bind_values_are_ignored` | Both are bind-count/framing probes as authored. The first can be re-authored with no extraneous bind; the second should be inverted into a count-mismatch error test or dropped. |
| `data_dictionary` | `all_tables_has_owner`; `all_mview_logs_is_queryable_and_empty`; `all_mview_comments_is_queryable_and_empty`; `all_object_tables_is_queryable_and_empty`; `all_ind_expressions_is_queryable_and_empty`; `ide_introspection_stub_views_all_resolve_empty`; `product_component_version_has_a_row` | Facade/content expectations are not real-Oracle-stable: owner is not `PUBLIC`, dictionary stubs are not necessarily empty, and version/status rows vary. Re-author as existence/shape/privilege-aware queries rather than fixed rows. |
| `dml` | `insert_multi_row_values`; `update_returning_clause`; `insert_returning_clause` | Multi-row VALUES is 23ai-only. The RETURNING cases encode an oracle-rs/proxy result shape rather than server-neutral behavior; re-author using an explicit RETURNING bind/protocol design if TrixDB supports it. |
| `error_codes` | `statement_timeout_is_user_cancel`; `error_message_has_no_sqlstate_prefix`; `invalid_regular_expression` | `pg_sleep` is PostgreSQL-only; SQLSTATE absence is proxy formatting, not Oracle; invalid-regex token is wrong for real Oracle (observed ORA-12725). The regex case can be corrected rather than deleted. |
| `oracle_ddl` | `global_temporary_table_redeclare_is_idempotent` | Re-issuing the same CREATE TABLE is not idempotent in native Oracle. This is a DbSaci compatibility policy. Drop or replace with explicit drop/recreate behavior. |
| `oracle_dialect` | `large_result_set_streams_back`; `session_survives_a_statement_error` | The first is a scale/streaming probe with PostgreSQL `generate_series`, not a semantic case. The second expects an Oracle error that real XE11 does not raise (`ORDER BY id` after plain `COUNT(*)` is accepted), so its premise is false; re-author error recovery with a genuinely invalid statement if desired. |
| `result_streaming` | all 11 cases | Entire file is wire/prefetch/scale testing and uses PostgreSQL `generate_series`; exclude from semantic corpus. |
| `schemas` | `public_is_the_search_path_fallback_unqualified`; `public_reachable_when_explicitly_qualified` | PostgreSQL `public` schema/search-path semantics do not exist in Oracle. Drop or rewrite around real users/schemas. |
| `time_zones` | `sys_context_sessiontimezone`; `raw_timestamptz_carries_session_offset_region`; `raw_timestamptz_carries_session_offset_fixed` | `SESSIONTIMEZONE` through USERENV is invalid on XE 11.2; the raw cases are oracle-rs wire encoding probes rather than SQL semantics. |
| `types` | `big_integer`; `text`; `empty_string_reads_back_as_null`; `null_text`; `bytea_type`; `boolean_result_maps_to_number_one_zero` | PostgreSQL type names/backend behavior or boolean projection. The empty-string semantics are already covered in Oracle-valid form in `null_semantics`; re-author type-specific variants using `VARCHAR2`/`CLOB` if needed. |
| `unimplemented` | `sys_refcursor_is_ora_3001`; `pipelined_function_is_ora_3001` | These assert DbSaci failure for features real Oracle supports. Do not port as Oracle expectations. |

Additional cases counted portable but requiring small authored-SQL/expectation corrections include `intervals::numtoyminterval_months` (real Oracle raises ORA-01839 rather than clamping that interval addition), `oracle_nvl_decode::nanvl_replaces_nan` (`BINARY_DOUBLE`, not `DOUBLE PRECISION`), `types::dbms_lob_*` (canonical Oracle CLOB expressions), `types::date_type`/`timestamp_type` (NLS-dependent string casts), `multi_table_insert` setup using `generate_series`, `oracle_ddl::materialized_view_build_and_refresh` setup refresh syntax, `oracle_ddl::varchar2_length_enforced`/`unique_function_based_index` error tokens (use the real ORA-12899/ORA-00001 text), `pseudocolumns_session::alter_session_current_schema_changes_userenv` (replace `pg_catalog`), `schemas::get_ddl_resolves_in_the_user_schema` (real DBMS_METADATA emits quoted `"OWNER"."OBJECT"` text, so the unquoted substring assertion fails), and catalog owner/version assertions not already excluded.

Weak assertions worth strengthening during the port:

* `oracle_ddl::drop_synonym` queries `USER_TABLES` after dropping a synonym, but synonyms never appear in `USER_TABLES`; it passes even if `DROP SYNONYM` silently failed. Query `USER_SYNONYMS`/`ALL_SYNONYMS` or probe name resolution instead.
* `oracle_dialect::recovers_after_prior_error` only tests recovery if the preceding case ran and actually errored; that violates the order-independent ideal and is currently doubly weak because the preceding statement is valid on real Oracle. Re-author it with a tolerate-failure setup error.
* `transactions_concurrency::read_only_transaction_rejects_writes` uses the broad token `ORA-`; pin the exact Oracle error once confirmed.
* The `-- ok` cases are useful parser/execution smoke tests but do not validate result shape or rows. Keep them labeled smoke-only; do not count them as equivalent semantic coverage to exact golden cases.
* `CREATE TABLE`/DDL cases asserting `-- rowcount: 0` encode a client/executeUpdate-style rows-affected convention. TrixDB's neutral runner must explicitly define rows-affected for DDL rather than treating this as an Oracle server result.

## 7. Version-specific matrix

TrixDB's stated target is 19c-era Oracle semantics with 11g-era client compatibility. That means XE 11.2 is useful for old behavior but cannot validate all target features. Use at least two reference lanes where possible: XE 11.2 for legacy baseline and Oracle 23c/Free (or a real 19c instance if available) for target behavior.

| feature/case area | Oracle availability | corpus location | port recommendation |
|---|---|---|---|
| `LATERAL` / `CROSS APPLY` | 12c+ | `ansi_joins::lateral_join` | keep, tag `oracle>=12c`; no XE11 oracle |
| `FETCH FIRST` / `OFFSET` / `WITH TIES` | 12c+ (`WITH TIES` also 12c+) | `pagination`, `oracle_dialect`, `translator_review` | keep for 19c target, tag `oracle>=12c` |
| identity columns | 12c+ | `sequences`, `dml` fixture/cases | keep for 19c target, tag `oracle>=12c` |
| `DEFAULT ON NULL` | 12c+ | `oracle_ddl::default_on_null` | keep, tag `oracle>=12c` |
| `LISTAGG(DISTINCT ...)` | later 19c-era feature, absent in XE11 | `oracle_strings::listagg_distinct` | keep, tag exact 19c PSU/version after confirming reference behavior |
| multi-row `INSERT ... VALUES (...), (...)` | 23ai-only | `dml::insert_multi_row_values` and fixture style everywhere | exclude from 19c core; fixtures must be split for XE11/19c |
| boolean expressions in select list / boolean SQL type | 23ai-only | `ansi_select`, `ansi_aggregates`, `types` | exclude from 19c core; optional 23ai lane with boolean-typed goldens |
| `IF NOT EXISTS` DDL | not valid in XE11/19c | fixture/setup style | mechanical fixture rewrite only |
| `USERENV SESSIONTIMEZONE` | invalid on XE11; use `SESSIONTIMEZONE` function | `time_zones` | correct/re-author rather than treating as version feature |
| materialized views / FLASHBACK / ROWID / CONNECT BY | present in XE11+ subject to edition/privileges | several files | generally portable core |

Do not encode `# requires-pg: 15` as an Oracle version. It refers only to the PostgreSQL backend's native MERGE support and should disappear in the neutral TrixDB format.

## 8. Environment, users, privileges, and session state

### 8.1 User/schema contract

* Connect test cases as a low-privilege user named `corpus`. Oracle folds this to `CORPUS` in `USER`, `USER_USERS`, `USER_TABLES`, and related expectations.
* Use an admin/setup connection for fixture creation, user creation, grants, teardown, and `--verify`. Keep those roles distinct in the neutral format; do not silently run fixtures in the same privilege context as test cases.
* Required logical privileges depend on coverage: create session/table/view/sequence/procedure/trigger/synonym/materialized view, quota or object quota equivalent, and SELECT privileges on dictionary/fixed views used by the tests. On real Oracle, catalog visibility is privilege-dependent; fixed rows must be derived only after choosing the grant model.
* `CREATE SCHEMA` in fixtures is PostgreSQL. In Oracle the schema is the user; cross-schema tests need actual users plus object privileges.

### 8.2 NLS/session pinning

Several otherwise portable cases depend on implicit formats, language, numeric separators, or time zone. The neutral runner should pin at session creation:

```sql
ALTER SESSION SET NLS_DATE_FORMAT = 'YYYY-MM-DD HH24:MI:SS';
ALTER SESSION SET NLS_TIMESTAMP_FORMAT = 'YYYY-MM-DD HH24:MI:SS.FF';
ALTER SESSION SET NLS_TIMESTAMP_TZ_FORMAT = 'YYYY-MM-DD HH24:MI:SS.FF TZH:TZM';
ALTER SESSION SET NLS_NUMERIC_CHARACTERS = '.,';
ALTER SESSION SET NLS_LANGUAGE = 'AMERICAN';
ALTER SESSION SET NLS_TERRITORY = 'AMERICA';
ALTER SESSION SET TIME_ZONE = 'UTC';
```

Even with pinning, corpus cases that intentionally test `ALTER SESSION` must restore/reset state or run in a fresh session. Cases using implicit string-to-date conversion should be rewritten to explicit `TO_DATE`/DATE literals unless implicit conversion itself is the feature under test; in that case the NLS setting is part of the test fixture.

### 8.3 Isolation and concurrency

The neutral runner needs three session roles:

1. **case session** — executes setup/body/binds under test;
2. **independent verify session** — same database/user or admin as required, checks committed scalar state;
3. **concurrent actor session** — independent transaction context for `-- concurrent:`.

Rollback alone is not always sufficient because DDL commits in Oracle. Use object-name namespaces plus explicit teardown for committed DDL. Record whether a case expects implicit commit; do not infer all behavior only from first keywords as DbSaci does.

## 9. Translation-only versus portable probes

The corpus README has a "Fragile internals" table (lines 107-120) documenting adversarial probes aimed at DbSaci implementation bugs. These should not be deleted wholesale. Split them by what they assert:

| probe family | corpus area | TrixDB decision |
|---|---|---|
| NUMERIC decoder small fractions | `numeric_semantics::small_fraction_*` | Keep. The values are valid Oracle NUMBER semantics even though the original motivation was PostgreSQL wire decoding. |
| ROWNUM predicate shapes | `pagination::rownum_*` | Keep. Oracle parses/evaluates these expressions; they are useful semantic robustness cases, but do not implement them via textual rewrite. |
| parenthesised query routing | `oracle_dialect::parenthesised_*` | Keep. Verified valid Oracle syntax on XE11. They test parser acceptance, not routing, in TrixDB. |
| bind framing/count mismatch | `binds::*placeholder*`, repeated binds, surplus binds | Split. Typed bind evaluation is semantic; packet mis-framing is not. Implement correct positional/named binding in the neutral harness and drop/invert mismatch-positive cases. |
| empty string on wire | `types::empty_string_*` | Keep Oracle-valid empty-string semantics from `null_semantics`; drop PostgreSQL `TEXT` typed variants or rewrite as VARCHAR2/CLOB. |
| DATE/TIMESTAMP wire precision | `types::timestamp*`, `time_zones::raw_*` | Re-author as typed engine values with explicit TIMESTAMP/TSTZ types. Raw oracle-rs wire shape is not relevant to embedded execution. |
| legacy `(+)` text shapes | `outer_join` formatting/literal/subquery cases | Keep valid Oracle inputs. They exercise parser precedence and lexical robustness in TrixDB even though they began as rewrite regression tests. |
| large result streaming | `result_streaming`, `oracle_dialect::large_result_set_streams_back` | Exclude from semantic corpus; create separate performance/stress tests if desired. |
| `translator_review.sql` as a file | all 25 cases | Treat provenance as translator regression, but most assertions are valid Oracle surface. Port case-by-case rather than importing the file label as an implementation bucket. |

This distinction is important for FINISH.md's requirement to "separate translation-only tests": separation should be metadata/tagging plus exclusion of true wire/proxy artifacts, not automatic deletion of every adversarial SQL shape.

## 10. Live-Oracle evidence collected during this analysis

These probes were run to resolve corpus/Oracle ambiguities. They are not exhaustive certification, but they are strong evidence for the porting decisions above.

| probe on real Oracle | observed result | consequence |
|---|---|---|
| `CAST(1 AS BIGINT)`, `CAST('x' AS TEXT)` on XE 11.2 | ORA-00902 invalid datatype | `types` cases using BIGINT/TEXT are backend-specific as authored |
| `CAST('2024-02-29' AS DATE)` / `CAST('2024-02-29 13:14:15' AS TIMESTAMP)` under default XE 11.2 NLS | ORA-01861 / ORA-01843 | string-to-date/timestamp casts must pin NLS or use literals |
| `DATE '2024-01-31' + NUMTOYMINTERVAL(1,'MONTH')` on XE 11.2 | ORA-01839; it does not clamp to 2024-02-29 | `intervals::numtoyminterval_months` has a PostgreSQL-like expectation and must be corrected |
| `NANVL(CAST('NaN' AS DOUBLE PRECISION),1)` on XE 11.2 | ORA-01722; `CAST('NaN' AS BINARY_DOUBLE)` works and NANVL returns 1 | rewrite NaN case with `BINARY_DOUBLE` |
| `DBMS_LOB.GETLENGTH(CAST('hello world' AS CLOB))` on XE 11.2 | ORA-22849; no-cast CLOB expression works | re-author `types::dbms_lob_*` in canonical form |
| overlong `VARCHAR2(3)` insert on XE 11.2 | ORA-12899 `value too large`, not text containing `too long` | correct `oracle_ddl::varchar2_length_enforced` token |
| duplicate `LOWER(email)` function-based-index insert on XE 11.2 | ORA-00001 `unique constraint ... violated`, not text containing `duplicate` | correct `oracle_ddl::unique_function_based_index` token |
| `SELECT 1 = 1 FROM dual` / boolean predicates in projection/GROUP BY on XE 11.2 | ORA-00923 | boolean projection cases are not valid pre-23ai |
| `REGEXP_SUBSTR('abc','(')` on XE 11.2 | ORA-12725 | corpus expectation ORA-12726 is wrong/proxy-specific |
| `SYS_CONTEXT('USERENV','SESSIONTIMEZONE')` on XE 11.2 | ORA-02003 invalid USERENV parameter | use `SESSIONTIMEZONE` function or version-specific replacement |
| `STRING_AGG(...)` on XE 11.2 | ORA-00904 | PostgreSQL-only spelling; Oracle equivalent is LISTAGG |
| `CROSS JOIN LATERAL` on XE 11.2 | ORA-00933 | 12c+ version gate |
| `FETCH FIRST` on XE 11.2 | ORA-00933 | 12c+ version gate |
| multi-row VALUES insert on XE 11.2 | ORA-00903/invalid syntax shape | fixtures and DML case must use single-row inserts pre-23ai |
| legacy `(+)` join predicate combined with `OR` (`translator_review::outer_join_marker_with_or_is_ora_01719` shape) | ORA-01719 | confirms that specific portable error expectation; do not overgeneralize it to every `(+) ... IN` shape — `outer_join::outer_join_in_predicate` was accepted in a live XE11 probe |
| `SET TRANSACTION` after transaction start | ORA-01453 | confirms transaction case semantics |
| `SELECT COUNT(*) ... ORDER BY id` without GROUP BY on XE 11.2 | accepted and returns the count | `oracle_dialect::session_survives_a_statement_error` has a false error premise |
| parenthesised `(SELECT 1 FROM dual)` | accepted; union form returns rows | parenthesised-query cases are valid Oracle syntax |
| `public.dual` on XE 11.2 | ORA-00903 invalid table name; `sys.dual` works | PostgreSQL public-schema cases are non-portable |
| `DBMS_METADATA.GET_DDL` for a simple table on XE 11.2 | emits `CREATE TABLE "OWNER"."TABLE"` with quoted components; an unquoted `OWNER.TABLE` substring check returns `miss` | re-author the `schemas::get_ddl_*` assertion rather than treating current output as an Oracle golden |
| `sys.product_component_version` on XE 11.2 | multiple rows, mixed `Production`/`64bit Production` statuses | exact fixture expectation is version/product-specific |
| supposedly empty dictionary stubs on XE 11.2 | not all empty in a real database | corpus zero-row facade expectations are backend artifacts |
| bind count mismatch through python-oracledb | client-side DPY errors before server execution | mismatch behavior is driver-specific, not embedded SQL semantics |

The probe methodology mattered: python-oracledb thin mode cannot connect to Oracle 11.2 (DPY-3010), so XE11 probes were executed with `sqlplus` inside the container. This is exactly the kind of client-version skew the TrixDB runner must avoid confusing with server semantics.

## 11. Recommended neutral TrixDB corpus format

Do not fork the file syntax blindly. Preserve readability and provenance, but make execution targets explicit. Recommended evolution:

```text
-- provenance: sybil/tests/corpus/oracle_dates.sql
-- source-case: oracle_dates::add_months_end_of_month_clamps
-- target: oracle>=11.2
-- tag: nls-pinned
-- case: add_months_end_of_month_clamps
SELECT ADD_MONTHS(DATE '2024-01-31', 1) FROM DUAL
-- expect:
2024-02-29
-- end
```

Recommended metadata additions:

* `provenance` and `source-case` for every imported case, satisfying FINISH.md's identity/reference requirement;
* `target` / `oracle-version` labels (`core11`, `oracle12`, `oracle19`, `oracle23ai`) instead of `# requires-pg`;
* `adaptation` notes for any intentional divergence from the source SQL/expectation;
* explicit `session` roles for setup/verify/concurrent actor;
* explicit transaction isolation/reset policy rather than lexical inference;
* typed golden values where rendering is ambiguous, especially intervals, timestamps with zones, RAW, NUMBER scale, and NULL/empty-string behavior.

Suggested port order:

1. **Harness + baseline**: neutral parser, canonical typed comparison, baseline `teams`/`people`, single-row Oracle fixtures, independent verify session.
2. **Pure low-risk semantics**: `ansi_*`, `null_semantics`, `numeric_semantics`, `oracle_numbers`, `oracle_strings` (minus version gates), `oracle_conversion`, `oracle_dates`, `intervals`, `quoting_identifiers`, `identifier_case`.
3. **Oracle structural SQL**: `pagination`, `hierarchical`, `outer_join`, `sequences`, `merge_upsert`, `multi_table_insert`, `cte`, `views`, `pivot`.
4. **Transactions and DML**: `transactions`, `transactions_concurrency`, `dml`, error-rowcount verification.
5. **DDL/catalog/session**: `oracle_ddl`, `schemas`, `data_dictionary`, `pseudocolumns_session`, after deciding privilege/catalog scope.
6. **Advanced procedural/object surface**: `plsql`, `triggers`, package cases, ROWID/materialized-view edge cases.
7. **Optional version lanes**: 23ai boolean/multi-row-VALUES, raw wire/bind stress if TrixDB later exposes wire protocol conformance tests.

## 12. Expected-failure ledgers in the source corpus

The source ledgers are backend-compatibility ledgers, not portable goldens. They must not be copied into TrixDB as expected Oracle failures without review.

`expected-failures.postgres` contains:

```text
# Expected Oracle-compatibility failures for the PostgreSQL corpus.
# Add group::case lines for known-red backlog; DBSACI_CORPUS_LEDGER=1 requires
# an exact match against failures. Remove a line when the case goes green.
#
mariadb_oracle_mode::oracle_package_function
# PostgreSQL lane gaps found by the 0.3.0 transaction-model cases (MariaDB-first
# release): SET TRANSACTION after DML is not rejected (ORA-01453), and
# ALTER SESSION SET NLS_* lives in a rolled-back temp table.
transactions_concurrency::set_transaction_after_dml_is_rejected
transactions_concurrency::alter_session_survives_rollback
# PostgreSQL lane gaps in the 0.3.0 translator-review group (the rewrite was
# MariaDB-only; the PostgreSQL translator still has these approximations).
translator_review::full_join_or_condition_no_duplicates
translator_review::insert_first_inserts_each_row_once
translator_review::insert_first_null_condition_goes_to_else
merge_upsert::merge_update_where_and_insert_where
translator_review::order_siblings_by_is_numeric
translator_review::outer_join_marker_in_subquery
translator_review::outer_join_marker_with_or_is_ora_01719
```

`expected-failures.mariadb` contains:

```text
# Expected Oracle-compatibility failures for DBSACI_CORPUS_BACKEND=mariadb.
# One group::case per line. Ledger mode (DBSACI_CORPUS_LEDGER=1) exits 0 iff
# the set of failed cases matches this file exactly among executed cases.
# Remove a line when the case goes green; never soften the Oracle expectation.
#
# Hard / fidelity-capped: no IEEE NaN; no TIMESTAMP WITH TIME ZONE.
oracle_nvl_decode::nanvl_replaces_nan
time_zones::timestamptz_rendered_in_session_zone
time_zones::timestamptz_binary_value_follows_session_zone
time_zones::timestamptz_offset_zone
time_zones::raw_timestamptz_carries_session_offset_region
time_zones::raw_timestamptz_carries_session_offset_fixed
types::timestamptz_keeps_offset
types::timestamptz_value_not_shifted_to_utc
# No honest ROWID / autonomous tx / WHERE CURRENT OF / EXCEPTION_INIT on MariaDB
# (removed corpus-shaped shims that hardcoded `id` or silently dropped semantics).
pseudocolumns_session::rowid_pseudocolumn
types::rowid_pseudocolumn_is_stable_within_query
types::rowid_round_trips_for_refetch
plsql::pragma_autonomous_transaction_block
plsql::block_cursor_where_current_of
plsql::pragma_exception_init_custom_error
```

Interpretation for TrixDB:

* Entries such as `oracle_nvl_decode::nanvl_replaces_nan` and the MariaDB TSTZ rows are backend capability gaps; they are not evidence that Oracle behaves that way.
* Entries in `translator_review` are DbSaci translator bugs; the SQL expectations remain useful if independently confirmed against real Oracle.
* `mariadb_oracle_mode::oracle_package_function` is red in the PostgreSQL lane because that lane lacks the MariaDB oracle-mode package behavior. It is not a reason to exclude the Oracle package test.
* TrixDB needs its own ledger keyed by `unimplemented semantic`, `version lane`, `reference Oracle unavailable`, or `bug`; never derive a green/golden expectation from TrixDB's current behavior.

## 13. Final accounting

* Files inventoried: **46/46**.
* Cases inventoried: **729/729**.
* Case names listed: **729**.
* Portable semantic-value estimate: **684** cases.
* Excluded-as-authored estimate: **45** cases, itemized in §6.
* Fixture directives inventoried: **68**.
* Every file received a portability classification and representative verbatim snippets in §4.

The corpus is worth porting, but the correct unit of reuse is the **Oracle-visible assertion plus provenance**, not the PostgreSQL scaffolding, backend ledger, proxy error text, or oracle-rs packet shape.

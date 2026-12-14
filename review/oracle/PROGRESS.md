# Oracle compatibility program — resumable evidence ledger

Legend: `open` `in-progress` `verified` `partial` `unsupported` `blocked` `measured rejection`

## Revisions

| repo | revision | state |
|---|---|---|
| trixdb | `2c2319f` (post section-timing checkpoint) | clean; 600/600 workspace + 542/542 gated green at `6cd7f4f` lineage |
| tnswire | `4b6080d`+ | clean, unpushed ahead of remote |
| sybil | `5d34ec8`+ | clean, unpushed ahead of remote |

## Infrastructure inventory

| resource | state | evidence |
|---|---|---|
| Java JDKs | temurin-17.0.20.1, temurin-25 present under user jdks | dir listing |
| sybil ojdbc11.jar | present at sybil/clients/java/lib/ojdbc11.jar | verified; exact version unconfirmed |
| ojdbc8 21.1.0.0 | NOT yet located — needed (exact version of hanging app) | next action |
| maven | not on PATH | — |
| python oracledb | sybil clients/python probe lineage exists | unverified locally |
| ODP.NET | sybil clients/dotnet probe lineage exists (net10.0) | unverified locally |
| oracle-rs | pure-Rust client, existing trixdb integration tests | in-tree |
| real Oracle container | not yet verified this session; gvenzl/oracle-xe lineage in sybil bench | docker available |
| abstraction.mdc app | C:\Users\Levyks\dev\eletra\eletra.mdcdataintegration\abstraction\abstraction.mdc confirmed (pom.xml, src, Dockerfile, libs) | untouched |
| diagnostic worktree | C:\Users\Levyks\dev\eletra\eletra-mdc-trixdb-wt exists — state not yet inspected | preserve unrelated work |

## Phase ledger

| ID | Requirement | Status | Evidence/next action |
|---|---|---|---|
| P0.1 | ledger artifacts | verified | this file set committed |
| P0.2 | real-driver probe harness | in-progress | inventory above; next: locate ojdbc8 21.1, standalone probe compile |
| P0.3 | differential harness skeleton | open | |
| P1.1 | reproduce ojdbc error hang | open | |
| P1.2 | req_seq/error-framing repair | open | hypothesis recorded below |
| P1.3 | error-then-reuse driver matrix | open | |
| P1.4 | E6 remainder real-client cancellation/EOF/memory/shutdown | open | |
| P2.x | SQL compatibility core | open | known entry points: NOT NULL ENABLE, scalar subqueries, TRUNC(datetime), ROWNUM pagination, DISTINCT alias ordering |
| P3.x | session model | open | |
| P4.x | data dictionary | open | |
| P5.x | JDBC metadata/IDE acceptance | open | |
| P6.x | application acceptance | open | |
| P7.x | PL/SQL staged | open | |
| P8.x | performance obligations | in-progress | see PERFORMANCE.md oracle/ + release/PERFORMANCE.md |

## Wire error-path reconnaissance (P1 pre-work, this session)

Facts established by code inspection (tnswire `4b6080d` lineage):

1. `wire.rs::write_end_of_call_jdbc` documents: "call number (ub1) — **must
   echo the request's TTC seq**". It accepts `req_seq` and `cursor_id` params.
2. `wire.rs::build_error_response_at` — the function used for ALL JDBC/thin
   error responses — hardcodes `req_seq = 0` AND `cursor_id = 0` in its
   `write_end_of_call_jdbc` call. It does not even accept req_seq.
3. `server.rs::write_error_response` receives `req_seq` from callers and uses
   it correctly on the OCI dialect path (`build_error_response_oci`), but on
   the thin/JDBC path delegates to `build_error_response_at`, dropping req_seq.
4. Additional hardcoded zeros in the error frame: end-to-end sequence,
   current-row-number (fine for errors), success iters, DALC fields.
5. The flags field is compact-encoded correctly per an earlier fix (comment
   in code); the 20c+ trailer fields presence is keyed off negotiated TTC
   version — `write_end_of_call_ext` strictness exists for a code path.

Hypothesis (per goal instruction: hypothesis, not predetermined root cause):
ojdbc thin may use the echoed call number to match an error frame to its
outstanding request; a zero echo on a nonzero request sequence could cause
the driver to disregard the frame and await further bytes → the observed
hang. Alternative hypotheses: framing length divergence under the negotiated
12.2 TTC version, missing end-of-response semantics, or cursor-id confusion.
Discriminating experiment: real ojdbc8 21.1 against a listener build with
req_seq echo repaired vs current, plus byte-level capture comparison against
real Oracle error frames (sybil bench infrastructure can capture).

## Session log

- Session 1 continued — P1.1 real-driver reproduction results (ojdbc8 21.1.0.0
  AND ojdbc11 23.5.0.24.07, temurin-17, memory listener):
  * NO HANG reproduced on simple error paths: syntax errors, missing table/
    column, unique violation, DDL duplicate, bind-count mismatch, long/multibyte
    messages — all delivered in 0-50ms with correct Oracle error codes
    (900/942/904/1/955/932) and connection reuse intact on both drivers.
  * Mid-fetch error probe: MOD and TO_NUMBER unsupported (SQL gaps, recorded);
    large multi-fetch result (200 rows via LIMIT over cross join) streamed fine.
  * DatabaseMetaData probe (the Hibernate startup surface) — MULTIPLE defects:
    1. getSchemas -> ORA-942 ALL_USERS missing (dictionary gap, expected)
    2. getTables -> 'only plain SELECT query bodies are supported' (SQL shape gap)
    3. getColumns -> **protocol error: execute SQL length does not match header**
       — WIRE PARSE BUG, evidence captured
    4. getPrimaryKeys -> ORA-942 ALL_CONS_COLUMNS missing (dictionary gap)
    5. getIndexInfo -> driver issues `ANALYZE TABLE x COMPUTE STATISTICS` (gap)
    6. getTypeInfo -> query-body shape gap
  * CAPTURED WIRE EVIDENCE (evidence-tnsdump-getcolumns.log, tnsdump.py proxy):
    ojdbc8 21.1's getColumns does NOT send plain SQL — it sends an anonymous
    PL/SQL block: `declare in_owner varchar2(256) := null; ... xyzzy
    SYS_REFCURSOR; begin in_owner := :1; ... open xyzzy for SELECT ...` —
    THE DRIVER'S METADATA IDIOM DEPENDS ON PL/SQL + SYS_REFCURSOR EXECUTION.
    This is a general driver requirement (P7-adjacent), not app-specific.
    The frame parses wrong in BOTH tnswire execute parsers: strict (fixed
    layout) misreads the preamble variant -> sql_len mismatch; the scan
    fallback also fails (cause not yet determined — next action).
  * Long-SQL fragmentation is NOT the bug: plain/prepared statements padded
    to 32KB execute fine, including multi-packet reassembly.
  * WORKTREE INVENTORY (eletra-mdc-trixdb-wt): the user's diagnostic experiment
    swapped ojdbc8->ojdbc11 23.5 AND Oracle10gDialect->PostgreSQL95Dialect —
    per goal §9 these are diagnostic-only, NOT acceptance evidence. The
    sanctioned bootstrap redirection pattern (hardcoded JDBC URL replacing
    the testcontainer) is confirmed in its diff. Worktree left untouched.
## P1.2 ROOT CAUSE RESOLVED (wire parse layer)

Frame-level analysis of the captured ojdbc8 getColumns execute frame
(tnswire/tests/ojdbc-plsql-execute-frame.hex — permanent regression test):

1. Declared sql_len (3419) EXACTLY matches the actual contiguous SQL text —
   the frame is well-formed; both tnswire parsers were at fault in cascade.
2. The scan parser correctly located the SQL, parsed all 4 bind descriptors,
   the row marker and values — then `decode_bind_value` REJECTED Oracle type
   102 (SYS_REFCURSOR), the driver's fourth (output) bind.
3. The fallback then surfaced the STRICT parser's incidental desync error
   ("execute SQL length does not match header"), masking the real cause —
   `Err(_) => Err(strict_err)` precedence was backwards given strict only
   matches oracle-rs/python-oracledb layouts exactly.

FIXES (tnswire, uncommitted at this note):
- `BindValue::RefCursor` variant; type 102 decodes without error (output
  channel bytes carry no input meaning); substitution as input literal errors
  honestly; trixdb-server-tns maps it to Value::Null preserving positional
  alignment.
- Scan error now wins over strict desync artifacts for non-underflow failures.
- Regression test: real captured frame parses with sql + 4 binds verified.

IMPORTANT STRUCTURAL FINDING for the program: JDBC metadata on this driver
generation is implemented client-side as anonymous PL/SQL blocks with
SYS_REFCURSOR outputs. Genuine DatabaseMetaData compatibility REQUIRES the
`open <rc> for <query>` idiom execution — this elevates the P7 refcursor/
anonymous-block stage from optional to metadata-critical. It is a general
Oracle capability (CallableStatement refcursor idiom), not driver-specific
interception.

## Remaining hang investigation note

No driver hang has been reproduced in any probed path. The reported
application hang while "decoding a SQL error" remains unexplained by these
results; candidate territory narrowed to: error responses to frames whose
parse previously failed at the protocol level (interaction between the
protocol error and driver state), describe-time errors, or batch/re-execute
shapes. The req_seq=0 echo discrepancy in the JDBC error path remains a
documented unresolved hypothesis — `server.rs` reads req_seq per request
(`last_req_seq`) and the OCI path uses it, but `build_error_response_at`
hardcodes 0 for thin/JDBC callers.

## Session 1 late — req_seq echo repaired (tnswire second commit)

`build_error_response_at` hardcoded req_seq=0 despite `write_end_of_call_jdbc`
documenting the echo requirement; the per-request sequence was already tracked
in server.rs and used only on the OCI path. Now threaded through the thin/JDBC
path; connect-phase errors pass zero honestly. Driver-verified: error delivery
and reuse unchanged with ojdbc8 21.1 (no regression — the driver tolerated the
zero echo in simple cases, which is why basic probes never hung; whether the
mismatch mattered in the application's exact frame sequence remains open).

Committed state: tnswire two fix commits ahead of `4b6080d`; sybil RefCursor
arms committed; trixdb convert+evidence committed. All wire tests green (89),
sybil lib 76/76 + clippy clean.

THE CRITICAL-PATH FEATURE is now unambiguous: implement the anonymous-block
`open <rc> for <query>` SYS_REFCURSOR idiom (P7 elevated) plus the dictionary
relations it surfaces (P4). Ordering decision for next sessions: dictionary
first (P4.1/P4.2 minimal core) since even a perfectly executed refcursor
query dies on missing ALL_TAB_COLUMNS; then the block execution itself.

## Checkpoint — end of session 1 (context exhausted)

Committed across all repos, all lanes green:
- trixdb: probes/evidence/ledger/convert (HEAD: oracle ledger closeout)
- tnswire `fba2d61`: REFCURSOR parse fix + req_seq echo, 89/89 tests
- sybil `121ef99`: RefCursor arms, 76/76 lib + clippy

P2.1 SCOPING FACTS for next session: sqlparser 0.62 (stock, workspace-pinned)
has NO Oracle constraint-state syntax support — `NOT NULL ENABLE`,
`ENABLE/DISABLE [NO]VALIDATE` on column or table constraints all fail at
parse. Fix options: (a) Oracle preprocessing in parser.rs following the
existing EXPLAIN/ROWID/interval-partition pattern (positions for error
reporting need care), or (b) fork/upgrade sqlparser (big bang, not justified
yet). scoping probe: `CREATE TABLE nne (id NUMBER NOT NULL ENABLE)` ->
"Expected: ',' or ')' after column definition, found: ENABLE".

- NEXT ACTIONS (exact):
  1. P4.1/P4.2: dictionary provider core — ALL_USERS, ALL_TABLES,
     ALL_TAB_COLUMNS, ALL_CONSTRAINTS/CONS_COLUMNS as real catalog-backed
     relations (goal §5 architecture, no fake rows).
  2. P7-elevated: anonymous-block + SYS_REFCURSOR open-for execution stage,
     the JDBC-metadata-critical path.
  3. P2.1 quick win: NOT NULL ENABLE parse acceptance (confirmed failing
     with real driver).
  4. SQL gaps to verify against real Oracle and implement: MOD, TO_NUMBER,
     UNION-shaped metadata queries, ANALYZE handling.
  5. Hang root cause: no reproduction yet; remaining territory documented in
     the investigation note above.
- Session 1 (this): read goal-mandated docs (release/README, roadmap/02,03,07
  wire/dialect/semantics). Checkpointed prior performance experiment:
  statement-section timing committed at trixdb `2c2319f` — decomposition
  result: entry 0.07µs / execute_statement ~85-90% / close 0.12µs of the
  ~2µs per-statement floor (memory backend, point select prepared).
  Wrote review/oracle/ artifact set. Next: P0.2 harness + P1.1 reproduction.

## Session 2 — P2.1 COMPLETE: constraint-state DDL accepted (trixdb 3fe207a)

- HEAD trixdb `3fe207a` (+ ec8a7e6 clippy-1.98 lint fallout, workspace green again).
- Decision recorded: upstream sqlparser main (post-0.62) has ZERO Oracle
  constraint-state support (verified by sparse-checkout grep of
  apache/datafusion-sqlparser-rs) — preprocessing was the only path.
- Implementation: `neutralize_constraint_states` in trixdb-sql/src/parser.rs —
  lexical DDL word scanner (strings/comments/quoted idents safe), comma-item
  splitting at paren depth <=1, per-item constraint-anchor detection
  (NOT NULL/PRIMARY KEY/UNIQUE/CHECK/REFERENCES/FOREIGN KEY/CONSTRAINT).
  ENABLE/VALIDATE blanked position-preservingly inside anchored items only;
  DISABLE/NOVALIDATE/DEFERRABLE/RELY/NORELY -> explicit DbError::Unsupported.
  Runs as retry after first parse failure, CREATE/ALTER + Oracle dialect only.
- Unit tests: 5 new in parser.rs (anchored acceptance incl. ALTER TABLE ADD
  CONSTRAINT, rejection honesty, string/quoted-ident safety, unanchored
  failure preservation). trixdb-sql full suite green; clippy -D warnings clean.
- DRIVER-VERIFIED: ojdbc8 21.1.0.0 ErrMatrix `ddl-not-null-enable` ->
  `ok rows/upd=0` + `reuse-ok` against rebuilt listener.
- KNOWN LIMIT (document, do not hide): blanking is heuristic-positioned, so a
  small class of invalid Oracle (ENABLE after bare type lists in anchored
  items) may parse. Retry-only scope makes this unreachable for valid SQL.
- Rust toolchain advanced to 1.98 mid-program: new lint fallout fixed in
  ec8a7e6 (dml counter loops now enumerate; semantics identical).

## Next actions (in order)
1. P4.1/P4.2 dictionary core: ALL_TABLES/ALL_TAB_COLUMNS/ALL_USERS/
   ALL_CONSTRAINTS/ALL_CONS_COLUMNS as real catalog-backed relations through
   the normal binder/executor. Prerequisite for ojdbc metadata (which needs
   P7 `open rc for SELECT` blocks after that).
2. Then P7 refcursor idiom -> MetaProbe getColumns verification.
3. Wire matrix completion (oracledb-python/ODP.NET lanes) when context allows.

## Session 2 late — P4.1 dictionary slice 1 COMPLETE (trixdb, committed)

- New relations (catalog-backed, reference layouts, normal executor path):
  ALL_USERS/USER_USERS, ALL_OBJECTS/USER_OBJECTS, ALL_SEQUENCES/USER_SEQUENCES,
  ALL_IND_COLUMNS/USER_IND_COLUMNS. Tagged composite OBJECT_ID encoding
  documented in code (type<<48 | scoped ids) — counters are per-type/per-table
  in storage but Oracle requires database-wide uniqueness.
- Resolution fix in planner.rs: public-synonym semantics (unqualified resolves
  anywhere, SYS-qualified resolves, other-schema does not; user objects shadow).
- DRIVER-VERIFIED ojdbc8 21.1.0.0 MetaProbe: **getSchemas PASSES end-to-end**
  (rows=1, TABLE_SCHEM=SCOTT, reuse-ok) — first green DatabaseMetaData op.
  Current honest failure frontier: getTables/getTypeInfo = PL/SQL block parse
  ("only plain SELECT query bodies"); getColumns = SYS_REFCURSOR; getPrimaryKeys
  = ALL_CONS_COLUMNS missing; getIndexInfo = ANALYZE TABLE unsupported.
- 8 integration tests tests/dictionary.rs; full trixdb-sql suite green (67 ok
  suites, 0 failures).

## CRITICAL-PATH ANALYSIS for next session (P7 is now the blocker)

Every remaining metadata operation except getPrimaryKeys is blocked on the
PL/SQL anonymous-block + SYS_REFCURSOR idiom, not on dictionary coverage:
  declare rc sys_refcursor; begin open rc for SELECT ...; :out := rc; end;
Components needed (dependency order):
  1. PL/SQL block lexer/parser: sqlparser cannot parse blocks — needs a
     proprietary minimal recognizer in parser.rs (DECLARE vars, BEGIN...
     END, OPEN rc FOR <query>, assignments, bind-out assignments).
  2. trixdb-sql block executor: variable scope, execute the SELECT, expose
     the cursor as a refcursor-typed out-bind value.
  3. tnswire: type-102 OUT bind encode path — cursor-id allocation and the
     refcursor result frames back to the driver (decode side already errors
     honestly since bac53d0; the encode/server side is the work).
  4. Then ALL_CONSTRAINTS/ALL_CONS_COLUMNS (constraint catalog extension in
     ddl.rs — PKs/FKs/CHECKs are not currently cataloged as named objects)
     unblocks getPrimaryKeys/getImportedKeys/getExportedKeys.
Also queued: ANALYZE TABLE no-op-vs-honest decision for getIndexInfo;
ALL_TABLES/ALL_TAB_COLUMNS full reference column expansion for IDEs.

## Session 2 end — P4.2 constraints COMPLETE; TWO metadata ops green (trixdb HEAD)

- ALL_CONSTRAINTS/ALL_CONS_COLUMNS (+USER variants): real PK/unique constraint
  rows, reference leading columns, honest enforcement metadata.
- FIDELITY FIX: declared constraint names were silently dropped (sqlparser
  puts inline `CONSTRAINT x` names on ColumnOptionDef wrapper, not variant).
  PK declared names now become the primary-alias index name (shared Oracle
  namespace, no format change). Inline + table-level covered.
- DRIVER-VERIFIED ojdbc8 21.1.0.0: **getPrimaryKeys PASSES** (rows=1,
  COLUMN_NAME=ID KEY_SEQ=1, reuse-ok) via exact frame-32 comma-join shape.
  GREEN metadata ops: getSchemas, getPrimaryKeys. P7-blocked: getTables,
  getTypeInfo, getColumns (+SYS_REFCURSOR). getIndexInfo additionally needs
  an ANALYZE TABLE decision.
- FRAME EVIDENCE harvested into this analysis (frames committed):
  getColumns block queries ALL_TAB_COLS (not ALL_TAB_COLUMNS!) with
  data_type_owner/virtual_column/user_generated/data_default, nested DECODE,
  scalar subquery against ALL_TYPES, LIKE ESCAPE '/', in-vars assigned from
  binds then `:4 := xyzzy`. Exact text in evidence-frame28.hex.
- trixdb-sql full suite green incl. 10 dictionary tests.

## Exact next actions (priority order)
1. P7 scaffolding — highest value: everything else in metadata is blocked
   here. Sub-slices: (a) minimal PL/SQL block recognizer in parser.rs for the
   observed driver idiom: DECLARE section with `name type [:= default];`,
   BEGIN, assignments `var := :N` / `:N := var`, `OPEN rc FOR <select>`,
   END; (b) block executor producing refcursor out values; (c) tnswire
   type-102 out-bind encode path + cursor frames. Frame-28 text is the
   exact acceptance shape.
2. ALL_TAB_COLS relation (superset incl. data_type_owner, virtual_column,
   user_generated, data_default) — required by the getColumns query text.
   ALL_TYPES minimal (scalar subquery target, may return zero rows honestly).
3. LIKE ESCAPE semantics verification (Oracle '/' escape in driver queries).
4. ANALYZE TABLE decision for getIndexInfo; full ALL_TABLES/ALL_TAB_COLUMNS
   reference column expansion; catalog DDL timestamps extension.
5. Standing: wire matrix lanes (oracledb-python, ODP.NET), DbSaci regression
   green, check.py for ALL cargo, never push.

## Session 3 — P7 wire protocol REVERSE-ENGINEERED from real Oracle captures

Captured python-oracledb 4.0.2 thin AND ojdbc8 21.1 executing SYS_REFCURSOR
blocks against real Oracle 23.4 (trixdb-bench-oracle container, FREEPDB1)
through tnsdump proxy. Logs: /tmp/ora-capture.log, /tmp/ora-py.log (volatile —
re-capturable; key frames decoded below). Reference implementation:
github.com/oracle/python-oracledb thin driver (cloned /tmp/oracledb-src),
whose write side is documented and read side is the authoritative spec for
what a server must emit.

### REFCURSOR protocol facts (verified against real wire bytes)

1. EXECUTE request for a block: func 0x5e, options bitmask PARSE(0x01)
   BIND(0x08) EXECUTE(0x20) PLSQL_BIND(0x400) (+0x20000 observed). Refcursor
   out binds appear in the bind descriptor area with type byte 0x66 (102) —
   confirmed in capture tail after `end;`.
2. EXECUTE RESPONSE for PL/SQL with out binds is a message sequence:
   first TNS_MSG_TYPE_IO_VECTOR (0x0b) — bind directions per bind
   (INPUT/OUTPUT/INOUT per python base.pyx _process_io_vector) — then
   TNS_MSG_TYPE_ROW_DATA (0x07) carrying out-bind values, then end-of-call.
3. A SYS_REFCURSOR out-bind value inside row data is encoded as:
   ub1 length byte, then a FULL DESCRIBE-INFO of the cursor's result columns
   (same format as query describe — tnswire already emits these for queries),
   then ub2 cursor id (python base.pyx ORA_TYPE_NUM_CURSOR branch).
4. THE FETCH MECHANISM IS RE-EXECUTE, not TNS_FUNC_FETCH: both ojdbc8 and
   python-oracledb fetch refcursor rows by sending a FULL EXECUTE frame
   (0x5e) with cursor_id=<refcursor id>, sql_len=0 (no SQL text) and
   num_iters=array size. python execute.pyx docstring: 'the statement refers
   to a REF cursor (no sql is defined)' forces a full execute. Server
   semantics: resume pulling rows from the already-open cursor.
   CONSEQUENCE FOR TNSWIRE: server.rs currently answers ORA-01003 to
   no-sql executes (statement-cache probe path) — must instead treat them as
   re-execute/fetch when the named cursor is live. ojdbc frame example:
   options 0x00028040 (FETCH 0x40 + NOT_PLSQL 0x8000 + 0x20000), iters=100.
5. Rows response for re-executed refcursor = same shape as ordinary query
   fetch: ROW_HEADER (0x06) + ROW_DATA (0x07) values + end-of-call with
   ORA-01403 at EOF (localized server-side; english fine).
6. ub4 header fields are fixed 4-byte big-endian (verified: sql_len=162
   appears as 00 00 00 a2 immediately before SQL text at the al8i4 vector).
   The leading header fields however did NOT align with python's documented
   write order (cursor/ptr/sql_len) — the leading sql_len copy at byte 10 is
   a VARIABLE-length encoding. DECODE UNFINISHED: exact header field layout
   of ojdbc-variant frames is still empirically handled by tnswire's scan
   parser — do not need perfect knowledge there since parse already works.
7. What MATTERS for implementation is the RESPONSE side, which is fully
   specified by python's read path: io vector layout (flag u1, num_requests
   ub2, num_iters ub4, num_iters_this ub4, uac_len ub2, bitvec, rowid, then
   1 byte direction per bind), describe-info (already implemented in
   tnswire), row data values, end-of-call.

### Implementation plan derived (P7 slices)
- P7a engine: PL/SQL block recognizer+executor in trixdb-sql (general idiom
  grammar: DECLARE vars, BEGIN, `var := expr` assignments, OPEN rc FOR
  select, `:N := var` out assignments, END). Outcome carries out binds with
  cursor values as streaming cursors.
- P7b contract: tnswire Reply variant for out binds incl. cursor values.
- P7c wire: encode io-vector + row-data-with-refcursor-describe + end-of-call
  in execute response; register refcursor ids in the existing cursor table;
  no-sql execute => re-execute/fetch from live cursor instead of ORA-01003
  (keep ORA-01003 only when cursor unknown).
- P7d driver-verify MetaProbe getTables/getColumns/getTypeInfo.

---

## Session 3 checkpoint — P7a engine done; architecture mandate reprioritizes

### Completed this session
- **P7a PL/SQL block engine** committed `d191779`: real lexer/parser/executor
  in crates/trixdb-sql/src/plsql.rs (not string matching). DECLARE with typed
  defaults, BEGIN..END, plain assignments, OPEN cursor FOR query, out-bind
  capture. Host references substitute in the AST (sqlparser visitor) — never
  textual — type-preserving, case-insensitive per PL/SQL. Everything outside
  the subset fails honest unsupported. Outcome::Plsql carries typed out binds
  with streaming cursors. 9 tests incl. exact ojdbc block shape; 459/459
  package green, clippy clean. Wire conversion staged with explicit error
  (trixdb-server-tns session.rs Outcome::Plsql arm).

### Architecture mandate (user, binding) — reprioritizes everything
Full text now in PLAN.md "Architecture invariants". Key ordering change:
**A0 dialect/system-relation architecture comes BEFORE further dictionary
growth and before P7b/c wire completion**, because the Oracle dictionary must
not grow further inside the generic virtual_tables.rs and the wire work does
not depend on the dictionary refactor. Dependency order now:
  A0.1 framework → A0.2 Oracle provider move → A0.3 MySQL proof provider →
  A0.4 cross-dialect tests → A0.5 catalog audit → then resume P7b/P7c/P7d →
  P5 metadata acceptance → P6 application.
Performance obligations are individually tracked in PLAN.md P8.1–P8.14.

### Exact next actions
1. A0.1+A0.2: create crates/trixdb-sql/src/sysrel/ framework module; move
   Oracle dictionary relations out of virtual_tables.rs into
   sysrel/oracle/; planner resolves through a dialect-dispatched registry
   with zero Oracle-name/SYS logic. Keep behavior identical (tests pin it).
2. A0.3: sysrel/mysql/ provider — information_schema.SCHEMATA/TABLES/
   COLUMNS/STATISTICS/TABLE_CONSTRAINTS/KEY_COLUMN_USAGE/VIEWS + SHOW
       TABLES/COLUMNS/CREATE TABLE execution path.
3. A0.4 cross-dialect tests per PLAN.
4. A0.5 catalog audit — identifier folding/ownership separation gaps
   become tracked ledger items.
5. Resume P7b: tnswire Reply::PlsqlOut contract; P7c wire encode of
   io-vector + refcursor describe + cursor registration + no-sql
   re-execute-as-fetch (evidence in ledger above); P7d MetaProbe.
6. Driver-verify everything claimed end-to-end with real ojdbc8 21.1.

---

## Session 3b — A0 architecture phase implemented (framework + MySQL proof)

### A0.1+A0.2 system relation framework — DONE
- crates/trixdb-sql/src/sysrel/mod.rs: dialect-neutral framework —
  ScanContext (catalog/txn/session), RowStream streaming contract,
  SystemRelation trait (typed columns + scan with projection-pushdown
  contract), SystemRelationProvider resolution trait, SystemRelationExec
  streaming executor. No vendor names anywhere in the framework.
- sysrel/oracle.rs: the entire Oracle dictionary moved behind the provider.
  PUBLIC-synonym fallback and SYS-ownership resolution rules live ONLY in
  the provider now. planner.rs contains zero Oracle dictionary logic — the
  hardcoded SYS/schema block deleted, replaced by one framework call.
- virtual_tables.rs deleted. All 10 dictionary tests + full suite green.

### A0.3 MySQL proof provider — DONE (no networking, per mandate)
- sysrel/mysql.rs: information_schema.SCHEMATA/TABLES/COLUMNS/STATISTICS/
  TABLE_CONSTRAINTS/KEY_COLUMN_USAGE/VIEWS deriving from the same canonical
  catalog. MySQL-accurate representations: BASE TABLE/VIEW types, YES/NO
  nullability, bigint/varchar/decimal type names, PRI/UNI column keys,
  PRIMARY naming for the pk index. Resolution requires explicit
  information_schema qualification (real MySQL semantics).
- SHOW TABLES (incl. FULL + LIKE filters) / SHOW COLUMNS / SHOW CREATE TABLE
  implemented as dialect frontend grammar over canonical catalog state,
  hooked in the session dispatch gated to the MySQL dialect.

### Canonical catalog spelling preservation (invariant 2) — DONE
- TableDef/ViewDef/IndexDef/ColumnDef now carry declared spellings captured
  at DDL time (raw ident text before case folding). The uppercase-folded
  key is reframed in ident.rs as what it always was architecturally: the
  case-insensitive RESOLUTION KEY shared by both dialects, never identity.
- catalog_codec (TLV, K1.3): optional spelling tags 9/7/6/7 for
  table/index/column/view — old objects decode with canonical fallback.
- Oracle representations display canonical keys (correct Oracle semantics);
  MySQL representations display declared spellings.

### A0.4 cross-dialect verification — DONE, 10 tests in sysrel_cross.rs
- Same object identity visible across dialects both directions; Oracle
  canonical vs MySQL spelling representations individually correct.
- Name leakage verified both directions (USER_TABLES/ALL_OBJECTS/SYS.*/DUAL
  absent in MySQL; information_schema absent in Oracle; unqualified TABLES
  in MySQL is a user table reference).
- DROP/CREATE INDEX/constraint propagation verified in both representations.
- MVCC snapshot correctness verified (cross-transaction visibility requires
  a new snapshot — correctness, not propagation failure).
- Memory template fork + persistent reopen preserve metadata and spellings.
- Prepared handles reject cross-dialect execution with the fingerprint
  mismatch error.

### A0.5 tracked gaps (must not ship as silent deviations)
- ALTER TABLE ADD COLUMN does not exist in the engine for ANY dialect —
  pre-existing engine capability gap; ALTER propagation verifies when it
  lands. Engine feature, not dialect architecture.
- Declared TYPE text is not preserved in the canonical catalog — Oracle
  NUMBER vs MySQL INT both canonicalize to integer/decimal; information_
  schema type names are one-directional mappings (documented approximation
  in mysql.rs). Fix: capture declared type text at DDL, per invariant 2.
- MySQL lower_case_table_names=0 (Linux) case-sensitive resolution is a
  future resolution-policy variant; current keys implement the case-
  insensitive lctn=1 semantics shared with Oracle folding.
- MySQL column-name case-insensitivity independent of table names is a
  resolution-layer refinement not yet implemented.
- Temporal canonical representation collapses Oracle DATE/TIMESTAMP and
  MySQL DATE/DATETIME/TIMESTAMP into one microsecond-utc type — invariant 4
  demands representation preserving their differences; design owed.
- Isolation levels are not yet explicit dialect policies (single snapshot
  model); invariant 4 capability/policy split owed.

### Exact next actions
1. A0 validation: full package regression + clippy, then commit.
2. Resume P7b: tnswire Reply::PlsqlOut contract; P7c wire encode
   (io-vector + refcursor describe + cursor registration + no-sql
   re-execute-as-fetch — byte evidence in session-2 ledger); P7d MetaProbe
   driver verification.
3. P2 SQL core continues after P7 unblocks metadata acceptance.

---

## Session 4 — P7 wire complete + set operations: 4/6 MetaProbe operations green

### P7b/c/d refcursor wire path — COMPLETE (tnswire 88c9972, trixdb d9b83ec)
- tnswire Reply::Plsql contract with typed out binds (cursor/scalar).
- Wire encoding driver-verified byte-exact against real Oracle captures:
  io-vector header (flag 0x05, directions 0x20 IN/0x10 OUT), cursor out
  value = 0x4c length byte + full jdbc describe-info + ub2 cursor id +
  trailing sb4 zero; re-execute 0x5E no-sql frame fetches refcursor rows
  (rows + row-header, ORA-1403 when drained).
- Return-parameters block: al8o4l array with >=3 entries (ojdbc indexes
  [0..2] unconditionally — readRPA bytecode-decompiled spec).
- SYS_REFCURSOR rejection gate removed from ttc.rs — the engine implements
  the idiom.
- RcProbe.java real ojdbc8 21.1.0.0: all 3 cases pass (dual-cursor,
  table-cursor, input-scalars); correct rows/labels, connection reusable.
- KNOWN GAP: python-oracledb refcursor fails DPY-5002 (read integer length
  4 expecting <=2) — framing misalignment in the python driver's distinct
  read path; capture decoded, fix iteration owed. Does not affect ojdbc.
  Tracked as P7-gap-1.

### Set operations — COMPLETE (this commit)
UNION/UNION ALL/INTERSECT/EXCEPT/MINUS through the ordinary planner/executor:
- planner.rs: recursive SetExpr planning (nested set ops, Query operands),
  ORA-01789 column-count mismatch, ORA-01790 type-mismatch analogue,
  numeric widening (Int64 < Decimal canonicalized < Float64) via CoerceExec,
  varchar-length relaxation, first-branch naming (Oracle rule).
- executor.rs: ConcatExec, SetOpExec (intersect/except hash-set semantics),
  reuse of DistinctExec numeric-domain dedup — NULL keys compare equal in
  dedup per Oracle. OperatorLimits cancellation/budgets attached everywhere.
- ORDER BY over compound queries binds strictly against output column names
  (input-carry strip disabled for set ops — the Oracle rule).
- 8 engine tests incl. exact driver shapes; 477/477 package green; clippy
  clean.

### DRIVER-VERIFIED ojdbc8 21.1.0.0 MetaProbe — 4 of 6 operations pass
- getSchemas: ok (1 row)
- getTables: **ok** — real rows, correct TABLE_SCHEM/NAME/TYPE (was: plain-
  SELECT rejection)
- getPrimaryKeys: ok (correct COLUMN_NAME/KEY_SEQ)
- getTypeInfo: **ok** — 28 rows, driver's literal-union query executes fully
- Remaining frontier, both honest-fast with reusable connections:
  - getColumns: SCOTT.ALL_TAB_COLS missing (dictionary relation — next)
  - getIndexInfo: ANALYZE TABLE ... COMPUTE STATISTICS unsupported statement
    (needs accept-and-noop decision — engine has no statistics)

### Exact next actions
1. ALL_TAB_COLS dictionary relation with driver-needed columns (data_type_
   owner, char_length, data_default, virtual_column, user_generated) —
   exact column list in session-2 ledger frame-28 extraction.
2. Verify DECODE / LIKE ESCAPE '/' / substr coverage against the captured
   getColumns query text; implement what is missing (P2 core).
3. Correlated scalar subquery support check: (SELECT a.typecode FROM
   ALL_TYPES a WHERE ...) — plus ALL_TYPES dictionary decision.
4. ANALYZE TABLE handling decision (noop-accept vs honest-unsupported —
   evidence: Hibernate never issues it; getIndexInfo is the only driver
   path).
5. P7-gap-1: python-oracledb refcursor framing iteration.
6. Full MetaProbe pass + P5 metadata acceptance shaping.

### Scalar subquery design (in progress, session 4 — resumable spec)
Driver getColumns needs `(SELECT a.typecode FROM ALL_TYPES a WHERE
a.type_name = t.data_type AND ...)` — correlated scalar subquery in a
projection. Engine reality: bind values bake as literals at plan time
(one-shot plans), executors are 'static with Arc<FrozenReadView> +
Arc<CatalogState> available. DECIDED DESIGN (architecture-consistent):
1. Binder captures Expr::Subquery raw AST + outer-scope snapshot into a
   side table; BoundExpr::ScalarSubquery{slot, data_type} is a placeholder.
2. Planner post-pass per capture: correlation analysis by binding with
   outer-scope chaining; correlated refs in the AST are replaced once by
   unique placeholder markers; probe-plan with NULL literals validates the
   shape statically and discovers the output type (honest early errors).
3. Execution: projection-level wrapper executor re-plans the marked AST
   per row with correlation values substituted as literals (consistent
   with the engine's literal-baking architecture), pulls at most 2 rows:
   0 rows -> NULL, 1 -> value, 2+ -> ORA-01427 single-row subquery error.
   Uncorrelated subqueries execute once and cache. Re-plan cost per row is
   documented; dictionary-scale queries are tiny.
4. BoundExpr tree rewrite per row substitutes slot values as Literals
   before synchronous eval — no eval-signature changes anywhere.
Scope: any expression position inside projections first (the driver
shape); WHERE-clause scalar subqueries share the machinery if the
predicate evaluation path supports the same rewrite.

### Scalar subqueries — COMPLETE, getColumns driver-verified (5/6 MetaProbe)
Implemented per the design above with one architectural simplification:
correlation needs no AST marking at all — outer references substitute as
literals during per-row re-planning through the binder's outer-scope chain
(resolve_outer), and the evaluation operator appends one column per capture
to each row, so rewritten projection expressions are ordinary column reads.
- Binder: ScalarSubqueryCapture side table gated to projection positions
  (honest unsupported elsewhere); outer-scope cascading resolution with
  literal substitution; probe-planning validates shape/types statically.
- SubqueryEvalExec: per-row re-plan+execute (documented cost, consistent
  with the engine's literal-baking architecture), 0 rows -> NULL, 2+ ->
  ORA-01427, multi-column -> ORA-00913 at plan time. Uncorrelated captures
  execute once and cache (correlation detected at probe time).
- Consistency: scans read the outer statement's frozen view and pinned
  catalog exactly; a dedicated side transaction exists only because the
  planner's read context requires one for partition metadata visibility —
  documented approximation for interval-partitioned tables inside subqueries.
- KEY BUG FIXED in scan binding: speculative binder clones silently dropped
  correlation observations (and would have dropped captures) — merged-back
  through bind_preserving at all scan-binding sites.
- Nested scalar subqueries and aggregate-projection positions are honest
  unsupported errors, not silent deviations.
- 6 engine tests incl. exact driver DECODE shape; 487/487 package green;
  workspace clippy -D warnings clean.
DRIVER-VERIFIED ojdbc8 21.1.0.0 MetaProbe: **getColumns ok rows=4** with
correct DATA_TYPE mapping (NUMBER -> jdbc 2). Now green: getSchemas,
getTables, getColumns, getPrimaryKeys, getTypeInfo. Sole remaining:
getIndexInfo blocked on ANALYZE TABLE COMPUTE STATISTICS (decision owed —
noop-accept vs honest unsupported; Hibernate usage analysis needed).

### Exact next actions
1. ANALYZE TABLE handling decision + implementation -> getIndexInfo.
2. P5 metadata acceptance: full MetaProbe matrix + Hibernate startup probe.
3. P7-gap-1: python-oracledb refcursor framing iteration.
4. Continue P2 surface as application probes demand.

### ANALYZE TABLE + statistics columns — COMPLETE, MetaProbe 6/6 green
Decision: ANALYZE TABLE ... COMPUTE STATISTICS is a semantic no-op, NOT
invented data. Optimizer statistics are cost inputs only — they never
change query results — and this engine's planner consumes none, so there
is nothing to compute. The statement validates table existence exactly
like Oracle (ORA-00942 for missing objects) and reports success.
Dictionary statistics columns (ALL_TABLES.NUM_ROWS/BLOCKS,
ALL_INDEXES.DISTINCT_KEYS/LEAF_BLOCKS plus TABLE_OWNER) exist with honest
NULL values. 3 tests in analyze_stats.rs.
DRIVER-VERIFIED ojdbc8 21.1.0.0: **all six MetaProbe operations green —
getSchemas, getTables, getColumns, getPrimaryKeys, getIndexInfo (rows=2:
table-statistics row + index row), getTypeInfo** — with connection reuse
throughout and zero hangs. This completes the DatabaseMetaData surface
that ORM tooling (Hibernate et al.) exercises at startup.

### Exact next actions
1. P5 metadata acceptance: extend MetaProbe beyond the six core operations
   (getExportedKeys/ImportedKeys getTablePrivileges, etc. — capture first,
   honest unsupported where surface is missing).
2. Hibernate startup probe against real application-shaped DDL — the
   original hanging-application reproduction territory.
3. P7-gap-1: python-oracledb refcursor framing iteration.
4. Wire-fidelity sweep: ojdbc11/ODP.NET driver matrix on the green
   metadata operations.

### SYS_CONTEXT + Hibernate startup — COMPLETE, original symptom territory green
SYS_CONTEXT('USERENV', ...) implemented as bind-time literal resolution
(session-fixed values): CURRENT_SCHEMA/SESSION_USER/CURRENT_USER/
SESSION_SCHEMA answer truthfully; unknown namespaces/keys are honest
unsupported errors mirroring ORA-02003 — no invented values. Hibernate
uses CURRENT_SCHEMA for validation namespace resolution, which is why
schema-validate reported "missing table" before this landed despite the
table being visible through metadata.
DRIVER-VERIFIED ojdbc8 21.1.0.0 + Hibernate 5.5.9.Final (javax.persistence
2.2), HbProbe: **fixture DDL, SessionFactory bootstrap with
hbm2ddl.auto=validate in 598ms, entity persist, entity readback with
correct values — all green, zero hangs**. This is the exact startup path
of the original hanging application; the symptom does not reproduce
anywhere in the metadata/bootstrap/persist territory.
Probe artifacts: review/oracle/probes/java/HbProbe.java + SimHb.java +
hbprobe.cp.txt (classpath manifest for the Hibernate dependency closure,
all jars from the local .m2).

### Exact next actions
1. Hibernate frontier extension: sequences/identity columns, HQL queries,
   pagination (ROWNUM emulation surface), update/delete, relationships —
   capture-driven exactly like metadata.
2. P5: extend MetaProbe matrix (getExportedKeys/ImportedKeys etc.).
3. P7-gap-1: python-oracledb refcursor framing iteration.
4. Driver matrix: ojdbc11/ODP.NET.

### FROM derived tables — COMPLETE, full HbProbe green
FROM-clause derived tables plan recursively through the ordinary query
planner: the inner executor becomes the relation's row source and joins/
filters/projection treat it exactly like a base scan. Fidelity correction
during implementation: Oracle PERMITS aliasless derived tables (SQL Server
is the dialect that requires them) — columns are then unqualified. Column
names fold like identifiers; expression-derived unreachable names error on
resolution exactly like Oracle. LATERAL and column-list aliases are honest
unsupported. 6 engine tests including the verbatim Hibernate pagination
idiom `select * from (select row_.*, rownum rownum_ from (...) row_ where
rownum <= :1) where rownum_ > :2` — ROWNUM machinery (P3.x) composes with
derived tables with zero additional work, exactly as the layering intended.
DRIVER-VERIFIED ojdbc8 + Hibernate 5.5.9: **full HbProbe green — bootstrap/
validate, persist, readback, HQL-where (rows=1), pagination (rows=1,
first-name=grace correct), update, delete — zero hangs throughout.**

### P7-gap-1 CLOSED — python-oracledb refcursor framing fixed
Three wire bugs fixed in tnswire, each byte-evidenced against the live
Oracle 23.4 python-oracledb capture and the thin-driver cython source:
1. The refcursor out-value describe hardcoded the jdbc layout for every
   driver. Thin clients (python-oracledb, oracle-rs) consume the compact
   thin describe — same structural divergence as query describes. Now keyed
   on the same newer_describe_framing predicate, sharing the exact
   per-column writer with the query describe so the two can never drift.
2. Precision/scale in the thin describe are raw bytes, not compact sb1
   (python-oracledb's own bind-metadata write side uses write_uint8 for
   both — the layouts mirror). The compact-sb1 encoding is jdbc-only.
   This was a LATENT BUG IN ALL PYTHON THIN QUERY DESCRIBES with nonzero
   numeric precision — plain SELECT over a NUMBER column failed DPY-5002
   before this fix and now returns correct rows.
3. The return-parameters block omitted the registration-info length ub2
   that python reads unconditionally; the client consumed the end-of-call
   message type as a length and desynced. Real Oracle writes the zero
   length exactly there (visible in the capture).
VERIFIED python-oracledb 4.0.2 thin: full refcursor round-trip — PL/SQL
block, cursor open, fetch correct rows, plus plain SELECTs with numeric
columns. ojdbc regression-checked simultaneously: RcProbe 3/3, MetaProbe
6/6 still green — the driver-keyed divergence is correct in both directions.

### HANG ROOT-CAUSE FIXED — TNS_CCAP_BIG_CHUNK_CLR capability mismatch (the original symptom class)
The extended MetaProbe run exposed a client hang in getProcedures. Isolation
evidence chain: the engine produced the honest error in microseconds
in-process; simple error queries delivered fine through the wire; the
getProcedures query and minimal reductions of it hung the client forever.
Bisection pinned the trigger exactly: any error message over 252 bytes
(pad=13 len=249 ok; pad=14 len=259 hang). Root cause in tnswire:
`write_bytes_with_length` always emits the big-chunk CLR framing
(`[0xFE][ub4 len][bytes]…[ub4 0]`), but SERVER_COMPILE_CAPS byte 37
(`TNS_CCAP_TTC3`) did not advertise bit `0x20` (`TNS_CCAP_BIG_CHUNK_CLR`).
ojdbc thin keys its CLR decode off the SERVER capability
(`T4CConnection.hasServerCompileTimeCapability(37, 0x20)` →
`useCLRBigChunks`): without the bit it reads raw single-byte chunk lengths
(`unmarshalCLR` small-chunk path), misreads the first compact ub4 length
byte as a tiny chunk, desynchronizes the stream and waits forever for bytes
that never arrive — a silent client hang with the server idle, exactly the
original application's symptom class. python-oracledb thin reads the
big-chunk framing unconditionally, so advertising the bit is the coherent
fix for every thin client (small-chunk writing would break python).
Evidence: real Oracle 23.4 capture of a 433-byte error chunk framed
`fe 02 01 b1` == compact ub4 — identical to the tnswire encoder.
FIX: one bit in `src/wire.rs` SERVER_COMPILE_CAPS + regression tests
(tnswire commit 5325af3). VERIFIED: error messages 229–919 bytes deliver
correctly, getProcedures now fails fast and honestly in 62ms, python
refcursor probe / RcProbe / HbProbe / MetaProbe all stay green.
LESSON for the ledger: any undelivered error or wire desync is a potential
silent client hang — wire-length framing at encoding boundaries (252/254)
must be regression-tested at the threshold, not just below it.

### Extended DatabaseMetaData matrix — 11/12 driver-verified
MetaProbe extended to 12 operations: getSchemas, getTables, getColumns,
getPrimaryKeys, getIndexInfo, getTypeInfo, getImportedKeys, getExportedKeys,
getBestRowIdentifier, getVersionColumns, getTablePrivileges, getProcedures.
Dictionary extensions (honest-empty where infrastructure does not exist):
ALL_TAB_COLUMNS gained DATA_PRECISION/DATA_SCALE/CHAR_LENGTH/
DATA_TYPE_OWNER as honest NULLs; ALL_TRIGGER_COLS, ALL_TAB_PRIVS,
ALL_PROCEDURES, ALL_ARGUMENTS resolve with correct reference column layout
and zero rows — the driver's joins bind against them even when no row can
qualify. DRIVER-VERIFIED ojdbc8: 11/12 green including zero-row correct
shapes for imported/exported keys, best-row identifier, version columns and
table privileges. Remaining: getProcedures fails fast and honestly —
`NOT EXISTS` (correlated semi/anti-join) is a real engine feature gap,
tracked below.

### EXISTS/NOT EXISTS — COMPLETE, MetaProbe 12/12 driver-verified
EXISTS predicates ride the scalar-subquery capture pipeline rather than a
separate semi-join machinery: binding rewrites the subquery projection to
a constant (SQL defines EXISTS over row existence alone — value nullness
cannot proxy it, exactly the driver `SELECT NULL` shape), captures it with
a first-row-only flag, and emits the ordinary IS [NOT] NULL test over the
capture slot. WHERE-position capture processing inserts the evaluation
operator below the filter and mirrors the appended columns as hidden scope
columns ahead of ROWNUM, so every downstream index — ROWNUM references
included — stays correct by construction (verified: ROWNUM + EXISTS in
one query returns correct numbering). Scan ownership/extraction of the
selection disables syntactically for subquery-bearing WHERE clauses, which
routes them through the residual-filter path; simple conjuncts still
extract. Per-row evaluation re-plans through the literal-baking machinery
exactly like scalar subqueries, at the same documented cost. A side effect
of the shared pipeline: scalar subqueries in WHERE positions now execute
correctly too (previously honest-unsupported). Multi-row EXISTS never
raises ORA-01427 — verified. EXISTS over set operations stays honest
unsupported. 7 engine tests + driver verification: **MetaProbe 12/12 green
with real ojdbc8 21.1.0.0 — the complete extended DatabaseMetaData matrix
(getSchemas/getTables/getColumns/getPrimaryKeys/getIndexInfo/getTypeInfo/
getImportedKeys/getExportedKeys/getBestRowIdentifier/getVersionColumns/
getTablePrivileges/getProcedures), zero hangs, all shapes correct.**
Regression: 504/504 trixdb-sql, clippy clean, HbProbe/RcProbe/python
refcursor probe all still green.

### Hibernate sequences/relationships — COMPLETE, Oracle-parity verified
HbSeqProbe (review/oracle/probes/java/HbSeqProbe.java) covers the ORM
sequence/relationship frontier end-to-end: sequence-generated ids
(`select SEQ.nextval from dual` + id-in-insert idiom), fixture DDL,
bootstrap, persist, relationship persist, HQL joins, fetch-joins and lazy
initialization. Two engine gaps fixed along the way: all_sequences
MIN_VALUE/MAX_VALUE now carry Oracle DDL-time defaults (ascending: min 1,
max i64::MAX) so Hibernate's dialect bootstrap no longer NPEs reading
them; LAST_NUMBER stays honest NULL (runtime state — separate item).
DIFFERENTIAL EVIDENCE: the probe output on TrixDB is byte-identical to
real Oracle 23.4 (docker FREEPDB1) line-for-line, including the
`rel-read author=null` / `authorId=0` lazy-proxy behavior — that anomaly
is a Hibernate field-access artifact, not an engine divergence; the wire
capture proves correct bytes end-to-end (bind `c1 02`, row id/fk/title
correct on the wire). The probe is now a reusable oracle-vs-trixdb
differential fixture: same output on both ends means behaviorally
indistinguishable.

### Driver matrix — ojdbc11 23.5 COMPLETE (12/12 + HbSeqProbe)
The newest-generation thin driver needed three deltas over ojdbc8, all
root-caused to byte-level evidence and driver-verified:

1. getColumns reads `T.IDENTITY_COLUMN`/`T.VIRTUAL_COLUMN` (the 12c+
   all_tab_cols surface) — IDENTITY_COLUMN added as an honest constant 'NO'
   (identity columns do not exist in the engine; VIRTUAL was already there).
2. getIndexInfo runs `begin DBMS_STATS.GATHER_TABLE_STATS(:1,:2); end;`
   instead of ojdbc8's ANALYZE — the PL/SQL subset gained procedure-call
   parsing (dotted names, balanced-paren argument validation) with a
   whitelist executor: GATHER_TABLE_STATS is an honest noop for exactly the
   documented ANALYZE reason (no cost statistics exist), every other
   procedure errors unsupported.
3. THE HANG CLASS, again: a PL/SQL block with zero OUT binds emitted an
   empty row-data message (0x07) into the response stream — the driver's
   next read picked it up as a malformed row descriptor (NPE inside
   T4CTTIrxd.unmarshal, connection desync). Row data now omitted when no
   outputs exist; regression-tested both directions.
4. ojdbc11's close performs a session-state call (`0x60`, the 23.x driver's
   opaque-token continuity handshake — present in the real-Oracle capture,
   where the server answers with a blob the client echoes on later calls).
   The piggyback strip did not know the function, fell back to opaque, and
   the dispatch silently dropped the packet — the driver waits for a
   response forever. Silent-drop is a hang-class bug regardless of
   semantics: the function is now recognized and answered with the honest
   unsupported error, which the driver tolerates gracefully (HbSeqProbe
   completes, output byte-identical to real Oracle). Full implementation of
   the continuity handshake is deferred as non-load-bearing for every
   observed flow — recorded here as a known divergence.

DRIVER-VERIFIED with real ojdbc11 23.5.0.24.07: MetaProbe 12/12 green,
HbSeqProbe COMPLETE with zero hangs (oracle-parity output), NoopBlockProbe
green. ojdbc8 regressions: MetaProbe 12/12, RcProbe COMPLETE, HbSeqProbe
COMPLETE — unchanged. tnswire 91/91, trixdb-sql 505/505, clippy clean both
repos.

### Driver matrix — ODP.NET managed 23.5.1 (18/19, one ledgered engine gap)
The managed ADO.NET driver (pure-managed thin TTC) exposed a **latent wire
bug in tnswire itself**, invisible to every prior verification:

- `read_bytes_with_length_1b_chunks` — a parser variant dating to the
  original pgSaci reverse-engineering — assumed ODP.NET long-form CLR values
  use single-byte chunk length prefixes. Byte-exact capture evidence
  (282-byte and 405-byte `AUTH_CONNECT_STRING` values) proves the encoding
  is the STANDARD `[0xFE][ub4 len][bytes][ub4 0]` form — identical to every
  other thin driver. The bogus variant was never exercised in DbSaci CI
  because short probe paths keep the connect string under the 252-byte
  long-form threshold; the deep trixdb probe path crossed it, the parser
  desynchronized (`invalid length indicator 18`), and the server dropped
  the connection mid-auth — client-visible as `ORA-12537` inside
  `TTCAuthenticate.ReceiveOAuthResponse`. The 1b-chunk reader is deleted;
  both phase-two parsers now share the standard framing. Regression test
  with a synthetic 405-byte connect string in `tnswire/tests/frame_repro.rs`.
- Observability note: the connection handler error was invisible because
  tnswire reports through `tracing` and neither serve example installs a
  subscriber — the mock server now does (`RUST_LOG`).

Probe restructured with failure-isolated sections (one engine gap cannot
mask the inventory) and a real-table 2500-row fetch loop replacing the
CONNECT BY-dependent row generation. DRIVER-VERIFIED against trixdb:
18/19 green — connect/auth, select, named+positional binds, DML, txn
visibility, rollback, 2500-row multi-round fetch, NUMBER(10,2) precision/
scale metadata, BINARY_DOUBLE, TIMESTAMP type naming, multi-cursor
interleave, ArrayBindCount batch DML. The same probe is 20/20 against real
Oracle 23.4; the only divergence:

- **CONNECT BY** — hierarchical queries are unimplemented in the engine
  (parsed by sqlparser, rejected by the planner). Ledgered as engine gap
  G-CONNECTBY; the probe section `connect_by` flips green when it lands.

Engine addition forced by the sweep: `TO_CHAR` no-format numeric conversion
(canonical decimal text, trailing zeros stripped, NULL-format yields NULL,
format models and datetime inputs honestly rejected) — 6 tests in
`trixdb-sql/tests/to_char.rs`.

Verification: ojdbc8 MetaProbe COMPLETE, ojdbc11 MetaProbe COMPLETE,
RcProbe COMPLETE, HbSeqProbe(ojdbc11) COMPLETE — all unchanged. tnswire
tests green, trixdb-sql tests green, clippy clean both repos, DbSaci
cargo check clean (no API break).

### Exact next actions
1. P6: full application acceptance.
2. G-CONNECTBY: hierarchical queries (CONNECT BY / START WITH / PRIOR) —
   engine feature, blocks the `connect_by` probe section and real
   applications using the idiom.

## G-CONNECTBY — hierarchical queries implemented (2026-12-14)

The last ledgered engine-feature gap closed: Oracle hierarchical queries —
CONNECT BY / START WITH / PRIOR / LEVEL / NOCYCLE — implemented natively
in the engine (binder PRIOR machinery, planner integration, blocking
ConnectByExec operator). No interception, no special cases: the operator is
fully generic over its input row stream, so joins + CONNECT BY and DUAL row
generation fall out of the same mechanism.

### Oracle XE 11.2 semantic evidence (sqlplus, exact reference behaviors)
- `SELECT LEVEL FROM DUAL CONNECT BY LEVEL <= 3` yields 1,2,3 with NO loop
  error despite the DUAL row trivially being its own descendant — loop
  detection is NOT pure row identity.
- Same shape with any PRIOR reference (`PRIOR 1 = 1`, even constant) errors
  ORA-01436 immediately — **loop detection activates only when the connect
  condition references PRIOR**. Implemented exactly so.
- LEVEL inside the condition is the child candidate's prospective level:
  `LEVEL <= 1` yields only the root; `LEVEL < 1` still yields the root
  (roots are never condition-gated).
- Two-node cycle without NOCYCLE: ORA-01436; with NOCYCLE: rows emit once,
  the loop-closing edge is cut (the row is not re-emitted).
- Self-loop NOCYCLE emits just the root.
- `PRIOR LEVEL` rejected by Oracle (ORA-00976 pseudocolumn not allowed) —
  ledgered minor gap: trixdb currently binds it.

### Implementation shape
- `BoundExpr` unchanged: PRIOR subtrees bind against the parent scope and
  shift column indices into the parent half of a concatenated evaluation
  row `[child cols, child LEVEL, parent cols, parent LEVEL]` — evaluation
  is ordinary single-row eval, zero hot-path cost outside hierarchies.
- LEVEL is a hidden appended column: `SELECT *` excludes it (Oracle
  pseudocolumn behavior), explicit reference resolves. Sits ahead of the
  trailing ROWNUM slot, mirroring physical row layout by construction.
- Depth-first pre-order emission, siblings in scan order, per-root ancestor
  paths (a row appearing in two independent traversals is not a loop).
- WHERE applies post-hierarchy (filters output, never trims traversal) —
  forced off the scan-ownership path.
- Blocking operator, budget-charged materialization, cancellation-polled.

### Verification
- 7 engine tests (`trixdb-sql/tests/connect_by.rs`): pre-order+levels,
  DUAL row generator, WHERE-post-hierarchy, START WITH root selection,
  cycle error, NOCYCLE edge cutting, multi-root independence.
- **Driver-verified: ODP.NET probe 20/20 against trixdb** — including
  `connect_by` section (`SELECT LEVEL FROM DUAL CONNECT BY LEVEL <= 2500
  ORDER BY LEVEL`, count+last exact) — full parity with the same probe
  against real Oracle 23.4 (also 20/20). Gap inventory of the probe is
  now empty.
- Workspace 108 test files green, zero failures; clippy clean.

### Remaining honest gaps (documented, error not silently wrong)
- PRIOR in the SELECT list (parent-value projection) — unsupported error.
- CONNECT_BY_ROOT, SYS_CONNECT_BY_PATH, CONNECT_BY_ISLEAF/ISCYCLE
  pseudocolumns — unresolvable, honest errors.
- ORDER SIBLINGS BY — not implemented.
- `PRIOR LEVEL` binds (Oracle rejects with ORA-00976).
- Child-finding is O(base rows) per parent — correct-first; indexing the
  join key is a ledgered optimization for deep hierarchies.

## P6 — real-application acceptance: abstraction.mdc 32/32 (2026-12-14)

The goal-level acceptance target: the Eletra `abstraction.mdc` Spring
Boot integration suite (32 tests, 4 classes — CemigBillingToRelayOp,
DailyBilling, Equipments, Swagger) — the tests the real application runs
in CI against testcontainers-oracle-xe — executed against **real Oracle
XE 11.2** for the baseline and against **trixdb's TNS listener** for the
compatibility measurement, identical suite both sides.

### Harness (test-side, no application changes)
- testcontainers 1.16.2 cannot negotiate Docker API ≥ 1.44 on this host
  (docker 29.x, npipe plumbing broken two independent ways); the harness
  was redirected instead of repaired: `ApplicationTests` gained an
  overridable-coordinate `OracleTestConfiguration` building the
  HikariDataSource from `ABSTRACTION_TEST_DB_URL/HOST/PORT/SID/USER/PASS`
  env vars — the same shim serves both the real-Oracle baseline and the
  trixdb measurement. testcontainers bumped to 1.21.3 in the pom as
  inert hygiene (the container path is no longer exercised).
- Baseline: `gvenzl/oracle-xe:11` at 127.0.0.1:11523, SID XE —
  **32/32 green** (P6.1 established).
- Measurement: trixdb serve example, memory backing, 127.0.0.1:15299.
- Environmental hazard documented: stale tnsdump capture proxies from
  prior sessions linger as python.exe processes bound to localhost ports
  and silently hijack docker-forwarded Oracle ports — always check for
  orphaned proxies before trusting port behavior.

### First contact → iterated failure triage
First run: 19/32. Every failure root-caused to an engine or wire gap,
fixed in the engine (never in the application), re-verified:

1. **DDL surface**: `NOT NULL ENABLE` — Oracle constraint-state suffixes
   were already implemented (`3fe207a`) but the measurement binary was
   stale; with the current binary **all 299 fixture statements** (11
   CREATE TABLE + every @Sql fixture INSERT/DELETE) execute clean.
2. **`column not found: AEQUIPMETE0_.ASSETNO`** (7 tests): SELECT DISTINCT
   with ORDER BY — the ordering scope excluded input columns under
   DISTINCT entirely, so even select-list expressions failed resolution.
   Oracle's rule implemented: ORDER BY terms are bound against the input
   scope and matched structurally against the projection; a match at
   position i sorts on output column i (ORA-01791-honest failure for
   non-selected terms). Regression: `distinct_order_by.rs` 6/6 including
   the exact Hibernate pagination shape.
3. **`oracle.sql.TIMESTAMP cannot be cast to java.sql.Timestamp`** (3
   tests): the engine had a single temporal type and ojdbc received type
   180 describes for what the application declares as DATE — real Oracle
   describes DATE as type 12, which ojdbc materializes as
   java.sql.Timestamp. The engine gained a real `DataType::Date`:
   whole-second coercion on insert (fractional microseconds truncated,
   Oracle semantics), TO_DATE typed DATE, dictionary and codec coverage,
   wire describe type 12 unconditionally. 21 touch points across
   values/keyutil/rowstore/planner/sysrel/catalog_codec.
4. **Empty query results** (3 tests): `TRUNC` did not exist — implemented
   with Oracle semantics (datetime units YYYY/MM/DD/HH24/MI, day-midnight
   default, numeric form with signed digit count, honest unsupported for
   quarter/week units) typed DATE. `GROUP BY TRUNC(tv)` — grouping by a
   non-projected scalar expression — already worked generically.
   Regression: `trunc_date_type.rs` 7/7.

### Result
**32/32 green against trixdb** — identical count to the real-Oracle
baseline. The application boots, Hibernate validates its schema against
the dictionary, fixtures load, and every controller query — pagination
idioms, DISTINCT+ORDER BY, TO_DATE range predicates, GROUP BY TRUNC
aggregation — returns correct data over the real ojdbc8 wire.

Verification at commit: trixdb-sql 524/524 (incl. distinct_order_by 6/6,
trunc_date_type 7/7), clippy workspace clean, wire/driver battery
unchanged (DATE describe matches real Oracle exactly — it is the
correction, not a regression).

### Remaining ledgered gaps (unchanged)
- G-CONNECTBY: hierarchical queries — engine feature.
- ojdbc11 session-continuity handshake (0x60) answered honest-unsupported
  — tolerated by the driver, non-load-bearing in every observed flow.

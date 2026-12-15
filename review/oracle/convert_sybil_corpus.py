#!/usr/bin/env python3
"""Convert the read-only sybil/DbSaci SQL corpus into TrixDB corpus data files.

Text/data transformation only: no Rust compilation and no SQL execution.
"""
from __future__ import annotations

import json
import re
import shutil
from datetime import datetime, timezone
from pathlib import Path

SRC = Path(r"C:\Users\Levyks\dev\libs\sybil\tests\corpus")
TRIXDB = Path(r"C:\Users\Levyks\dev\libs\trixdb")
DST = TRIXDB / "crates" / "trixdb-sql" / "tests" / "corpus"

# The analysis' exclusion table counts error_codes::invalid_regular_expression
# among 45 excluded-as-authored cases, but the same section says it can be
# corrected rather than deleted, and the conversion task explicitly requires
# the ORA-12725 correction. It is retained as a corrected case and accounted
# for transparently as 45 nonportable-as-authored / 44 omitted cases.
EXCLUSIONS: dict[tuple[str, str], str] = {
    ("ansi_aggregates", "group_by_expression"): "Projects a boolean predicate; invalid for the pre-23ai Oracle target and boolean-typed rather than numeric in 23ai (analysis §6).",
    ("ansi_aggregates", "string_agg_ordered"): "STRING_AGG is PostgreSQL spelling; live XE 11.2 probe raised ORA-00904. The analysis permits a LISTAGG rewrite, but excluded cases were not re-authored (analysis §6/§10).",
    ("ansi_select", "boolean_comparison_scalar"): "PostgreSQL boolean-in-select-list behavior; pre-23ai Oracle raises ORA-00923 (analysis §6/§10).",
    ("binds", "placeholder_inside_string_literal_is_not_a_bind"): "Bind-count/framing probe as authored; driver behavior is client-specific rather than embedded SQL semantics (analysis §6/§10).",
    ("binds", "surplus_bind_values_are_ignored"): "Surplus bind acceptance contradicts normal Oracle/driver count checking; should eventually be inverted into a mismatch error test rather than ported as a positive golden (analysis §6).",
    ("data_dictionary", "all_tables_has_owner"): "Expects owner PUBLIC, a PostgreSQL facade artifact; real Oracle owner is schema/user-dependent (analysis §6).",
    ("data_dictionary", "all_mview_logs_is_queryable_and_empty"): "Asserts a dictionary stub is empty; real Oracle dictionary contents are privilege/database dependent and not reliably empty (analysis §6/§10).",
    ("data_dictionary", "all_mview_comments_is_queryable_and_empty"): "Asserts a dictionary stub is empty; real Oracle dictionary contents are privilege/database dependent and not reliably empty (analysis §6/§10).",
    ("data_dictionary", "all_object_tables_is_queryable_and_empty"): "Asserts a dictionary stub is empty; real Oracle dictionary contents are privilege/database dependent and not reliably empty (analysis §6/§10).",
    ("data_dictionary", "all_ind_expressions_is_queryable_and_empty"): "Asserts a dictionary stub is empty; real Oracle dictionary contents are privilege/database dependent and not reliably empty (analysis §6/§10).",
    ("data_dictionary", "ide_introspection_stub_views_all_resolve_empty"): "Aggregate zero-row facade expectation across many dictionary views is not real-Oracle-stable (analysis §6/§10).",
    ("data_dictionary", "product_component_version_has_a_row"): "Exact product/version rows vary by Oracle version/edition; live XE 11.2 had multiple rows with mixed statuses (analysis §6/§10).",
    ("dml", "insert_multi_row_values"): "Multi-row INSERT VALUES is 23ai-only in Oracle and outside the 11g/19c semantic target (analysis §6/§7).",
    ("dml", "update_with_returning_clause"): "Encodes an oracle-rs/proxy RETURNING result shape rather than server-neutral behavior (analysis §6).",
    ("dml", "insert_with_returning_clause"): "Encodes an oracle-rs/proxy RETURNING result shape rather than server-neutral behavior (analysis §6).",
    ("error_codes", "statement_timeout_is_user_cancel"): "Uses PostgreSQL-only pg_sleep; timeout behavior is not portable Oracle SQL (analysis §6).",
    ("error_codes", "error_message_has_no_sqlstate_prefix"): "Asserts absence of PostgreSQL SQLSTATE text, a proxy formatting concern rather than Oracle SQL semantics (analysis §6).",
    ("oracle_ddl", "global_temporary_table_redeclare_is_idempotent"): "Re-issuing the same CREATE TABLE is DbSaci compatibility policy, not native Oracle idempotence (analysis §6).",
    ("oracle_dialect", "large_result_set_streams_back"): "Scale/streaming probe using PostgreSQL generate_series rather than Oracle SQL semantics (analysis §6).",
    ("oracle_dialect", "session_survives_a_statement_error"): "False premise: live XE 11.2 accepts SELECT COUNT(*) ... ORDER BY id, so the expected Oracle error does not occur (analysis §6/§10).",
    ("schemas", "public_is_the_search_path_fallback_unqualified"): "PostgreSQL public-schema/search-path fallback does not exist in Oracle (analysis §6/§10).",
    ("schemas", "public_reachable_when_explicitly_qualified"): "Oracle PUBLIC is a role/pseudo-user, not a normal schema containing user tables; public.dual itself raises ORA-00903 on XE 11.2 (analysis §6/§10).",
    ("time_zones", "sys_context_sessiontimezone"): "SYS_CONTEXT('USERENV','SESSIONTIMEZONE') is invalid on XE 11.2 (ORA-02003); use the SESSIONTIMEZONE function instead (analysis §6/§10).",
    ("time_zones", "raw_timestamptz_carries_session_offset_region"): "Raw oracle-rs wire-encoding probe, not embedded Oracle SQL semantics (analysis §6).",
    ("time_zones", "raw_timestamptz_carries_session_offset_fixed"): "Raw oracle-rs wire-encoding probe, not embedded Oracle SQL semantics (analysis §6).",
    ("types", "big_integer"): "BIGINT is not an Oracle datatype; live XE 11.2 probe raised ORA-00902 (analysis §6/§10).",
    ("types", "text"): "TEXT is not an Oracle datatype; live XE 11.2 probe raised ORA-00902 (analysis §6/§10).",
    ("types", "empty_string_reads_back_as_null"): "PostgreSQL TEXT typed variant; Oracle-valid empty-string semantics are already covered in null_semantics (analysis §6).",
    ("types", "null_text"): "PostgreSQL TEXT typed variant; re-authoring would need VARCHAR2/CLOB rather than the authored type (analysis §6).",
    ("types", "bytea_type"): "PostgreSQL BYTEA/decode(...,'hex') backend behavior, not Oracle SQL (analysis §6).",
    ("types", "boolean_result_maps_to_number_one_zero"): "Boolean projection is PostgreSQL/23ai behavior, invalid pre-23ai and not numeric in Oracle 23ai (analysis §6/§10).",
    ("unimplemented", "sys_refcursor_is_ora_3001"): "Asserts DbSaci failure for SYS_REFCURSOR even though real Oracle supports the feature; not an Oracle golden (analysis §6).",
    ("unimplemented", "pipelined_function_is_ora_3001"): "Asserts DbSaci failure for pipelined functions even though real Oracle supports the feature; not an Oracle golden (analysis §6).",
}
for _case in [
    "fifty_rows", "five_hundred_rows", "two_thousand_rows", "ten_thousand_rows",
    "twenty_thousand_rows", "wide_rows_many_columns", "large_result_via_fetch_loop",
    "large_result_first_and_last_correct", "streamed_rows_keep_order",
    "result_larger_than_one_packet", "one_million_row_stream",
]:
    EXCLUSIONS[("result_streaming", _case)] = "Entire file is oracle-rs/DbSaci streaming/prefetch/scale testing with PostgreSQL generate_series, not semantic Oracle SQL (analysis §6)."

NONPORTABLE_AS_AUTHORED_BUT_CORRECTED = {
    ("error_codes", "invalid_regular_expression"): "Listed in the analysis' 45 excluded-as-authored rows, but the same analysis says it can be corrected and live XE 11.2 evidence gives ORA-12725; retained as a corrected case because the conversion task explicitly requires that correction."
}

VERSION_NOTES: dict[tuple[str, str], str] = {
    ("ansi_joins", "lateral_join"): "requires Oracle 12c+; live XE 11.2 probe raises ORA-00933, retained for the 19c target",
    ("oracle_ddl", "default_on_null"): "requires Oracle 12c+; not available on XE 11.2",
    ("oracle_dialect", "fetch_first_rows_only"): "requires Oracle 12c+; live XE 11.2 probe raises ORA-00933",
    ("oracle_strings", "listagg_distinct"): "LISTAGG(DISTINCT ...) is a later 19c-era/version-sensitive feature and is absent on XE 11.2; exact minimum release needs reference confirmation",
    ("pagination", "fetch_first_rows_only"): "requires Oracle 12c+; live XE 11.2 probe raises ORA-00933",
    ("pagination", "offset_fetch"): "requires Oracle 12c+; live XE 11.2 probe raises ORA-00933",
    ("pagination", "fetch_first_with_ties"): "requires Oracle 12c+; live XE 11.2 probe raises ORA-00933",
    ("sequences", "identity_column_autofills"): "identity columns require Oracle 12c+; not available on XE 11.2",
    ("sequences", "identity_by_default"): "identity columns require Oracle 12c+; not available on XE 11.2",
    ("translator_review", "desc_nulls_first_with_fetch"): "requires Oracle 12c+; live XE 11.2 probe raises ORA-00933",
}

UNCERTAINTIES: dict[tuple[str, str], list[str]] = {
    ("error_codes", "statement_timeout_recovers_session"): ["Weak/order-dependent assertion after the PostgreSQL-only timeout case was excluded; ported as authored because the analysis does not prescribe a correction."],
    ("oracle_ddl", "materialized_view_build_and_refresh"): ["DBMS_MVIEW.REFRESH rewrite is canonical Oracle syntax per analysis §5/§6 but was not itself live-probed in the analysis; privileges/edition behavior may matter."],
    ("pseudocolumns_session", "alter_session_current_schema_changes_userenv"): ["The analysis requires replacing pg_catalog but does not name a replacement schema; SYS was chosen because it exists in Oracle databases. Confirm this replacement during review."],
    ("schemas", "another_schema_is_visible_in_all_tables"): ["Depends on the converted corpus_hr user/grant fixture and privilege model; exact visibility should be checked when the runner role model is implemented."],
    ("schemas", "cross_schema_qualified_read"): ["Depends on the converted corpus_hr user/grant fixture and privilege model; exact visibility should be checked when the runner role model is implemented."],
    ("time_zones", "timestamptz_rendered_in_session_zone"): ["Fixture was converted to TIMESTAMP WITH LOCAL TIME ZONE following analysis §5 because the original assertions are PostgreSQL-normalized timestamptz behavior; exact rendering was not live-verified."],
    ("time_zones", "timestamptz_binary_value_follows_session_zone"): ["Fixture was converted to TIMESTAMP WITH LOCAL TIME ZONE following analysis §5 because the original assertions are PostgreSQL-normalized timestamptz behavior; exact rendering was not live-verified."],
    ("time_zones", "timestamptz_offset_zone"): ["Fixture was converted to TIMESTAMP WITH LOCAL TIME ZONE following analysis §5 because the original assertions are PostgreSQL-normalized timestamptz behavior; exact rendering was not live-verified."],
    ("types", "timestamp_native_fractional_seconds"): ["Wire-rendering-derived golden; analysis recommends canonical typed comparison but gives no exact re-authored rendering. Ported as authored."],
    ("types", "timestamp_native_millis"): ["Wire-rendering-derived golden; analysis recommends canonical typed comparison but gives no exact re-authored rendering. Ported as authored."],
    ("types", "timestamptz_native_subsecond_survives"): ["TSTZ wire-encoding probe in origin; analysis says to re-author as typed TSTZ but gives no exact replacement expectation. Ported as authored and needs review."],
    ("types", "timestamptz_keeps_offset"): ["TSTZ semantics depend on typed value representation and rendering; analysis confirms Oracle zone preservation conceptually but gives no canonical typed golden shape."],
    ("types", "timestamptz_value_not_shifted_to_utc"): ["The authored cast-to-plain-TIMESTAMP assertion is a proxy/wire-shaped distinction; analysis does not provide an exact replacement. Ported as authored and needs review."],
}

SMOKE_NOTE = "-- ok smoke-only assertion; does not validate row shape or values"


def split_sql_literals(sql: str) -> list[tuple[str, bool]]:
    """Split into (segment, is_single_quoted_literal), preserving text."""
    out: list[tuple[str, bool]] = []
    buf: list[str] = []
    lit = False
    i = 0
    while i < len(sql):
        ch = sql[i]
        if ch == "'":
            if lit and i + 1 < len(sql) and sql[i + 1] == "'":
                buf.append("''")
                i += 2
                continue
            out.append(("".join(buf), lit))
            buf = [ch]
            lit = not lit
            i += 1
            continue
        buf.append(ch)
        i += 1
    out.append(("".join(buf), lit))
    merged: list[tuple[str, bool]] = []
    for seg, is_lit in out:
        if not seg:
            continue
        if merged and merged[-1][1] == is_lit:
            merged[-1] = (merged[-1][0] + seg, is_lit)
        else:
            merged.append((seg, is_lit))
    return merged


def replace_outside_literals(sql: str, pattern: str, repl: str, flags: int = re.IGNORECASE) -> str:
    rx = re.compile(pattern, flags)
    return "".join(seg if is_lit else rx.sub(repl, seg) for seg, is_lit in split_sql_literals(sql))


def split_top_level_commas(text: str) -> list[str]:
    parts: list[str] = []
    start = 0
    depth = 0
    in_quote = False
    i = 0
    while i < len(text):
        ch = text[i]
        if ch == "'":
            if in_quote and i + 1 < len(text) and text[i + 1] == "'":
                i += 2
                continue
            in_quote = not in_quote
        elif not in_quote:
            if ch == "(":
                depth += 1
            elif ch == ")":
                depth -= 1
            elif ch == "," and depth == 0:
                parts.append(text[start:i].strip())
                start = i + 1
        i += 1
    parts.append(text[start:].strip())
    return [p for p in parts if p]


def split_multirow_insert(sql: str) -> list[str] | None:
    """Split simple INSERT INTO ... VALUES (...), (...) into single-row inserts."""
    m = re.match(r"(?is)^(INSERT\s+INTO\s+.+?\s+VALUES\s*)(.+)$", sql.strip())
    if not m:
        return None
    prefix, values = m.group(1), m.group(2).strip().rstrip(";")
    if not values.startswith("("):
        return None
    tuples = split_top_level_commas(values)
    if len(tuples) <= 1 or not all(t.startswith("(") for t in tuples):
        return None
    return [prefix + t for t in tuples]


def common_oracle_scaffolding(sql: str) -> str:
    """Mechanical PostgreSQL-to-Oracle scaffolding cleanup from analysis §5."""
    s = sql.strip()
    s = re.sub(r"\bCREATE\s+TABLE\s+IF\s+NOT\s+EXISTS\b", "CREATE TABLE", s, flags=re.IGNORECASE)
    s = re.sub(r"\bCREATE\s+INDEX\s+IF\s+NOT\s+EXISTS\b", "CREATE INDEX", s, flags=re.IGNORECASE)
    s = re.sub(r"\bCREATE\s+SEQUENCE\s+IF\s+NOT\s+EXISTS\b", "CREATE SEQUENCE", s, flags=re.IGNORECASE)
    s = re.sub(r"\bDROP\s+TABLE\s+IF\s+EXISTS\b", "DROP TABLE", s, flags=re.IGNORECASE)
    s = re.sub(r"\bDROP\s+VIEW\s+IF\s+EXISTS\b", "DROP VIEW", s, flags=re.IGNORECASE)
    s = re.sub(r"\bDROP\s+SEQUENCE\s+IF\s+EXISTS\b", "DROP SEQUENCE", s, flags=re.IGNORECASE)
    s = re.sub(r"\bDROP\s+TRIGGER\s+IF\s+EXISTS\s+([^\s]+)\s+ON\s+[^\s]+", r"DROP TRIGGER \1", s, flags=re.IGNORECASE)
    s = replace_outside_literals(s, r"\bTEXT\b", "VARCHAR2(255)")
    s = replace_outside_literals(s, r"\bINTEGER\b", "NUMBER")
    s = replace_outside_literals(s, r"\bINT\b", "NUMBER")
    s = replace_outside_literals(s, r"\bNUMERIC\s*\(", "NUMBER(")
    s = replace_outside_literals(s, r"\bNUMERIC\b", "NUMBER")
    s = replace_outside_literals(s, r"\bVARCHAR\s*\(", "VARCHAR2(")
    return s


def convert_fixture_sql(sql: str, group: str) -> tuple[list[str], list[str]]:
    """Convert one source fixture directive to zero or more Oracle fixture statements."""
    notes: list[str] = []
    original = sql.strip()

    if group == "schemas" and re.match(r"CREATE\s+SCHEMA\s+IF\s+NOT\s+EXISTS\s+corpus_hr", original, re.I):
        return [
            "CREATE USER corpus_hr IDENTIFIED BY corpus_hr",
            "GRANT CREATE SESSION, CREATE TABLE, UNLIMITED TABLESPACE TO corpus_hr",
        ], ["PostgreSQL CREATE SCHEMA converted to an Oracle user plus privileges; Oracle schemas are users (analysis §5/§8)."]

    if group == "schemas" and "public.corpus_shared_ref" in original:
        return [], ["PostgreSQL public-schema fixture omitted because both dependent cases are excluded; Oracle PUBLIC is not a user schema (analysis §5/§6)."]

    if group == "pagination" and "generate_series" in original:
        return ["CREATE TABLE nums AS SELECT LEVEL AS n, 'row ' || LEVEL AS label FROM dual CONNECT BY LEVEL <= 50"], ["PostgreSQL generate_series fixture converted to Oracle CONNECT BY LEVEL row generation (analysis §5)."]

    s = original
    if group == "time_zones":
        # Rewrite the literal before the type name: TIMESTAMPTZ is both a
        # PostgreSQL type keyword in the DDL and part of the literal prefix in
        # the INSERT.  Oracle zone-bearing timestamp literals use TIMESTAMP
        # with an explicit offset; the column itself is TSLTZ because the
        # source assertions normalize the instant into the session zone.
        s = s.replace("TIMESTAMPTZ '2026-06-15 12:00:00+00'", "TIMESTAMP '2026-06-15 12:00:00 +00:00'")
        s = re.sub(r"\btimestamptz\b", "TIMESTAMP WITH LOCAL TIME ZONE", s, flags=re.IGNORECASE)
        if s != original:
            notes.append("PostgreSQL timestamptz scaffold converted to TIMESTAMP WITH LOCAL TIME ZONE and an Oracle timestamp literal; TSLTZ matches the source assertions' normalize-to-session-zone behavior (analysis §5).")

    if group == "hr_schema" and s.upper().startswith("INSERT INTO HR_EMPLOYEES"):
        s2 = re.sub(r"'(\d{4}-\d{2}-\d{2})'", r"DATE '\1'", s)
        if s2 != s:
            notes.append("Bare ISO date strings in HR fixture converted to DATE literals to avoid NLS-dependent ORA-01861 failures (analysis §5).")
        s = s2

    s2 = common_oracle_scaffolding(s)
    if s2 != s:
        notes.append("PostgreSQL fixture DDL mechanically converted to Oracle dialect: IF NOT EXISTS removed and TEXT/INT/NUMERIC/VARCHAR mapped to NUMBER/VARCHAR2 forms (analysis §5).")
    s = s2

    rows = split_multirow_insert(s)
    if rows:
        notes.append("Multi-row VALUES fixture split into single-row INSERT statements for pre-23ai Oracle compatibility (analysis §5/§7).")
        result = rows
    else:
        result = [s]

    if group == "schemas" and original.upper().startswith("INSERT INTO CORPUS_HR.REGIONS"):
        result.append("GRANT SELECT ON corpus_hr.regions TO corpus")
        notes.append("Added SELECT grant so the low-privilege corpus user can exercise the cross-schema cases (analysis §8).")
    return result, notes


def transform_directive_sql(sql: str, group: str, case: str) -> tuple[list[str], list[str]]:
    """Convert SQL carried by setup/teardown/verify/concurrent directives."""
    notes: list[str] = []
    s = sql.strip()

    if (group, case) == ("multi_table_insert", "insert_first_conditional") and "generate_series" in s:
        s = s.replace(
            "SELECT g AS id, 'r' AS v FROM generate_series(1,4) g",
            "SELECT LEVEL AS id, 'r' AS v FROM dual CONNECT BY LEVEL <= 4",
        )
        notes.append("generate_series setup converted to Oracle CONNECT BY LEVEL row generation without changing INSERT FIRST semantics (analysis §4.19/§5).")

    if (group, case) == ("oracle_ddl", "materialized_view_build_and_refresh") and re.match(r"REFRESH\s+MATERIALIZED\s+VIEW\s+ddl_mv", s, re.I):
        s = "BEGIN DBMS_MVIEW.REFRESH('DDL_MV'); END"
        notes.append("PostgreSQL REFRESH MATERIALIZED VIEW setup converted to Oracle DBMS_MVIEW.REFRESH per analysis §5/§6.")

    if (group, case) == ("oracle_ddl", "synonym_is_a_view_over_target") and s.upper().startswith("DROP VIEW"):
        s = "DROP SYNONYM people_syn"
        notes.append("PostgreSQL facade teardown corrected from DROP VIEW to Oracle DROP SYNONYM (analysis §5.2 teardown normalization).")
    elif (group, case) == ("oracle_ddl", "create_or_replace_synonym") and s.upper().startswith("DROP VIEW"):
        s = "DROP SYNONYM t_syn"
        notes.append("PostgreSQL facade teardown corrected from DROP VIEW to Oracle DROP SYNONYM (analysis §5.2 teardown normalization).")

    s2 = common_oracle_scaffolding(s)
    if s2 != s:
        notes.append("PostgreSQL scaffolding mechanically converted to Oracle dialect in a non-asserted directive (analysis §5).")
    s = s2

    rows = split_multirow_insert(s)
    if rows:
        notes.append("Multi-row VALUES setup split into single-row INSERT statements for pre-23ai Oracle compatibility (analysis §5/§7).")
        return rows, notes
    return [s], notes


def replace_exact(lines: list[str], old: str, new: str) -> list[str]:
    text = "\n".join(lines)
    if old not in text:
        raise ValueError(f"expected text not found for correction: {old!r}")
    return text.replace(old, new, 1).split("\n")


def insert_setup(lines: list[str], setup_sql: str, tolerate: bool = False) -> list[str]:
    directive = "-- setup?: " if tolerate else "-- setup: "
    if directive + setup_sql in lines:
        return lines
    return [directive + setup_sql] + lines


def apply_case_corrections(group: str, case: str, lines: list[str]) -> tuple[list[str], list[dict[str, str]]]:
    """Apply documented case-level corrections; lines excludes `-- case:` but includes `-- end`."""
    notes: list[dict[str, str]] = []

    def add(kind: str, summary: str, evidence: str) -> None:
        notes.append({"kind": kind, "summary": summary, "evidence": evidence})

    key = (group, case)
    if key == ("intervals", "numtoyminterval_months"):
        lines = replace_exact(lines, "-- expect:\n2024-02-29", "-- error: ORA-01839")
        add("expectation", "Changed the Jan-31 plus one-month interval addition from a PostgreSQL-style clamped result to Oracle error ORA-01839.", "Live XE 11.2 probe in analysis §10: DATE '2024-01-31' + NUMTOYMINTERVAL(1,'MONTH') raises ORA-01839 rather than producing 2024-02-29.")

    elif key == ("oracle_nvl_decode", "nanvl_replaces_nan"):
        lines = replace_exact(lines, "SELECT NANVL(CAST('NaN' AS DOUBLE PRECISION), 1) FROM DUAL", "SELECT NANVL(CAST('NaN' AS BINARY_DOUBLE), 1) FROM DUAL")
        add("sql", "Changed the NaN cast from DOUBLE PRECISION to BINARY_DOUBLE.", "Live XE 11.2 probe in analysis §10: DOUBLE PRECISION spelling raises ORA-01722; CAST('NaN' AS BINARY_DOUBLE) works and NANVL returns 1.")

    elif key == ("error_codes", "invalid_regular_expression"):
        lines = replace_exact(lines, "-- error: ORA-12726", "-- error: ORA-12725")
        add("expectation", "Corrected invalid-regex error token from ORA-12726 to ORA-12725.", "Live XE 11.2 probe in analysis §10: REGEXP_SUBSTR('abc','(') raises ORA-12725.")

    elif key == ("oracle_ddl", "varchar2_length_enforced"):
        lines = replace_exact(lines, "-- error: too long", "-- error: ORA-12899")
        add("expectation", "Corrected overlong VARCHAR2 insert error token to ORA-12899.", "Live XE 11.2 probe in analysis §10: overlong VARCHAR2(3) insert raises ORA-12899 'value too large'.")

    elif key == ("oracle_ddl", "unique_function_based_index"):
        lines = replace_exact(lines, "-- error: duplicate", "-- error: ORA-00001")
        add("expectation", "Corrected duplicate function-based-index insert error token to ORA-00001.", "Live XE 11.2 probe in analysis §10: duplicate LOWER(email) insert raises ORA-00001 'unique constraint ... violated'.")

    elif key == ("oracle_ddl", "drop_synonym"):
        lines = replace_exact(lines, "SELECT COUNT(*) FROM user_tables WHERE table_name = 'GONE_SYN'", "SELECT COUNT(*) FROM user_synonyms WHERE synonym_name = 'GONE_SYN'")
        add("sql", "Strengthened drop-synonym assertion to inspect USER_SYNONYMS rather than USER_TABLES.", "Analysis §6 weak-assertion guidance: synonyms never appear in USER_TABLES, so the original query passes even if DROP SYNONYM failed.")

    elif key == ("pseudocolumns_session", "alter_session_current_schema_changes_userenv"):
        lines = replace_exact(lines, "-- setup: ALTER SESSION SET CURRENT_SCHEMA = pg_catalog", "-- setup: ALTER SESSION SET CURRENT_SCHEMA = SYS")
        lines = replace_exact(lines, "PG_CATALOG", "SYS")
        lines = ["# port-note: source used PostgreSQL-only pg_catalog; ported as SYS because Oracle schemas are users. Confirm this replacement during review." if line.startswith("# known-gap (mariadb):") and "pg_catalog" in line else line for line in lines]
        add("sql+expectation", "Replaced PostgreSQL-only pg_catalog current-schema target with SYS.", "Analysis §4.33/§6 requires replacing pg_catalog with an Oracle schema. Exact replacement was not live-probed; uncertainty recorded.")

    elif key == ("schemas", "get_ddl_resolves_in_the_user_schema"):
        lines = replace_exact(lines, "LIKE '%CORPUS.DDL_PROBE%'", "LIKE '%\"CORPUS\".\"DDL_PROBE\"%'")
        add("sql", "Corrected DBMS_METADATA.GET_DDL substring assertion to allow Oracle's quoted owner/object names.", "Live XE 11.2 probe in analysis §10: DBMS_METADATA emits CREATE TABLE \"OWNER\".\"TABLE\"; the unquoted substring assertion returns miss.")

    elif key == ("oracle_dialect", "recovers_after_prior_error"):
        lines = insert_setup(lines, "SELECT * FROM missing_table_for_recovery_probe", tolerate=True)
        add("sql", "Added a tolerate-failure setup statement with a genuinely missing table so recovery is tested independently of case order.", "Analysis §6 weak-assertion guidance: the original case only tested recovery if a prior case ran and errored; the prior error premise was false on XE 11.2.")

    elif key == ("types", "date_type"):
        lines = insert_setup(lines, "ALTER SESSION SET NLS_DATE_FORMAT = 'YYYY-MM-DD'")
        add("setup", "Pinned NLS_DATE_FORMAT for the string-to-DATE cast.", "Live XE 11.2 probe in analysis §10 showed the unpinned ISO cast raises ORA-01861; analysis §4.44/§8 prescribes literals or compatible NLS pinning. SQL body and golden left unchanged.")

    elif key == ("types", "timestamp_type"):
        lines = insert_setup(lines, "ALTER SESSION SET NLS_TIMESTAMP_FORMAT = 'YYYY-MM-DD HH24:MI:SS'")
        add("setup", "Pinned NLS_TIMESTAMP_FORMAT for the string-to-TIMESTAMP cast.", "Live XE 11.2 probe in analysis §10 showed the unpinned ISO cast raises ORA-01843; analysis §4.44/§8 prescribes literals or compatible NLS pinning. SQL body and golden left unchanged.")

    elif key == ("oracle_conversion", "cast_string_to_date"):
        lines = insert_setup(lines, "ALTER SESSION SET NLS_DATE_FORMAT = 'YYYY-MM-DD'")
        add("setup", "Pinned NLS_DATE_FORMAT for the string-to-DATE cast.", "Analysis §4.22/§8: implicit string-to-date conversion is NLS/session-format sensitive and must pin a compatible format for reproducibility.")

    elif key == ("oracle_conversion", "implicit_string_to_date_comparison"):
        lines = insert_setup(lines, "ALTER SESSION SET NLS_DATE_FORMAT = 'YYYY-MM-DD'")
        add("setup", "Pinned NLS_DATE_FORMAT because implicit string/date comparison is the feature under test.", "Analysis §4.22/§8: implicit conversion cases are reproducible only if the NLS setting is part of the fixture.")

    elif key == ("types", "dbms_lob_getlength"):
        lines = replace_exact(lines, "DBMS_LOB.GETLENGTH(CAST('hello world' AS CLOB))", "DBMS_LOB.GETLENGTH(TO_CLOB('hello world'))")
        add("sql", "Replaced invalid CAST-to-CLOB with canonical TO_CLOB for DBMS_LOB.GETLENGTH.", "Live XE 11.2 probe in analysis §10: CAST('hello world' AS CLOB) raises ORA-22849 and a no-cast CLOB expression works; TO_CLOB is the canonical Oracle conversion. Exact replacement expression was not separately probed.")

    elif key == ("types", "dbms_lob_substr"):
        lines = replace_exact(lines, "DBMS_LOB.SUBSTR(CAST('abcdefgh' AS CLOB), 3, 2)", "DBMS_LOB.SUBSTR(TO_CLOB('abcdefgh'), 3, 2)")
        add("sql", "Replaced invalid CAST-to-CLOB with canonical TO_CLOB for DBMS_LOB.SUBSTR.", "Live XE 11.2 probe in analysis §10: CAST-to-CLOB raises ORA-22849; analysis §4.44/§6 requires canonical Oracle CLOB expressions.")

    elif key == ("types", "dbms_lob_instr"):
        lines = replace_exact(lines, "DBMS_LOB.INSTR(CAST('abcdeabcde' AS CLOB), 'cd', 4)", "DBMS_LOB.INSTR(TO_CLOB('abcdeabcde'), 'cd', 4)")
        add("sql", "Replaced invalid CAST-to-CLOB with canonical TO_CLOB for DBMS_LOB.INSTR.", "Live XE 11.2 probe in analysis §10: CAST-to-CLOB raises ORA-22849; analysis §4.44/§6 requires canonical Oracle CLOB expressions.")

    return lines, notes


def expectation_count_and_kind(block: list[str]) -> tuple[int, str | None]:
    count = 0
    kinds: list[str] = []
    for line in block:
        s = line.strip()
        kind = None
        if s == "-- expect:":
            kind = "expect"
        elif s.startswith("-- expect-regex:"):
            kind = "expect-regex"
        elif s.startswith("-- rows:"):
            kind = "rows"
        elif s.startswith("-- rowcount:"):
            kind = "rowcount"
        elif s.startswith("-- error:"):
            kind = "error"
        elif s == "-- ok":
            kind = "ok"
        if kind:
            count += 1
            kinds.append(kind)
    return count, kinds[0] if len(kinds) == 1 else None


def convert() -> dict:
    if DST.exists():
        shutil.rmtree(DST)
    DST.mkdir(parents=True, exist_ok=True)

    baseline = """# Shared baseline fixture for the ported sybil corpus.
# Logical user/schema: corpus (Oracle-visible CORPUS). Execute once before all groups.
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
"""
    (DST / "_fixture.sql").write_text(baseline, encoding="utf-8", newline="\n")

    manifest_cases: list[dict] = []
    manifest_files: list[dict] = []
    fixture_conversions: list[dict] = []
    source_total = 0

    for src_path in sorted(SRC.glob("*.sql")):
        group = src_path.stem
        lines = src_path.read_text(encoding="utf-8").splitlines()
        out_lines: list[str] = [
            f"# ported-from: sybil/tests/corpus/{src_path.name}",
            "# port-note: fixture/setup/teardown scaffolding has been mechanically converted from PostgreSQL spelling to Oracle dialect where required.",
        ]
        counts = {"source_cases": 0, "ported": 0, "corrected": 0, "excluded": 0}
        file_fixture_notes: list[dict] = []
        public_note_written = False

        i = 0
        while i < len(lines):
            line = lines[i]
            if line.startswith("-- case:"):
                case = line.split(":", 1)[1].strip()
                block = [line]
                i += 1
                while i < len(lines):
                    block.append(lines[i])
                    if lines[i].strip() == "-- end":
                        i += 1
                        break
                    i += 1
                counts["source_cases"] += 1
                source_total += 1
                key = (group, case)
                entry = {
                    "source_file": src_path.name,
                    "source_group": group,
                    "source_case": case,
                    "source_ref": f"sybil:{group}::{case}",
                    "disposition": None,
                    "ported": False,
                    "destination_file": None,
                    "expectation_kind": None,
                    "tags": [],
                    "corrections": [],
                    "adaptations": [],
                    "version_notes": [],
                    "port_notes": [],
                    "uncertainties": list(UNCERTAINTIES.get(key, [])),
                    "exclusion_reason": None,
                }
                if "-- tag: skip" in block:
                    entry["tags"].append("skip")

                if key in EXCLUSIONS:
                    entry["disposition"] = "excluded"
                    entry["exclusion_reason"] = EXCLUSIONS[key]
                    counts["excluded"] += 1
                    manifest_cases.append(entry)
                    continue

                content = block[1:]
                content, corrections = apply_case_corrections(group, case, content)
                entry["corrections"].extend(corrections)

                transformed: list[str] = []
                for l in content:
                    m = re.match(r"^(-- (?:setup\?|setup|teardown|verify|concurrent):\s*)(.*)$", l)
                    if m:
                        prefix, sql = m.group(1), m.group(2)
                        sqls, adapt_notes = transform_directive_sql(sql, group, case)
                        for note in adapt_notes:
                            entry["adaptations"].append({"directive": prefix.strip(), "summary": note})
                        transformed.extend(prefix + s for s in sqls)
                    else:
                        transformed.append(l)
                content = transformed

                ecount, ekind = expectation_count_and_kind(content)
                if ecount != 1:
                    raise ValueError(f"{group}::{case}: expected exactly one expectation after conversion, got {ecount}")
                entry["expectation_kind"] = ekind
                entry["disposition"] = "corrected" if corrections else "ported"
                entry["ported"] = True
                entry["destination_file"] = src_path.name
                counts["corrected" if corrections else "ported"] += 1

                if key in VERSION_NOTES:
                    entry["version_notes"].append(VERSION_NOTES[key])
                if any(l.startswith("-- concurrent:") for l in content):
                    entry["port_notes"].append("concurrent-needs-second-session")
                if ekind == "ok":
                    entry["port_notes"].append(SMOKE_NOTE)
                if key in NONPORTABLE_AS_AUTHORED_BUT_CORRECTED:
                    entry["port_notes"].append(NONPORTABLE_AS_AUTHORED_BUT_CORRECTED[key])

                out_lines.append("")
                out_lines.append(line)
                out_lines.append(f"# source: sybil:{group}::{case}")
                if key in VERSION_NOTES:
                    out_lines.append(f"# version-note: {VERSION_NOTES[key]}")
                if any(l.startswith("-- concurrent:") for l in content):
                    out_lines.append("# port-note: concurrent-needs-second-session")
                for correction in corrections:
                    out_lines.append(f"# adaptation: {correction['summary']}")
                out_lines.extend(content)
                manifest_cases.append(entry)
                continue

            if line.strip().startswith("# requires-pg:"):
                fixture_conversions.append({"file": src_path.name, "source": line.strip(), "converted": [], "notes": ["PostgreSQL-backend floor removed; it is not an Oracle-version marker (analysis §7)."]})
                i += 1
                continue
            if line.startswith("-- fixture:"):
                sql = line.split(":", 1)[1].strip()
                converted, notes = convert_fixture_sql(sql, group)
                if converted:
                    out_lines.extend("-- fixture: " + c for c in converted)
                elif group == "schemas" and not public_note_written:
                    out_lines.append("# port-note: PostgreSQL public-schema fixture omitted; dependent public-schema cases are excluded because Oracle PUBLIC is not a user schema.")
                    public_note_written = True
                fixture_conversions.append({"file": src_path.name, "source": sql, "converted": converted, "notes": notes})
                file_fixture_notes.append({"source": sql, "notes": notes, "converted_count": len(converted)})
                i += 1
                continue
            out_lines.append(line)
            i += 1

        dest_written = counts["ported"] + counts["corrected"] > 0
        if dest_written:
            text = "\n".join(out_lines).rstrip() + "\n"
            (DST / src_path.name).write_text(text, encoding="utf-8", newline="\n")

        manifest_files.append({
            "source_file": src_path.name,
            "destination_file": src_path.name if dest_written else None,
            **counts,
            "fixture_count_source": sum(1 for source_line in lines if source_line.startswith("-- fixture:")),
            "fixture_conversion_notes": file_fixture_notes,
        })

    ported_total = sum(1 for c in manifest_cases if c["ported"])
    corrected_total = sum(1 for c in manifest_cases if c["disposition"] == "corrected")
    as_authored_total = sum(1 for c in manifest_cases if c["disposition"] == "ported")
    excluded_total = sum(1 for c in manifest_cases if c["disposition"] == "excluded")

    manifest = {
        "schema_version": 1,
        "generated_at": datetime.now(timezone.utc).isoformat(),
        "generator": "review/oracle/convert_sybil_corpus.py",
        "source": {"root": str(SRC), "files": len(list(SRC.glob("*.sql"))), "cases": source_total},
        "destination": {
            "root": str(DST),
            "format": "sybil-corpus-v1-text-format",
            "baseline_fixture": "_fixture.sql",
            "provenance_comment": "# source: sybil:<group>::<case>",
        },
        "accounting_note": "The source analysis lists 45 nonportable-as-authored cases. This port omits 44 outright; error_codes::invalid_regular_expression is retained in corrected form because the same analysis provides the live ORA-12725 correction and the conversion task explicitly names that correction. Thus nonportable_as_authored_cases is 45 while omitted/excluded destination cases is 44.",
        "totals": {
            "source_cases": source_total,
            "ported_cases_in_destination": ported_total,
            "ported_as_authored_cases": as_authored_total,
            "corrected_cases_in_destination": corrected_total,
            "excluded_cases_omitted_from_destination": excluded_total,
            "nonportable_as_authored_cases": excluded_total + len(NONPORTABLE_AS_AUTHORED_BUT_CORRECTED),
            "ported_plus_excluded": ported_total + excluded_total,
            "reconciles_to_source_cases": ported_total + excluded_total == source_total,
        },
        "files": manifest_files,
        "fixture_conversions": fixture_conversions,
        "cases": manifest_cases,
    }
    (DST / "manifest.json").write_text(json.dumps(manifest, indent=2, ensure_ascii=False) + "\n", encoding="utf-8", newline="\n")
    return manifest


if __name__ == "__main__":
    result = convert()
    print(json.dumps(result["totals"], indent=2))

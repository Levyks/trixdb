"""Port the DbSaci corpus (read-only) into the neutral difftest format.

usage: python -B review/oracle/tools/port_corpus.py DBSACI_CORPUS_DIR

Case names and expectations are kept, with a `-- source:` back-reference.
Fixtures (PostgreSQL there) are restated in Oracle SQL below. Every exclusion
and every changed line is listed here and written to corpus/PORTING.md, and
the script fails if a rule no longer matches the source.
"""
import re
import sys
from pathlib import Path

OUT = Path(__file__).resolve().parents[3] / "crates/trixdb-difftest/corpus"


def rows(table, *values):
    return [f"INSERT INTO {table} VALUES ({v})" for v in values]


TREE = ("1,'King',NULL", "2,'Jones',1", "3,'Scott',2", "4,'Adams',3", "5,'Blake',1", "6,'Allen',5")

FIXTURES = {
    "data_dictionary": [
        "CREATE TABLE dd_demo (id NUMBER(10) PRIMARY KEY, label VARCHAR2(40) NOT NULL, amount NUMBER(10,2))",
        "COMMENT ON TABLE dd_demo IS 'demo table'",
        "CREATE INDEX dd_demo_label_ix ON dd_demo (label)",
        "CREATE SEQUENCE dd_demo_seq",
    ],
    "hierarchical": [
        "CREATE TABLE emp_tree (id NUMBER(10) PRIMARY KEY, name VARCHAR2(50), mgr NUMBER(10))",
        *rows("emp_tree", *TREE),
        "CREATE TABLE emp_num (id NUMBER(4) PRIMARY KEY, name VARCHAR2(50), mgr NUMBER(4))",
        *rows("emp_num", *TREE),
    ],
    "hr_schema": [
        "CREATE TABLE hr_regions (region_id NUMBER(10) PRIMARY KEY, region_name VARCHAR2(25) NOT NULL)",
        "CREATE TABLE hr_countries (country_id CHAR(2) PRIMARY KEY, country_name VARCHAR2(40), region_id NUMBER(10) REFERENCES hr_regions(region_id))",
        "CREATE TABLE hr_departments (department_id NUMBER(10) PRIMARY KEY, department_name VARCHAR2(30) NOT NULL, manager_id NUMBER(10))",
        "CREATE TABLE hr_employees (employee_id NUMBER(10) PRIMARY KEY, first_name VARCHAR2(20), last_name VARCHAR2(25) NOT NULL, email VARCHAR2(25) NOT NULL, hire_date DATE NOT NULL, job_id VARCHAR2(10) NOT NULL, salary NUMBER(8,2), department_id NUMBER(10) REFERENCES hr_departments(department_id))",
        *rows("hr_regions", "1, 'Europe'", "2, 'Americas'"),
        *rows("hr_countries", "'DE', 'Germany', 1", "'US', 'United States of America', 2"),
        *rows("hr_departments", "10, 'Administration', 200", "50, 'Shipping', 121", "80, 'Sales', 145"),
        *rows(
            "hr_employees",
            "100, 'Steven', 'King', 'SKING', DATE '2003-06-17', 'AD_PRES', 24000, 10",
            "101, 'Neena', 'Kochhar', 'NKOCHHAR', DATE '2005-09-21', 'AD_VP', 17000, 10",
            "121, 'Adam', 'Fripp', 'AFRIPP', DATE '2005-04-10', 'ST_MAN', 8200, 50",
            "145, 'John', 'Russell', 'JRUSSEL', DATE '2004-10-01', 'SA_MAN', 14000, 80",
        ),
    ],
    "merge_upsert": [
        "CREATE TABLE mtgt (id NUMBER(10) PRIMARY KEY, val VARCHAR2(50))",
        "CREATE TABLE msrc (id NUMBER(10) PRIMARY KEY, val VARCHAR2(50))",
        "CREATE TABLE rv_mt (id NUMBER(10), v VARCHAR2(10))",
    ],
    "multi_table_insert": [
        "CREATE TABLE mti_a (id NUMBER(10), v VARCHAR2(50))",
        "CREATE TABLE mti_b (id NUMBER(10), v VARCHAR2(50))",
    ],
    "outer_join": [
        "CREATE TABLE oj_dept (id NUMBER(10) PRIMARY KEY, name VARCHAR2(50), region VARCHAR2(10))",
        "CREATE TABLE oj_emp (id NUMBER(10) PRIMARY KEY, name VARCHAR2(50), dept_id NUMBER(10), region VARCHAR2(10))",
        *rows("oj_dept", "1,'Eng','US'", "2,'Sales','EU'", "3,'Ops','US'"),
        *rows("oj_emp", "1,'Ada',1,'US'", "2,'Grace',1,'US'", "3,'Linus',2,'EU'", "4,'Nobody',NULL,'US'"),
    ],
    "pagination": [
        "CREATE TABLE nums AS SELECT LEVEL AS n, 'row ' || LEVEL AS label FROM dual CONNECT BY LEVEL <= 50",
    ],
    "pivot": [
        "CREATE TABLE sales_q (region VARCHAR2(10), quarter VARCHAR2(2), amt NUMBER(10))",
        *rows("sales_q", "'East','Q1',10", "'East','Q2',20", "'West','Q1',5", "'West','Q2',7"),
        "CREATE TABLE wide_scores (student VARCHAR2(10), math NUMBER(10), sci NUMBER(10))",
        *rows("wide_scores", "'Ann',90,85", "'Bo',70,95"),
    ],
    "schemas": [],
    "time_zones": [
        "CREATE TABLE tz_corpus (id NUMBER(10) PRIMARY KEY, ts TIMESTAMP WITH TIME ZONE, plain TIMESTAMP)",
        "INSERT INTO tz_corpus VALUES (1, TIMESTAMP '2026-06-15 12:00:00 +00:00', TIMESTAMP '2026-06-15 12:00:00')",
    ],
    "translator_review": [
        "CREATE TABLE rv_tree (id NUMBER(10) PRIMARY KEY, name VARCHAR2(50), mgr NUMBER(10))",
        *rows("rv_tree", "1,'root',NULL", "2,'a',1", "9,'n9',1", "10,'n10',1"),
        "CREATE TABLE rv_flags (id NUMBER(10), dual_flag NUMBER(10), uid_x NUMBER(10))",
        "INSERT INTO rv_flags VALUES (1, 7, 8)",
        "CREATE TABLE rv_a (x NUMBER(10))",
        "CREATE TABLE rv_b (x NUMBER(10))",
    ],
    "triggers": [
        "CREATE TABLE trg_people (id NUMBER(10), name VARCHAR2(50), team_id NUMBER(10))",
        "CREATE TABLE trg_audit (op VARCHAR2(50))",
    ],
    "views": [
        "CREATE TABLE v_dept (id NUMBER(10) PRIMARY KEY, name VARCHAR2(50))",
        "CREATE TABLE v_emp (id NUMBER(10) PRIMARY KEY, name VARCHAR2(50), dept_id NUMBER(10))",
        *rows("v_dept", "1,'Eng'", "2,'Sales'"),
        *rows("v_emp", "1,'Ada',1", "2,'Grace',1", "3,'Nobody',NULL"),
    ],
}

DICT = "DbSaci facade/content expectation; real Oracle contents differ (analysis §6)"
WIRE = "bind-count/framing probe, not server semantics"
PG = "PostgreSQL type, function or boolean projection; invalid Oracle before 23ai"
USERS = "needs a second database user; owned by lane 1 (P3 identities)"

EXCLUDED_FILES = {
    "result_streaming": "wire prefetch/scale probes over generate_series; not SQL semantics",
}
EXCLUDED = {
    "ansi_aggregates": {"group_by_expression": PG, "string_agg_ordered": PG},
    "ansi_select": {"boolean_comparison_scalar": PG},
    "binds": {"placeholder_inside_string_literal_is_not_a_bind": WIRE, "surplus_bind_values_are_ignored": WIRE},
    "data_dictionary": {name: DICT for name in (
        "all_tables_has_owner", "all_mview_logs_is_queryable_and_empty",
        "all_mview_comments_is_queryable_and_empty", "all_object_tables_is_queryable_and_empty",
        "all_ind_expressions_is_queryable_and_empty", "ide_introspection_stub_views_all_resolve_empty",
        "product_component_version_has_a_row")},
    "dml": {
        "insert_multi_row_values": "multi-row VALUES is 23ai only",
        "update_with_returning_clause": "proxy-specific RETURNING result shape",
        "insert_with_returning_clause": "proxy-specific RETURNING result shape",
    },
    "error_codes": {
        "statement_timeout_is_user_cancel": "pg_sleep",
        "error_message_has_no_sqlstate_prefix": "proxy error formatting",
    },
    "oracle_ddl": {"global_temporary_table_redeclare_is_idempotent": "DbSaci policy; native Oracle raises"},
    "oracle_dialect": {
        "large_result_set_streams_back": "scale probe over generate_series",
        "session_survives_a_statement_error": "premise is false on real Oracle",
    },
    "schemas": {
        "public_is_the_search_path_fallback_unqualified": "PostgreSQL search_path",
        "public_reachable_when_explicitly_qualified": "PostgreSQL public schema",
        "another_schema_is_visible_in_all_tables": USERS,
        "cross_schema_qualified_read": USERS,
        "alter_session_current_schema_redirects_unqualified_names": USERS,
    },
    "time_zones": {
        "sys_context_sessiontimezone": "invalid USERENV parameter on Oracle",
        "raw_timestamptz_carries_session_offset_region": "client wire encoding probe",
        "raw_timestamptz_carries_session_offset_fixed": "client wire encoding probe",
    },
    "types": {name: PG for name in (
        "big_integer", "text", "empty_string_reads_back_as_null", "null_text", "bytea_type",
        "boolean_result_maps_to_number_one_zero")},
    "unimplemented": {
        "sys_refcursor_is_ora_3001": "asserts a DbSaci gap for a supported Oracle feature",
        "pipelined_function_is_ora_3001": "asserts a DbSaci gap for a supported Oracle feature",
    },
}

# (file, case) -> [(old, new, why)]; `old` must occur in the case block.
EDITS = {
    ("intervals", "numtoyminterval_months"): [(
        "-- expect:\n2024-02-29\n-- end", "-- error: ORA-01839\n-- end",
        "month arithmetic on an interval does not clamp on Oracle")],
    ("oracle_nvl_decode", "nanvl_replaces_nan"): [(
        "DOUBLE PRECISION", "BINARY_DOUBLE", "NaN only exists in BINARY_DOUBLE")],
    ("types", "dbms_lob_getlength"): [("CAST('hello world' AS CLOB)", "TO_CLOB('hello world')", "ORA-22849 on the cast form")],
    ("types", "dbms_lob_substr"): [("CAST('abcdefgh' AS CLOB)", "TO_CLOB('abcdefgh')", "ORA-22849 on the cast form")],
    ("types", "dbms_lob_instr"): [("CAST('abcdeabcde' AS CLOB)", "TO_CLOB('abcdeabcde')", "ORA-22849 on the cast form")],
    ("error_codes", "invalid_regular_expression"): [("ORA-12726", "ORA-12725", "observed on XE 11.2")],
    ("oracle_ddl", "varchar2_length_enforced"): [("-- error: too long", "-- error: ORA-12899", "numeric code")],
    ("oracle_ddl", "unique_function_based_index"): [("-- error: duplicate", "-- error: ORA-00001", "numeric code")],
    ("oracle_ddl", "materialized_view_build_and_refresh"): [(
        "REFRESH MATERIALIZED VIEW ddl_mv", "BEGIN DBMS_MVIEW.REFRESH('DDL_MV'); END;", "PostgreSQL syntax")],
    ("multi_table_insert", "insert_first_routes_by_condition"): [],
    ("pseudocolumns_session", "alter_session_current_schema_changes_userenv"): [
        ("= pg_catalog", "= SYS", "PostgreSQL schema"), ("PG_CATALOG", "SYS", "PostgreSQL schema")],
    ("schemas", "get_ddl_resolves_in_the_user_schema"): [(
        "'%CORPUS.DDL_PROBE%'", "'%\"CORPUS\".\"DDL_PROBE\"%'", "GET_DDL quotes both names")],
}

# Text error tokens -> numeric codes, applied everywhere.
TOKENS = {
    "-- error: GROUP BY": "-- error: ORA-00979",
    "-- error: currval": "-- error: ORA-08002",
    "-- error: ORA-00001 ~ 23505": "-- error: ORA-00001",
    "-- error: ORA-": "-- error: ORA-01456",
}

GENERATE = re.compile(r"SELECT g AS id, 'r' AS v FROM generate_series\(1,4\) g")
MULTI = re.compile(r"^(-- setup: INSERT INTO \S+(?: \([^)]*\))? VALUES )(\(.*\))$")


def split_tuples(text):
    out, depth, start, quoted = [], 0, 0, False
    for i, c in enumerate(text):
        if c == "'":
            quoted = not quoted
        elif not quoted and c == "(":
            start = i if depth == 0 else start
            depth += 1
        elif not quoted and c == ")":
            depth -= 1
            if depth == 0:
                out.append(text[start:i + 1])
    return out


def mechanical(line, notes):
    """Rewrites that hold for any setup or body line."""
    new = TOKENS.get(line, line)
    new = re.sub(r"^(-- setup: TRUNCATE )(?!TABLE )", r"\1TABLE ", new)
    new = new.replace("CREATE TABLE IF NOT EXISTS msrc2 (id INT, val TEXT)", "CREATE TABLE msrc2 (id NUMBER(10), val VARCHAR2(50))")
    new = GENERATE.sub("SELECT LEVEL AS id, 'r' AS v FROM dual CONNECT BY LEVEL <= 4", new)
    match = MULTI.match(new)
    out = [match[1] + t for t in split_tuples(match[2])] if match else [new]
    if out != [line]:
        notes.append((line, " / ".join(out)))
    return out


def main(source):
    OUT.mkdir(parents=True, exist_ok=True)
    excluded, edited, total, kept = [], [], 0, 0
    for path in sorted(Path(source).glob("*.sql")):
        stem = path.stem
        text = path.read_text(encoding="utf-8").replace("\r\n", "\n")
        head, *blocks = re.split(r"(?m)^(?=-- case:)", text)
        if "-- fixture:" in head and stem not in FIXTURES and stem not in EXCLUDED_FILES:
            sys.exit(f"{stem}: source has fixtures and no Oracle restatement")
        total += len(blocks)
        if stem in EXCLUDED_FILES:
            excluded += [(stem, "*", EXCLUDED_FILES[stem], len(blocks))]
            continue
        skip = dict(EXCLUDED.get(stem, {}))
        out = [f"# Ported from dbsaci tests/corpus/{path.name} by review/oracle/tools/port_corpus.py.", ""]
        out += [f"-- fixture: {sql}" for sql in FIXTURES.get(stem, [])]
        for block in blocks:
            name = block.split("\n", 1)[0].split(":", 1)[1].strip()
            if name in skip:
                excluded.append((stem, name, skip.pop(name), 1))
                continue
            for old, new, why in EDITS.get((stem, name), []):
                if old not in block:
                    sys.exit(f"{stem}::{name}: edit no longer matches: {old!r}")
                block = block.replace(old, new)
                edited.append((stem, name, why))
            lines, in_expect = [], False
            for line in block.rstrip().split("\n"):
                line = line.rstrip()
                if line == "-- expect:":
                    in_expect = True
                elif line == "-- end":
                    in_expect = False
                if not in_expect and line.startswith(("-- teardown:", "-- fixture:")):
                    continue
                if in_expect:
                    lines.append(line)
                    continue
                changes = []
                lines += mechanical(line, changes)
                edited += [(stem, name, f"`{a}` -> `{b}`") for a, b in changes]
            lines.insert(1, f"-- source: {stem}::{name}")
            out += ["", *lines]
            kept += 1
        if skip:
            sys.exit(f"{stem}: excluded cases not found: {sorted(skip)}")
        (OUT / f"{stem}.sql").write_text("\n".join(out) + "\n", encoding="utf-8", newline="\n")

    dropped = sum(n for *_, n in excluded)
    assert kept + dropped == total, (kept, dropped, total)
    report = [
        "# Corpus port accounting", "",
        f"Source cases: {total}. Ported: {kept}. Excluded: {dropped}.",
        "Teardowns are dropped: every case gets a fresh database.",
        "Translation-only goldens (`translate/*.txt`) are DbSaci string rewrites and are not ported.",
        "Expected failures on TrixDB are in `../expected-failures.txt`.", "",
        "## Excluded", "", "| Case | Reason |", "|---|---|",
        *[f"| `{f}::{c}`{f' ({n} cases)' if n > 1 else ''} | {why} |" for f, c, why, n in excluded],
        "", "## Changed from source", "", "| Case | Change |", "|---|---|",
        *[f"| `{f}::{c}` | {why.replace('|', chr(92) + '|')} |" for f, c, why in edited],
    ]
    (OUT / "PORTING.md").write_text("\n".join(report) + "\n", encoding="utf-8", newline="\n")
    print(f"total {total} ported {kept} excluded {dropped}")


if __name__ == "__main__":
    main(sys.argv[1])

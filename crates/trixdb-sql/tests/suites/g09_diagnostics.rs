//! G09: semantic conditions rendered independently by each frontend.
//!
//! Every family is provoked by SQL through production entry points on one
//! shared engine, once by an Oracle session and once by a MySQL session, and
//! the resulting condition is rendered by both frontends. Tables are created
//! by the Oracle session, so every MySQL case is also a cross-dialect case: a
//! constraint declared by one language, violated by a client of the other.

#[allow(unused_imports)]
use trixdb_core::{
    DbError, Diagnostic, Fault, FaultContext, ForeignKeyRef, LengthUnit, ObjectKind, Phase,
    RangeDomain, Retry, StaleReason, TemporalFault, Vendor,
};
use trixdb_sql::{Engine, Outcome, Session, SessionConfig};
use trixdb_sql::{mysql, oracle};

fn oracle_diag(error: &DbError, context: &FaultContext) -> Diagnostic {
    oracle::diagnose(error, context, &Default::default())
}

fn mysql_diag(error: &DbError, context: &FaultContext) -> Diagnostic {
    mysql::diagnose(error, context, &Default::default())
}

/// Execute `sql`, draining any rows, and return the failure it raises.
fn provoke(session: &mut Session, sql: &str) -> DbError {
    match session.execute(sql, &[]) {
        Err(error) => error,
        Ok(execution) => match execution.outcome {
            Outcome::Rows(rows) => rows
                .into_rows()
                .err()
                .unwrap_or_else(|| panic!("`{sql}` unexpectedly succeeded")),
            _ => panic!("`{sql}` unexpectedly succeeded"),
        },
    }
}

fn run(session: &mut Session, sql: &str) {
    session
        .execute(sql, &[])
        .unwrap_or_else(|e| panic!("`{sql}` failed: {e}"));
}

struct Pair {
    oracle: Session,
    mysql: Session,
}

fn pair(setup: &[&str]) -> Pair {
    let engine = Engine::in_memory().unwrap();
    let mut oracle = engine.session(SessionConfig::oracle());
    let mysql = engine.session(SessionConfig::mysql());
    for sql in setup {
        run(&mut oracle, sql);
    }
    run(&mut oracle, "COMMIT");
    Pair { oracle, mysql }
}

/// One family: the same violation provoked through both dialects.
struct Case {
    family: &'static str,
    setup: &'static [&'static str],
    /// The statement both clients send (portable across the two parsers).
    sql: &'static str,
    oracle_code: u32,
    mysql_code: u32,
    mysql_state: &'static str,
    /// Fragment of the MySQL client text.
    mysql_text: &'static str,
    /// Fragment of the Oracle client text.
    oracle_text: &'static str,
    retry: Retry,
}

const CASES: &[Case] = &[
    Case {
        family: "unique primary key",
        setup: &[
            "CREATE TABLE u (id NUMBER PRIMARY KEY, c VARCHAR2(5))",
            "INSERT INTO u VALUES (1, 'x')",
        ],
        sql: "INSERT INTO u VALUES (1, 'y')",
        oracle_code: 1,
        mysql_code: 1062,
        mysql_state: "23000",
        mysql_text: "Duplicate entry '1' for key 'u.PRIMARY'",
        oracle_text: "primary key on",
        retry: Retry::Never,
    },
    Case {
        family: "unique secondary index",
        setup: &[
            "CREATE TABLE u (id NUMBER PRIMARY KEY, c VARCHAR2(5))",
            "CREATE UNIQUE INDEX ux ON u (c)",
            "INSERT INTO u VALUES (1, 'x')",
        ],
        sql: "INSERT INTO u VALUES (2, 'x')",
        oracle_code: 1,
        mysql_code: 1062,
        mysql_state: "23000",
        mysql_text: "Duplicate entry 'x' for key 'u.ux'",
        oracle_text: "unique index UX",
        retry: Retry::Never,
    },
    Case {
        family: "not null",
        setup: &["CREATE TABLE n (id NUMBER, c VARCHAR2(5) NOT NULL)"],
        sql: "INSERT INTO n VALUES (1, NULL)",
        oracle_code: 1400,
        mysql_code: 1048,
        mysql_state: "23000",
        mysql_text: "Column 'c' cannot be null",
        oracle_text: "cannot insert NULL",
        retry: Retry::Never,
    },
    Case {
        family: "missing parent",
        setup: &[
            "CREATE TABLE p (id NUMBER PRIMARY KEY)",
            "CREATE TABLE ch (id NUMBER PRIMARY KEY, pid NUMBER CONSTRAINT fk_ch REFERENCES p (id))",
        ],
        sql: "INSERT INTO ch VALUES (1, 99)",
        oracle_code: 2291,
        mysql_code: 1452,
        mysql_state: "23000",
        mysql_text: "Cannot add or update a child row: a foreign key constraint fails (`DEFAULT`.`ch`",
        oracle_text: "integrity constraint (",
        retry: Retry::Never,
    },
    Case {
        family: "referenced parent",
        setup: &[
            "CREATE TABLE p (id NUMBER PRIMARY KEY)",
            "CREATE TABLE ch (id NUMBER PRIMARY KEY, pid NUMBER CONSTRAINT fk_ch REFERENCES p (id))",
            "INSERT INTO p VALUES (1)",
            "INSERT INTO ch VALUES (1, 1)",
        ],
        sql: "DELETE FROM p WHERE id = 1",
        oracle_code: 2292,
        mysql_code: 1451,
        mysql_state: "23000",
        mysql_text: "Cannot delete or update a parent row: a foreign key constraint fails (`DEFAULT`.`ch`",
        oracle_text: "child record found",
        retry: Retry::Never,
    },
    Case {
        family: "check constraint",
        setup: &["CREATE TABLE ck (id NUMBER, v NUMBER CONSTRAINT ck_pos CHECK (v > 0))"],
        sql: "INSERT INTO ck VALUES (1, -1)",
        oracle_code: 2290,
        mysql_code: 3819,
        mysql_state: "HY000",
        mysql_text: "Check constraint 'CK_POS' is violated.",
        oracle_text: "check constraint (",
        retry: Retry::Never,
    },
    Case {
        family: "length",
        setup: &["CREATE TABLE l (c VARCHAR2(3))"],
        sql: "INSERT INTO l VALUES ('abcd')",
        oracle_code: 12899,
        mysql_code: 1406,
        mysql_state: "22001",
        mysql_text: "Data too long for column 'c' at row 1",
        oracle_text: "(actual: 4, maximum: 3)",
        retry: Retry::Never,
    },
    Case {
        family: "numeric range",
        setup: &["CREATE TABLE r (v NUMBER(3))"],
        sql: "INSERT INTO r VALUES (1000)",
        oracle_code: 1438,
        mysql_code: 1264,
        mysql_state: "22003",
        mysql_text: "Out of range value for column 'v' at row 1",
        oracle_text: "NUMBER precision 3 exceeded",
        retry: Retry::Never,
    },
    Case {
        family: "division by zero",
        setup: &["CREATE TABLE d (v NUMBER)"],
        sql: "INSERT INTO d VALUES (1 / 0)",
        oracle_code: 1476,
        mysql_code: 1365,
        mysql_state: "22012",
        mysql_text: "Division by 0",
        oracle_text: "divisor is equal to zero",
        retry: Retry::Never,
    },
    Case {
        family: "invalid number",
        setup: &["CREATE TABLE d (v NUMBER)"],
        sql: "INSERT INTO d VALUES ('abc' + 1)",
        oracle_code: 1722,
        mysql_code: 1366,
        mysql_state: "HY000",
        mysql_text: "Incorrect decimal value: 'abc'",
        oracle_text: "invalid number `abc`",
        retry: Retry::Never,
    },
    Case {
        family: "window argument",
        setup: &["CREATE TABLE b (id NUMBER)", "INSERT INTO b VALUES (1)"],
        sql: "SELECT NTILE(0) OVER (ORDER BY id) FROM b",
        oracle_code: 1428,
        mysql_code: 1210,
        mysql_state: "HY000",
        mysql_text: "Incorrect arguments to ntile",
        oracle_text: "argument 0 is out of range",
        retry: Retry::Never,
    },
];

#[test]
fn every_family_renders_independently_for_both_dialects() {
    let mut failures: Vec<String> = Vec::new();
    for case in CASES {
        let mut both = pair(case.setup);
        let from_oracle = provoke(&mut both.oracle, case.sql);
        let from_mysql = provoke(&mut both.mysql, case.sql);
        let context = FaultContext::in_phase(Phase::Execute);
        for (who, error) in [
            ("oracle session", &from_oracle),
            ("mysql session", &from_mysql),
        ] {
            let family = case.family;
            let mut check = |ok: bool, what: String| {
                if !ok {
                    failures.push(format!("{family}: {who}: {what}"));
                }
            };
            // The condition is the same whichever dialect raised it.
            check(
                std::mem::discriminant(error) == std::mem::discriminant(&from_oracle),
                format!("different condition {error:?}"),
            );
            let ora = oracle_diag(error, &context);
            check(ora.vendor == Vendor::Oracle, "oracle vendor".into());
            check(
                ora.code == case.oracle_code,
                format!("oracle code {} for {error:?}", ora.code),
            );
            check(ora.state.is_none(), "Oracle carries no SQLSTATE".into());
            check(
                ora.text.contains(case.oracle_text),
                format!("oracle text {:?}", ora.text),
            );

            let my = mysql_diag(error, &context);
            check(my.vendor == Vendor::Mysql, "mysql vendor".into());
            check(
                my.code == case.mysql_code,
                format!("mysql code {} for {error:?}", my.code),
            );
            check(
                my.state.as_deref() == Some(case.mysql_state),
                format!("mysql state {:?}", my.state),
            );
            check(
                my.text.contains(case.mysql_text),
                format!("mysql text {:?}", my.text),
            );
            check(
                !my.text.contains("ORA-"),
                format!(
                    "MySQL client text must not carry Oracle wording: {:?}",
                    my.text
                ),
            );
            check(
                error.retry() == case.retry,
                format!("retry {:?}", error.retry()),
            );
            check(!error.outcome_unknown(), "outcome unknown".into());
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn mysql_declared_narrow_integer_rejects_through_the_oracle_dialect() {
    let engine = Engine::in_memory().unwrap();
    let mut my = engine.session(SessionConfig::mysql());
    let mut ora = engine.session(SessionConfig::oracle());
    run(&mut my, "CREATE TABLE narrow (v tinyint)");
    let from_mysql = provoke(&mut my, "INSERT INTO narrow VALUES (300)");
    let from_oracle = provoke(&mut ora, "INSERT INTO narrow VALUES (300)");
    for error in [&from_mysql, &from_oracle] {
        assert!(
            matches!(
                error,
                DbError::OutOfRange {
                    domain: RangeDomain::DeclaredType { .. },
                    column: Some(_)
                }
            ),
            "{error:?}"
        );
        let my = mysql_diag(error, &FaultContext::default());
        assert_eq!((my.code, my.state.as_deref()), (1264, Some("22003")));
        assert!(
            my.text.contains("Out of range value for column"),
            "{}",
            my.text
        );
        // No Oracle type backs a tinyint; the NUMBER precision error is the
        // nearest vendor condition (needs reference evidence).
        assert_eq!(oracle_diag(error, &FaultContext::default()).code, 1438);
    }
}

#[test]
fn aggregate_output_overflow_is_not_a_column_length_error() {
    let mut both = pair(&["CREATE TABLE g (c VARCHAR2(40))"]);
    for i in 0..200 {
        run(
            &mut both.oracle,
            &format!("INSERT INTO g VALUES ('{:030}')", i),
        );
    }
    let error = provoke(
        &mut both.oracle,
        "SELECT LISTAGG(c, ',') WITHIN GROUP (ORDER BY c) FROM g",
    );
    assert!(
        matches!(error, DbError::AggregateOutputTooLong { .. }),
        "{error:?}"
    );
    let ora = oracle_diag(&error, &FaultContext::default());
    assert_eq!(ora.code, 1489);
    assert!(!matches!(error, DbError::ValueTooLong { .. }));
    // MySQL has no LISTAGG: a defined generic error, never a column-length one.
    let my = mysql_diag(&error, &FaultContext::default());
    assert_eq!((my.code, my.state.as_deref()), (1105, Some("HY000")));
}

#[test]
fn stale_and_foreign_handles_are_semantic_conditions() {
    let engine = Engine::in_memory().unwrap();
    let other = Engine::in_memory().unwrap();
    for config in [SessionConfig::oracle(), SessionConfig::mysql()] {
        let mysql_session = config.dialect == trixdb_core::Dialect::MySql;
        let mut session = engine.session(config.clone());
        let mut ddl = engine.session(config.clone());
        let mut elsewhere = other.session(config);
        let suffix = if mysql_session { "my" } else { "ora" };
        run(&mut session, &format!("CREATE TABLE s1{suffix} (id int)"));
        let stmt = session
            .prepare(&format!("SELECT id FROM s1{suffix}"))
            .unwrap();
        let foreign = elsewhere.execute_prepared(&stmt, &[]).unwrap_err();
        assert!(matches!(foreign, DbError::WrongEngine(_)), "{foreign:?}");
        assert!(foreign.to_string().contains("different engine"));
        run(&mut ddl, &format!("CREATE TABLE s2{suffix} (id int)"));
        let stale = session.execute_prepared(&stmt, &[]).unwrap_err();
        assert!(
            matches!(
                stale,
                DbError::StaleStatement(StaleReason::CatalogChanged { .. })
            ),
            "{stale:?}"
        );
        assert_eq!(stale.retry(), Retry::Reprepare);
        assert!(!stale.outcome_unknown());
        assert!(stale.to_string().contains("stale prepared statement"));
        let ora = oracle_diag(&stale, &FaultContext::in_phase(Phase::Execute));
        assert_eq!(ora.code, 600);
        let my = mysql_diag(&stale, &FaultContext::in_phase(Phase::Execute));
        assert_eq!((my.code, my.state.as_deref()), (1615, Some("HY000")));
        assert!(my.text.contains("re-prepared"));
        let wrong = mysql_diag(&foreign, &FaultContext::default());
        assert_eq!(wrong.code, 1105);
        // Re-preparing recovers.
        let again = session
            .prepare(&format!("SELECT id FROM s1{suffix}"))
            .unwrap();
        session.execute_prepared(&again, &[]).unwrap();
    }
}

#[test]
fn batch_row_offsets_are_zero_based_internally_and_converted_at_rendering() {
    let engine = Engine::in_memory().unwrap();
    let mut ora = engine.session(SessionConfig::oracle());
    let mut my = engine.session(SessionConfig::mysql());
    run(&mut ora, "CREATE TABLE bt (c VARCHAR2(3))");
    run(&mut ora, "COMMIT");
    let rows = vec![
        vec![trixdb_core::Value::Varchar("ok".into())],
        vec![trixdb_core::Value::Varchar("too long".into())],
    ];
    let by_oracle = {
        let stmt = ora.prepare("INSERT INTO bt VALUES (:1)").unwrap();
        ora.execute_many(&stmt, &rows).unwrap_err()
    };
    let by_mysql = {
        let stmt = my.prepare("INSERT INTO bt VALUES (?)").unwrap();
        my.execute_many(&stmt, &rows).unwrap_err()
    };
    for failure in [&by_oracle, &by_mysql] {
        assert_eq!(failure.row, 1, "internal offsets are zero-based");
        let fault: Fault = failure.fault();
        assert_eq!(fault.context.row, Some(1));
        assert_eq!(fault.context.phase, Phase::Execute);
        let rendered_for_mysql = mysql::render(&fault, &Default::default());
        assert_eq!(rendered_for_mysql.code, 1406);
        assert!(
            rendered_for_mysql.text.ends_with("at row 2"),
            "MySQL counts rows from one: {}",
            rendered_for_mysql.text
        );
        let rendered_for_oracle = oracle::render(&fault, &Default::default());
        assert_eq!(rendered_for_oracle.code, 12899);
        assert!(
            !rendered_for_oracle.text.contains("row"),
            "{}",
            rendered_for_oracle.text
        );
    }
}

#[test]
fn raw_frontend_errors_never_cross_by_number() {
    let oracle_only = DbError::Oracle {
        code: 20001,
        message: "application error".into(),
    };
    let mysql_only = DbError::Mysql {
        code: 1193,
        message: "Unknown system variable 'x'".into(),
    };
    let ctx = FaultContext::default();
    // Same-dialect clients see the number the language raised.
    assert_eq!(oracle_diag(&oracle_only, &ctx).code, 20001);
    assert_eq!(mysql_diag(&mysql_only, &ctx).code, 1193);
    // The other dialect gets a defined generic error with the cause text.
    let crossing = mysql_diag(&oracle_only, &ctx);
    assert_eq!(
        (crossing.code, crossing.state.as_deref()),
        (1105, Some("HY000"))
    );
    assert!(
        crossing.text.contains("ORA-20001: application error"),
        "{}",
        crossing.text
    );
    let crossing = oracle_diag(&mysql_only, &ctx);
    assert_eq!(crossing.code, 600);
    assert!(
        crossing.text.contains("Unknown system variable 'x'"),
        "{}",
        crossing.text
    );
    // A raw Oracle code that used to be reverse-mapped is no longer.
    for code in [2291, 2292, 12899, 1438, 1476, 1722, 2290, 1858] {
        let raw = DbError::Oracle {
            code,
            message: "raw".into(),
        };
        assert_eq!(
            mysql_diag(&raw, &ctx).code,
            1105,
            "ORA-{code} must not be translated"
        );
    }
}

#[test]
fn distinct_conditions_stay_distinct() {
    let ctx = FaultContext::default();
    let fk = Box::new(ForeignKeyRef {
        constraint: "FK".into(),
        child_schema: "S".into(),
        child_table: "C".into(),
        child_columns: vec!["P".into()],
        parent_schema: "S".into(),
        parent_table: "P".into(),
        parent_columns: vec!["ID".into()],
    });
    let all = [
        DbError::TableNotFound("T".into()),
        DbError::DropTargetMissing {
            kind: ObjectKind::Table,
            name: "T".into(),
        },
        DbError::ForeignKeyParentMissing(fk.clone()),
        DbError::ForeignKeyChildExists(fk),
        DbError::WindowArgument {
            function: "NTILE",
            requested: 0,
        },
        DbError::ValueTooLong {
            column: None,
            actual: 4,
            limit: 3,
            unit: LengthUnit::Characters,
        },
        DbError::InvalidNumber { text: "x".into() },
        DbError::InvalidTemporal {
            fault: TemporalFault::NonNumeric,
            text: "x".into(),
        },
        DbError::OutOfRange {
            domain: RangeDomain::Unsigned,
            column: None,
        },
        DbError::NumericOverflow {
            operation: "add".into(),
        },
        DbError::AggregateOutputTooLong {
            function: "LISTAGG".into(),
            limit: 4000,
        },
        DbError::DivisionByZero,
    ];
    // Oracle: DROP of a missing table keeps ORA-00942 (as the engine does
    // today); MySQL tells SELECT (1146) from DROP (1051).
    assert_eq!(
        oracle_diag(&all[0], &ctx).code,
        oracle_diag(&all[1], &ctx).code
    );
    assert_eq!(mysql_diag(&all[0], &ctx).code, 1146);
    assert_eq!(mysql_diag(&all[1], &ctx).code, 1051);
    // Every other pair differs in at least one vendor's number.
    for (i, a) in all.iter().enumerate().skip(2) {
        for b in all.iter().skip(i + 1) {
            let same_oracle = oracle_diag(a, &ctx).code == oracle_diag(b, &ctx).code;
            let same_mysql = mysql_diag(a, &ctx).code == mysql_diag(b, &ctx).code;
            assert!(!(same_oracle && same_mysql), "{a:?} vs {b:?}");
        }
    }
    assert_eq!(oracle_diag(&all[11], &ctx).code, 1476);
    assert_eq!(oracle_diag(&all[8], &ctx).code, 1438);
    assert_eq!(oracle_diag(&all[9], &ctx).code, 1426);
    assert_eq!(mysql_diag(&all[7], &ctx).code, 1292);
    assert_eq!(oracle_diag(&all[7], &ctx).code, 1858);
}

#[test]
fn outcome_unknown_and_retry_are_semantic_for_ambiguous_commits() {
    let unknown = DbError::CommitOutcomeUnknown {
        batch_id: Some(3),
        detail: "x".into(),
    };
    assert!(unknown.outcome_unknown());
    assert_eq!(unknown.retry(), Retry::OutcomeUnknown);
    assert_eq!(DbError::SerializationConflict.retry(), Retry::Transaction);
    assert_eq!(DbError::DeadlockDetected.retry(), Retry::Transaction);
    assert_eq!(DbError::Cancelled.retry(), Retry::Never);
    // An invalidated session reports the same uncertain outcome.
    let ctx = FaultContext::in_phase(Phase::Commit);
    assert_eq!(oracle_diag(&unknown, &ctx).code, 600);
    assert_eq!(mysql_diag(&unknown, &ctx).code, 1105);
}

fn drain(session: &mut Session, sql: &str) {
    if let Outcome::Rows(rows) = session
        .execute(sql, &[])
        .unwrap_or_else(|e| panic!("`{sql}`: {e}"))
        .outcome
    {
        rows.into_rows().unwrap();
    }
}

/// Structured DDL and binding conditions: provoked by Oracle SQL, rendered by
/// both frontends. No shared producer may fall back to a raw vendor error.
#[test]
fn ddl_and_binding_conditions_are_structured_for_both_renderers() {
    const T: &str = "CREATE TABLE t (id NUMBER PRIMARY KEY, c NUMBER)";
    // (setup, sql, oracle code, mysql code)
    let cases: &[(&[&str], &str, u32, u32)] = &[
        (&[T], "DROP TABLE nope", 942, 1051),
        (&[T], "DROP VIEW nope", 942, 1051),
        (&[T], "DROP SEQUENCE nope", 2289, 1105),
        (&[T], "DROP INDEX nope", 1418, 1091),
        (
            &[T],
            "ALTER TABLE t ADD CONSTRAINT pk2 PRIMARY KEY (c)",
            2260,
            1068,
        ),
        (&[T], "ALTER TABLE t ADD (id NUMBER)", 957, 1060),
        (&[T], "ALTER TABLE t DROP (id, c)", 12983, 1090),
        (
            &[T, "CREATE INDEX ix ON t (c)"],
            "CREATE INDEX ix ON t (c)",
            955,
            1061,
        ),
        (&[T], "CREATE SEQUENCE s INCREMENT BY 0", 4002, 1105),
        (
            &[
                T,
                "CREATE TABLE ch (id NUMBER, pid NUMBER REFERENCES t (id))",
            ],
            "DROP TABLE t",
            2449,
            3730,
        ),
        (
            &["CREATE TABLE np (a NUMBER)"],
            "ALTER TABLE np DROP PRIMARY KEY",
            2441,
            1091,
        ),
        (
            &["CREATE TABLE a1 (id NUMBER)", "CREATE TABLE b1 (id NUMBER)"],
            "SELECT id FROM a1, b1",
            918,
            1052,
        ),
    ];
    let mut failures = Vec::new();
    for (setup, sql, ora_code, my_code) in cases {
        let mut both = pair(setup);
        let error = provoke(&mut both.oracle, sql);
        let ctx = FaultContext::default();
        if matches!(error, DbError::Oracle { .. } | DbError::Mysql { .. }) {
            failures.push(format!(
                "`{sql}` raised a raw or catch-all error: {error:?}"
            ));
            continue;
        }
        let (o, m) = (oracle_diag(&error, &ctx), mysql_diag(&error, &ctx));
        if o.code != *ora_code || m.code != *my_code {
            failures.push(format!(
                "`{sql}`: oracle {} mysql {} for {error:?}",
                o.code, m.code
            ));
        }
        if m.text.contains("ORA-") {
            failures.push(format!(
                "`{sql}`: MySQL text carries Oracle wording: {}",
                m.text
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
    // IF EXISTS suppresses the condition entirely.
    let mut both = pair(&[T]);
    run(&mut both.oracle, "DROP TABLE IF EXISTS nope");
}

#[test]
fn sequence_exhaustion_and_missing_savepoint_are_not_check_violations() {
    let mut both = pair(&["CREATE SEQUENCE sq MAXVALUE 1 NOCYCLE"]);
    drain(&mut both.oracle, "SELECT sq.NEXTVAL FROM dual");
    let error = provoke(&mut both.oracle, "SELECT sq.NEXTVAL FROM dual");
    assert!(matches!(error, DbError::Sequence { .. }), "{error:?}");
    assert_eq!(oracle_diag(&error, &FaultContext::default()).code, 8004);
    assert_ne!(mysql_diag(&error, &FaultContext::default()).code, 3819);
    run(&mut both.oracle, "SAVEPOINT a");
    let error = provoke(&mut both.oracle, "ROLLBACK TO SAVEPOINT nope");
    assert!(matches!(error, DbError::SavepointMissing(_)), "{error:?}");
    assert_eq!(oracle_diag(&error, &FaultContext::default()).code, 1086);
    assert_eq!(mysql_diag(&error, &FaultContext::default()).code, 1305);
}

#[test]
fn read_only_transaction_rejects_writes_for_both_renderers() {
    let mut both = pair(&["CREATE TABLE ro (a NUMBER)"]);
    run(&mut both.oracle, "SET TRANSACTION READ ONLY");
    let error = provoke(&mut both.oracle, "INSERT INTO ro VALUES (1)");
    assert!(matches!(error, DbError::ReadOnlyTransaction), "{error:?}");
    let ctx = FaultContext::default();
    assert_eq!(oracle_diag(&error, &ctx).code, 1456);
    let my = mysql_diag(&error, &ctx);
    assert_eq!((my.code, my.state.as_deref()), (1792, Some("25006")));
}

#[test]
fn private_detail_never_reaches_client_text() {
    let ctx = FaultContext::default();
    let secrets = [
        DbError::Storage("/secret/db/file".into()),
        DbError::Internal("secret internal state".into()),
        DbError::CommitOutcomeUnknown {
            batch_id: Some(7),
            detail: "secret wal frame".into(),
        },
        DbError::RecoveryRequired("secret segment".into()),
        DbError::SessionInvalidated {
            batch_id: Some(7),
            cause: "secret cause".into(),
        },
    ];
    for error in &secrets {
        for text in [oracle_diag(error, &ctx).text, mysql_diag(error, &ctx).text] {
            assert!(!text.contains("secret"), "{error:?} leaks: {text}");
        }
    }
    // The reconciliation id stays visible.
    assert!(oracle_diag(&secrets[2], &ctx).text.contains("batch 7"));
    assert!(mysql_diag(&secrets[2], &ctx).text.contains("batch 7"));
}

#[test]
fn invalidated_session_is_distinct_from_an_ambiguous_commit() {
    let ambiguous = DbError::CommitOutcomeUnknown {
        batch_id: Some(9),
        detail: "x".into(),
    };
    let later = DbError::SessionInvalidated {
        batch_id: Some(9),
        cause: "x".into(),
    };
    assert!(ambiguous.outcome_unknown());
    assert!(
        !later.outcome_unknown(),
        "a statement that never ran has no unknown outcome"
    );
    assert_eq!(later.retry(), Retry::ReopenSession);
    assert_ne!(later.retry(), Retry::OutcomeUnknown);
    let ctx = FaultContext::default();
    assert!(oracle_diag(&later, &ctx).text.contains("batch 9"));
}

#[test]
fn multi_row_failures_report_the_failing_row_per_session() {
    let engine = Engine::in_memory().unwrap();
    let mut ora = engine.session(SessionConfig::oracle());
    let mut first = engine.session(SessionConfig::mysql());
    let mut second = engine.session(SessionConfig::mysql());
    run(&mut ora, "CREATE TABLE mr (c VARCHAR2(3))");
    run(&mut ora, "COMMIT");
    let error = provoke(
        &mut first,
        "INSERT INTO mr VALUES ('a'), ('b'), ('too long')",
    );
    let context = first.last_fault_context();
    assert_eq!(
        context.row,
        Some(2),
        "zero-based row of the failing VALUES tuple"
    );
    assert!(mysql_diag(&error, &context).text.ends_with("at row 3"));
    // Another session failing on one row does not touch the first one's.
    provoke(&mut second, "INSERT INTO mr VALUES ('too long')");
    assert_eq!(second.last_fault_context().row, Some(0));
    assert_eq!(first.last_fault_context().row, Some(2));
    // Errors returned before the statement driver runs carry no stale row.
    provoke(&mut first, "INSERT INTO mr VALUES ('a'), ('too long')");
    assert_eq!(first.last_fault_context().row, Some(1));
    provoke(&mut first, "SELEC nonsense");
    assert_eq!(first.last_fault_context().row, None, "parse error");
    provoke(&mut first, "INSERT INTO mr VALUES ('a'), ('too long')");
    first.set_read_only(true);
    provoke(&mut first, "INSERT INTO mr VALUES ('a')");
    assert_eq!(first.last_fault_context().row, None, "admission refusal");
    first.set_read_only(false);
    // The next statement on the same session clears the row.
    provoke(&mut first, "SELECT * FROM nowhere");
    assert_eq!(first.last_fault_context().row, None);
    // UPDATE reports the visited row.
    run(&mut first, "INSERT INTO mr VALUES ('a'), ('b')");
    provoke(
        &mut first,
        "UPDATE mr SET c = CASE WHEN c = 'b' THEN 'too long' ELSE c END",
    );
    assert_eq!(first.last_fault_context().row, Some(1));
    // A statement that succeeds leaves no row behind.
    run(&mut first, "SELECT 1");
    assert_eq!(first.last_fault_context().row, None);
}

#[test]
fn date_arithmetic_and_month_shift_conditions_are_temporal() {
    let micros = trixdb_core::datetime::parse_timestamp("9999-12-31 00:00:00").unwrap();
    let year = trixdb_core::datetime::shift_months(micros, 12 * 400_000).unwrap_err();
    assert!(
        matches!(&year, DbError::InvalidTemporal { fault: TemporalFault::YearOutOfRange, text } if !text.is_empty()),
        "{year:?}"
    );
    assert_eq!(oracle_diag(&year, &FaultContext::default()).code, 1841);
    let jan31 = trixdb_core::datetime::parse_timestamp("2023-01-31 00:00:00").unwrap();
    let day = trixdb_core::datetime::shift_months(jan31, 1).unwrap_err();
    assert!(
        matches!(&day, DbError::InvalidTemporal { fault: TemporalFault::DayInvalidForMonth, text } if !text.is_empty()),
        "{day:?}"
    );
    assert_eq!(oracle_diag(&day, &FaultContext::default()).code, 1839);
}

#[test]
fn mysql_text_for_range_and_length_without_a_column_carries_no_oracle_wording() {
    let ctx = FaultContext::default();
    for error in [
        DbError::OutOfRange {
            domain: RangeDomain::Decimal {
                precision: 5,
                scale: None,
            },
            column: None,
        },
        DbError::ValueTooLong {
            column: None,
            actual: 9,
            limit: 3,
            unit: LengthUnit::Characters,
        },
    ] {
        let text = mysql_diag(&error, &ctx).text;
        assert!(!text.contains("NUMBER") && !text.contains("ORA-"), "{text}");
    }
    // Row arithmetic saturates instead of overflowing.
    let context = FaultContext {
        row: Some(u64::MAX),
        ..FaultContext::default()
    };
    let _ = mysql_diag(
        &DbError::ColumnCountMismatch {
            found: 1,
            expected: 2,
        },
        &context,
    );
}

use trixdb_sql::EngineExt as _;

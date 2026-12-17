//! Compiler port connection proof through the public prepared API.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use trixdb_compiler_port::{CompileInput, Compiler, Program};
use trixdb_core::{DbError, Fault, FaultContext, Phase, Value};
use trixdb_sql::compiler::SqlCompiler;
use trixdb_engine::result::{Outcome};
use trixdb_sql::{Engine, SessionConfig};

struct CountingCompiler {
    inner: SqlCompiler,
    calls: AtomicUsize,
    fail: AtomicBool,
}

impl Compiler for CountingCompiler {
    fn compile(&self, input: CompileInput<'_>) -> Result<Arc<Program>, Fault> {
        self.calls.fetch_add(1, Ordering::AcqRel);
        if self.fail.load(Ordering::Acquire) {
            return Err(Fault::new(
                DbError::Oracle {
                    code: 90999,
                    message: "injected compiler connection failure".into(),
                },
                FaultContext::in_phase(Phase::Prepare),
            ));
        }
        self.inner.compile(input)
    }

    fn access_plan(
        &self,
        input: CompileInput<'_>,
    ) -> Result<trixdb_compiler_port::AccessPlan, Fault> {
        self.inner.access_plan(input)
    }

    fn compile_check(
        &self,
        catalog: &trixdb_catalog::CatalogState,
        table: &trixdb_catalog::TableDef,
        check: &trixdb_catalog::CheckDef,
    ) -> Result<trixdb_ir::expr::BoundExpr, Fault> {
        self.inner.compile_check(catalog, table, check)
    }

    fn compile_generated_column(
        &self,
        catalog: &trixdb_catalog::CatalogState,
        table: &trixdb_catalog::TableDef,
        column: usize,
        sql: &str,
        creation: &trixdb_catalog::CreationContext,
    ) -> Result<trixdb_ir::expr::BoundExpr, Fault> {
        self.inner.compile_generated_column(catalog, table, column, sql, creation)
    }

    #[allow(clippy::too_many_arguments)]
    fn compile_column_default(
        &self,
        catalog: &trixdb_catalog::CatalogState,
        table: &trixdb_catalog::TableDef,
        column: usize,
        sql: &str,
        creation: &trixdb_catalog::CreationContext,
        caller: &dyn trixdb_compiler_port::BindConfig,
        clock: i64,
    ) -> Result<trixdb_ir::expr::BoundExpr, Fault> {
        self.inner.compile_column_default(catalog, table, column, sql, creation, caller, clock)
    }

    fn analyze_source(
        &self,
        source: &trixdb_compiler_port::Source<'_>,
    ) -> Result<trixdb_compiler_port::ScriptAnalysis, Fault> {
        self.inner.analyze_source(source)
    }
}

fn rows(outcome: Outcome) -> Vec<Vec<Value>> {
    let Outcome::Rows(cursor) = outcome else {
        panic!("expected rows");
    };
    cursor
        .into_rows()
        .unwrap()
        .into_iter()
        .map(|row| row.values)
        .collect()
}

#[test]
fn injected_compiler_prepare_executes_owned_query_program() {
    let compiler = Arc::new(CountingCompiler {
        inner: SqlCompiler,
        calls: AtomicUsize::new(0),
        fail: AtomicBool::new(false),
    });
    let engine =
        Engine::in_memory_with_compiler(Arc::clone(&compiler) as Arc<dyn Compiler>).unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE people (id NUMBER PRIMARY KEY, name VARCHAR2(32))",
            &[],
        )
        .unwrap();
    session
        .execute("INSERT INTO people VALUES (1, 'alice')", &[])
        .unwrap();
    session
        .execute("INSERT INTO people VALUES (2, 'bob')", &[])
        .unwrap();
    session.execute("COMMIT", &[]).unwrap();

    // Injected compilation failure blocks public preparation before any effect.
    compiler.fail.store(true, Ordering::Release);
    let before = compiler.calls.load(Ordering::Acquire);
    let error = session
        .prepare("SELECT name FROM people WHERE id = :1")
        .unwrap_err();
    assert!(matches!(error, DbError::Oracle { code: 90999, .. }), "{error:?}");
    assert_eq!(compiler.calls.load(Ordering::Acquire), before + 1);
    assert!(!session.in_transaction());
    let count = session
        .query("SELECT COUNT(*) FROM people", &[])
        .unwrap()
        .into_rows()
        .unwrap();
    assert_eq!(count[0].values, vec![Value::Int64(2)]);
    compiler.fail.store(false, Ordering::Release);

    // Restore the real compiler and prepare through the same port.
    let before = compiler.calls.load(Ordering::Acquire);
    let statement = session
        .prepare("SELECT name FROM people WHERE id = :1")
        .unwrap();
    assert_eq!(compiler.calls.load(Ordering::Acquire), before + 1);
    assert_eq!(statement.describe().columns.len(), 1);
    assert_eq!(
        statement.describe().columns[0].meta.name.to_uppercase(),
        "NAME"
    );
    assert_eq!(statement.describe().parameters.len(), 1);
    assert_eq!(statement.describe().parameters[0].position, 0);

    // Metadata was available before any fetch; execution opens the owned
    // program twice with different bind values and no recompilation.
    let after_prepare = compiler.calls.load(Ordering::Acquire);
    let first = session
        .execute_prepared(&statement, &[Value::Int64(1)])
        .unwrap();
    assert_eq!(rows(first.outcome), vec![vec![Value::Varchar("alice".into())]]);
    let second = session
        .execute_prepared(&statement, &[Value::Int64(2)])
        .unwrap();
    assert_eq!(rows(second.outcome), vec![vec![Value::Varchar("bob".into())]]);
    assert_eq!(compiler.calls.load(Ordering::Acquire), after_prepare);

    // Wrong bind shape is refused before effects.
    let wrong = session
        .execute_prepared(&statement, &[Value::Int64(1), Value::Int64(2)])
        .unwrap_err();
    assert!(matches!(wrong, DbError::TypeMismatch(_)), "{wrong:?}");

    // Missing table fails during compilation of the source.
    let missing = session
        .prepare("SELECT name FROM missing_people WHERE id = :1")
        .unwrap_err();
    assert!(matches!(missing, DbError::TableNotFound(_)), "{missing:?}");
}


#[test]
fn ten_thousand_prepared_executions_reuse_one_compilation_and_return_changing_values() {
    let compiler = Arc::new(CountingCompiler {
        inner: SqlCompiler,
        calls: AtomicUsize::new(0),
        fail: AtomicBool::new(false),
    });
    let engine =
        Engine::in_memory_with_compiler(Arc::clone(&compiler) as Arc<dyn Compiler>).unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    session
        .execute(
            "CREATE TABLE people (id NUMBER PRIMARY KEY, name VARCHAR2(32))",
            &[],
        )
        .unwrap();
    for id in 1..=100i64 {
        session
            .execute(
                "INSERT INTO people VALUES (:1, :2)",
                &[Value::Int64(id), Value::Varchar(format!("person-{id}"))],
            )
            .unwrap();
    }
    session.commit().unwrap();
    let before_prepare = compiler.calls.load(Ordering::Acquire);
    let statement = session
        .prepare("SELECT name FROM people WHERE id = :1")
        .unwrap();
    assert_eq!(compiler.calls.load(Ordering::Acquire), before_prepare + 1);
    let after_prepare = compiler.calls.load(Ordering::Acquire);
    for i in 0..10_000i64 {
        let id = i % 100 + 1;
        let result = session
            .execute_prepared(&statement, &[Value::Int64(id)])
            .unwrap();
        let rows = rows(result.outcome);
        assert_eq!(
            rows,
            vec![vec![Value::Varchar(format!("person-{id}"))]],
            "iteration {i}"
        );
    }
    assert_eq!(
        compiler.calls.load(Ordering::Acquire),
        after_prepare,
        "one compilation for 10,000 valid executions"
    );
}

#[test]
fn prepared_program_is_revalidated_reauthorized_and_rebound_on_schema_change() {
    let compiler = Arc::new(CountingCompiler {
        inner: SqlCompiler,
        calls: AtomicUsize::new(0),
        fail: AtomicBool::new(false),
    });
    let engine =
        Engine::in_memory_with_compiler(Arc::clone(&compiler) as Arc<dyn Compiler>).unwrap();
    let mut admin = engine.session(SessionConfig::oracle());
    admin
        .execute(
            "CREATE TABLE people (id NUMBER PRIMARY KEY, name VARCHAR2(32))",
            &[],
        )
        .unwrap();
    admin
        .execute("INSERT INTO people VALUES (1, 'alice')", &[])
        .unwrap();
    admin.execute("CREATE USER reader IDENTIFIED BY \"pw\"", &[]).unwrap();
    admin.execute("GRANT CREATE SESSION TO reader", &[]).unwrap();
    admin.execute("GRANT SELECT ON people TO reader", &[]).unwrap();
    admin.commit().unwrap();
    let mut reader = engine
        .open_authenticated(
            engine.authenticate("READER", "pw").unwrap(),
            SessionConfig::oracle(),
        )
        .unwrap();
    let statement = reader
        .prepare("SELECT name FROM people WHERE id = :1")
        .unwrap();
    assert_eq!(
        rows(
            reader
                .execute_prepared(&statement, &[Value::Int64(1)])
                .unwrap()
                .outcome
        ),
        vec![vec![Value::Varchar("alice".into())]]
    );
    // Revoke before the next invocation: reauthorization refuses before effects.
    admin.execute("REVOKE SELECT ON people FROM reader", &[]).unwrap();
    admin.commit().unwrap();
    let error = reader
        .execute_prepared(&statement, &[Value::Int64(1)])
        .unwrap_err();
    assert!(
        matches!(
            error,
            DbError::StaleStatement(_)
                | DbError::InsufficientPrivileges(_)
                | DbError::TableNotFound(_)
        ),
        "{error:?}"
    );
    // Preparing on the revoked cut is refused before planning describes anything.
    let revoked = reader
        .prepare("SELECT name FROM people WHERE id = :1")
        .unwrap_err();
    assert!(
        matches!(
            revoked,
            DbError::InsufficientPrivileges(_) | DbError::TableNotFound(_)
        ),
        "{revoked:?}"
    );
    admin.execute("GRANT SELECT ON people TO reader", &[]).unwrap();
    admin.commit().unwrap();
    let fresh = reader
        .prepare("SELECT name FROM people WHERE id = :1")
        .unwrap();
    let refreshed = reader
        .execute_prepared(&fresh, &[Value::Int64(1)])
        .unwrap();
    assert_eq!(rows(refreshed.outcome), vec![vec![Value::Varchar("alice".into())]]);
    // Schema change makes the old handle stale; shadow/recreate resolves anew.
    admin
        .execute("ALTER TABLE people ADD extra NUMBER", &[])
        .unwrap();
    admin
        .execute("CREATE TABLE shadowed (id NUMBER PRIMARY KEY, name VARCHAR2(32))", &[])
        .unwrap();
    admin
        .execute("INSERT INTO shadowed VALUES (1, 'shadow')", &[])
        .unwrap();
    admin.execute("DROP TABLE people", &[]).unwrap();
    admin
        .execute("CREATE TABLE people (id NUMBER PRIMARY KEY, name VARCHAR2(32))", &[])
        .unwrap();
    admin
        .execute("INSERT INTO people VALUES (1, 'recreated')", &[])
        .unwrap();
    admin.commit().unwrap();
    let stale = reader
        .execute_prepared(&statement, &[Value::Int64(1)])
        .unwrap_err();
    assert!(matches!(stale, DbError::StaleStatement(_)), "{stale:?}");
    admin.execute("GRANT SELECT ON people TO reader", &[]).unwrap();
    admin.commit().unwrap();
    let fresh = reader
        .prepare("SELECT name FROM people WHERE id = :1")
        .unwrap();
    assert_eq!(
        rows(
            reader
                .execute_prepared(&fresh, &[Value::Int64(1)])
                .unwrap()
                .outcome
        ),
        vec![vec![Value::Varchar("recreated".into())]]
    );
}


use trixdb_sql::{EngineAuthExt as _, EngineExt as _};

#[test]
fn prepared_page_is_resolved_for_each_open() {
    for (config, sql) in [
        (SessionConfig::mysql(), "SELECT id FROM page_test ORDER BY id LIMIT ? OFFSET ?"),
        (SessionConfig::oracle(), "SELECT id FROM page_test ORDER BY id OFFSET :1 ROWS FETCH FIRST :2 ROWS ONLY"),
    ] {
        let mysql = sql.contains("LIMIT");
        let engine = Engine::in_memory().unwrap();
        let mut s = engine.session(config);
        s.execute("CREATE TABLE page_test (id INT PRIMARY KEY)", &[]).unwrap();
        for id in 1..=4 { s.execute(&format!("INSERT INTO page_test VALUES ({id})"), &[]).unwrap(); }
        let stmt = s.prepare(sql).unwrap();
        for (count, skip) in [(2,1),(0,1),(1,3),(4,0)] {
            let mut args = [Value::Int64(count),Value::Int64(skip)];
            if !mysql { args.reverse(); }
            let result = rows(s.execute_prepared(&stmt, &args).unwrap().outcome);
            assert_eq!(result.len(), count as usize);
            for (i, row) in result.iter().enumerate() {
                assert_eq!(row[0].as_i64_lossless(), Some(skip + 1 + i as i64));
            }
        }
        assert!(s.execute_prepared(&stmt, &[Value::Int64(-1),Value::Int64(-1)]).is_err());
    }
}

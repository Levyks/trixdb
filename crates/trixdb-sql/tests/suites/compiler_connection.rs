//! Compiler port connection proof through the public prepared API.

#[allow(unused_imports)]
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use trixdb_catalog::{CatalogState, CreationContext, ProgramUnitDef, TableDef, ViewDef};
use trixdb_compiler_port::schema::DefinitionTables;
use trixdb_compiler_port::{
    AccessPlan, BindConfig, ColumnDefault, CompileInput, Compiler, DefinitionExpr, NormalizedText,
    ProceduralEntry, ProceduralRuntime, Program, ScriptAnalysis, Source, Statement,
    StatementAction, StatementSource, TriggerCompiler, ViewAccess,
};
use trixdb_core::{DbError, Fault, Span, Value};
use trixdb_engine::result::Outcome;
use trixdb_ir::expr::BoundExpr;
use trixdb_sql::compiler::SqlCompiler;
use trixdb_sql::{Engine, SessionConfig};

/// Compilations asked for, and whether they fail.
#[derive(Default)]
struct Compilations {
    calls: AtomicUsize,
    fail: AtomicBool,
}

/// The real compiler with every compilation counted.
#[derive(Default)]
struct CountingCompiler {
    inner: SqlCompiler,
    compilations: Arc<Compilations>,
}

impl std::ops::Deref for CountingCompiler {
    type Target = Compilations;

    fn deref(&self) -> &Compilations {
        &self.compilations
    }
}

struct CountingSource {
    inner: Arc<dyn StatementSource>,
    compilations: Arc<Compilations>,
}

impl StatementSource for CountingSource {
    fn access(&self, input: &CompileInput<'_>) -> Result<AccessPlan, DbError> {
        self.inner.access(input)
    }

    fn compile(&self, input: &CompileInput<'_>) -> Result<Program, DbError> {
        self.compilations.calls.fetch_add(1, Ordering::AcqRel);
        if self.compilations.fail.load(Ordering::Acquire) {
            return Err(DbError::Oracle {
                code: 90999,
                message: "injected compiler connection failure".into(),
            });
        }
        self.inner.compile(input)
    }

    fn relations(&self, input: &CompileInput<'_>) -> Vec<(String, String)> {
        self.inner.relations(input)
    }
}

impl Compiler for CountingCompiler {
    fn parse(&self, source: &Source<'_>) -> Result<Arc<Statement>, Fault> {
        let mut statement = self.inner.parse(source)?.as_ref().clone();
        if let StatementAction::Compiled(inner) = &statement.action {
            statement.action = StatementAction::Compiled(Arc::new(CountingSource {
                inner: Arc::clone(inner),
                compilations: Arc::clone(&self.compilations),
            }));
        }
        Ok(Arc::new(statement))
    }

    fn procedural_entry(&self, source: &Source<'_>) -> Option<ProceduralEntry> {
        self.inner.procedural_entry(source)
    }

    fn normalize(&self, source: &Source<'_>, empty_as_null: bool) -> Option<NormalizedText> {
        self.inner.normalize(source, empty_as_null)
    }

    fn analyze_source(&self, source: &Source<'_>) -> Result<ScriptAnalysis, Fault> {
        self.inner.analyze_source(source)
    }

    fn view_access(&self, catalog: &CatalogState, view: &ViewDef) -> Result<ViewAccess, Fault> {
        self.inner.view_access(catalog, view)
    }

    fn view_tables(
        &self,
        catalog: &CatalogState,
        view: &ViewDef,
    ) -> Result<DefinitionTables, Fault> {
        self.inner.view_tables(catalog, view)
    }

    fn unit_tables(&self, catalog: &CatalogState, unit: &ProgramUnitDef) -> DefinitionTables {
        self.inner.unit_tables(catalog, unit)
    }

    fn bind_definition(&self, request: DefinitionExpr<'_>) -> Result<BoundExpr, Fault> {
        self.inner.bind_definition(request)
    }

    fn compile_generated_column(
        &self,
        catalog: &CatalogState,
        table: &TableDef,
        column: usize,
        sql: &str,
        creation: &CreationContext,
    ) -> Result<BoundExpr, Fault> {
        self.inner
            .compile_generated_column(catalog, table, column, sql, creation)
    }

    fn compile_column_default(
        &self,
        catalog: &CatalogState,
        table: &TableDef,
        column: usize,
        sql: &str,
        creation: &CreationContext,
        caller: &dyn BindConfig,
        clock: i64,
    ) -> Result<ColumnDefault, Fault> {
        self.inner
            .compile_column_default(catalog, table, column, sql, creation, caller, clock)
    }

    fn triggers(&self) -> &dyn TriggerCompiler {
        self.inner.triggers()
    }

    fn procedures(&self) -> &dyn ProceduralRuntime {
        self.inner.procedures()
    }

    fn source_span(&self, sql: &str, dialect: trixdb_core::Dialect, error: &DbError) -> Span {
        self.inner.source_span(sql, dialect, error)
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
    let compiler = Arc::new(CountingCompiler::default());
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
    assert!(
        matches!(error, DbError::Oracle { code: 90999, .. }),
        "{error:?}"
    );
    assert_eq!(compiler.calls.load(Ordering::Acquire), before + 1);
    assert!(!session.in_transaction());
    compiler.fail.store(false, Ordering::Release);
    let count = session
        .query("SELECT COUNT(*) FROM people", &[])
        .unwrap()
        .into_rows()
        .unwrap();
    assert_eq!(count[0].values, vec![Value::Int64(2)]);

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
    assert_eq!(
        rows(first.outcome),
        vec![vec![Value::Varchar("alice".into())]]
    );
    let second = session
        .execute_prepared(&statement, &[Value::Int64(2)])
        .unwrap();
    assert_eq!(
        rows(second.outcome),
        vec![vec![Value::Varchar("bob".into())]]
    );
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
    let compiler = Arc::new(CountingCompiler::default());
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
    let compiler = Arc::new(CountingCompiler::default());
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
    admin
        .execute("CREATE USER reader IDENTIFIED BY \"pw\"", &[])
        .unwrap();
    admin
        .execute("GRANT CREATE SESSION TO reader", &[])
        .unwrap();
    admin
        .execute("GRANT SELECT ON people TO reader", &[])
        .unwrap();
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
    admin
        .execute("REVOKE SELECT ON people FROM reader", &[])
        .unwrap();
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
    admin
        .execute("GRANT SELECT ON people TO reader", &[])
        .unwrap();
    admin.commit().unwrap();
    let fresh = reader
        .prepare("SELECT name FROM people WHERE id = :1")
        .unwrap();
    let refreshed = reader.execute_prepared(&fresh, &[Value::Int64(1)]).unwrap();
    assert_eq!(
        rows(refreshed.outcome),
        vec![vec![Value::Varchar("alice".into())]]
    );
    // Schema change makes the old handle stale; shadow/recreate resolves anew.
    admin
        .execute("ALTER TABLE people ADD extra NUMBER", &[])
        .unwrap();
    admin
        .execute(
            "CREATE TABLE shadowed (id NUMBER PRIMARY KEY, name VARCHAR2(32))",
            &[],
        )
        .unwrap();
    admin
        .execute("INSERT INTO shadowed VALUES (1, 'shadow')", &[])
        .unwrap();
    admin.execute("DROP TABLE people", &[]).unwrap();
    admin
        .execute(
            "CREATE TABLE people (id NUMBER PRIMARY KEY, name VARCHAR2(32))",
            &[],
        )
        .unwrap();
    admin
        .execute("INSERT INTO people VALUES (1, 'recreated')", &[])
        .unwrap();
    admin.commit().unwrap();
    let stale = reader
        .execute_prepared(&statement, &[Value::Int64(1)])
        .unwrap_err();
    assert!(matches!(stale, DbError::StaleStatement(_)), "{stale:?}");
    admin
        .execute("GRANT SELECT ON people TO reader", &[])
        .unwrap();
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

use trixdb_sql::EngineExt as _;

#[test]
fn prepared_page_is_resolved_for_each_open() {
    for (config, sql) in [
        (
            SessionConfig::mysql(),
            "SELECT id FROM page_test ORDER BY id LIMIT ? OFFSET ?",
        ),
        (
            SessionConfig::oracle(),
            "SELECT id FROM page_test ORDER BY id OFFSET :1 ROWS FETCH FIRST :2 ROWS ONLY",
        ),
    ] {
        let mysql = sql.contains("LIMIT");
        let engine = Engine::in_memory().unwrap();
        let mut s = engine.session(config);
        s.execute("CREATE TABLE page_test (id INT PRIMARY KEY)", &[])
            .unwrap();
        for id in 1..=4 {
            s.execute(&format!("INSERT INTO page_test VALUES ({id})"), &[])
                .unwrap();
        }
        let stmt = s.prepare(sql).unwrap();
        for (count, skip) in [(2, 1), (0, 1), (1, 3), (4, 0)] {
            let mut args = [Value::Int64(count), Value::Int64(skip)];
            if !mysql {
                args.reverse();
            }
            let result = rows(s.execute_prepared(&stmt, &args).unwrap().outcome);
            assert_eq!(result.len(), count as usize);
            for (i, row) in result.iter().enumerate() {
                assert_eq!(row[0].as_i64_lossless(), Some(skip + 1 + i as i64));
            }
        }
        // MySQL refuses a negative count. Oracle's row limiting clause reads a
        // negative offset or row count as zero, and NULL as no rows.
        let negative = s.execute_prepared(&stmt, &[Value::Int64(-1), Value::Int64(-1)]);
        if mysql {
            assert!(negative.is_err());
        } else {
            assert!(rows(negative.unwrap().outcome).is_empty());
            let skip_none = s
                .execute_prepared(&stmt, &[Value::Int64(-1), Value::Int64(2)])
                .unwrap();
            assert_eq!(rows(skip_none.outcome).len(), 2);
            let null = s
                .execute_prepared(&stmt, &[Value::Int64(0), Value::Null])
                .unwrap();
            assert!(rows(null.outcome).is_empty());
        }
    }
}

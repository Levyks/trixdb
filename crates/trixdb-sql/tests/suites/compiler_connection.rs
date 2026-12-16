//! Compiler port connection proof through the public prepared API.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use trixdb_compiler_port::{CompileInput, Compiler, Program};
use trixdb_core::{DbError, Fault, FaultContext, Phase, Value};
use trixdb_sql::compiler::SqlCompiler;
use trixdb_sql::{Engine, Outcome, SessionConfig};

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
}

fn rows(outcome: Outcome) -> Vec<Vec<Value>> {
    let Outcome::Rows(mut cursor) = outcome else {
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

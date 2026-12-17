//! What executing a compiled statement repeats. Every count is of work the
//! engine really did on this thread: texts parsed, query blocks bound, physical
//! plans made and expression nodes copied to fill in values.

use trixdb_core::{DbError, Value};
use trixdb_ir::expr::work::{self, Work};
use trixdb_sql::{Engine, EngineExt as _, Outcome, QueryCursor, Session, SessionConfig};

fn seed() -> (Engine, Session) {
    let engine = Engine::in_memory().unwrap();
    let mut session = engine.session(SessionConfig::oracle());
    for sql in [
        "CREATE TABLE a (id NUMBER PRIMARY KEY, grp NUMBER, name VARCHAR2(20))",
        "CREATE TABLE b (id NUMBER PRIMARY KEY, aid NUMBER)",
        "CREATE INDEX b_aid ON b (aid)",
    ] {
        session.execute(sql, &[]).unwrap();
    }
    for id in 1..=20i64 {
        for sql in [
            format!("INSERT INTO a VALUES ({id}, {}, 'n{id}')", id % 4),
            format!("INSERT INTO b VALUES ({id}, {})", id % 10 + 1),
        ] {
            session.execute(&sql, &[]).unwrap();
        }
    }
    session.commit().unwrap();
    (engine, session)
}

fn cursor(outcome: Outcome) -> QueryCursor {
    match outcome {
        Outcome::Rows(cursor) => cursor,
        other => panic!("{other:?}"),
    }
}

/// The shapes that reach a value differently: a key read without operators, an
/// index join, grouping, a derived table, and a body run once per outer row.
const SHAPES: [&str; 5] = [
    "SELECT name FROM a WHERE id = ?",
    "SELECT a.name, b.id FROM a JOIN b ON b.aid = a.id WHERE a.id = ? ORDER BY b.id DESC",
    "SELECT grp, COUNT(*) FROM a WHERE id > ? GROUP BY grp ORDER BY grp",
    "SELECT n FROM (SELECT name AS n, id FROM a WHERE grp = ?) d WHERE id < 12 ORDER BY n",
    "SELECT id FROM a WHERE id > ? AND EXISTS (SELECT 1 FROM b WHERE b.aid = a.id) ORDER BY id",
];

/// The work and the plans made by `run`.
fn measured(session: &mut Session, run: impl FnOnce(&mut Session)) -> (Work, u64) {
    session.reset_plan_stats();
    work::take();
    run(session);
    (work::take(), session.plan_stats().plan_lowerings)
}

#[test]
fn ten_thousand_hits_repeat_only_the_filling_in_of_values() {
    const HITS: u64 = 10_000;
    for sql in SHAPES {
        let (_engine, mut s) = seed();
        let statement = s.prepare(sql).unwrap();
        // The first run of a correlated body may still compile it.
        for _ in 0..2 {
            let opened = s.execute_prepared(&statement, &[Value::Int64(3)]).unwrap();
            cursor(opened.outcome).into_rows().unwrap();
        }
        let run = |times: u64| {
            move |s: &mut Session| {
                for _ in 0..times {
                    let opened = s.execute_prepared(&statement, &[Value::Int64(3)]).unwrap();
                    cursor(opened.outcome).into_rows().unwrap();
                }
            }
        };
        let statement = s.prepare(sql).unwrap();
        let (once, plans) = measured(&mut s, |s| {
            let opened = s.execute_prepared(&statement, &[Value::Int64(3)]).unwrap();
            cursor(opened.outcome).into_rows().unwrap();
        });
        assert_eq!((once.parses, once.binds, plans), (0, 0, 0), "{sql}");
        let (many, plans) = measured(&mut s, run(HITS));
        assert_eq!((many.parses, many.binds, plans), (0, 0, 0), "{sql}");
        assert_eq!(many.filled_nodes, once.filled_nodes * HITS, "{sql}");

        // The same through the text of the statement.
        let text = |s: &mut Session| {
            for _ in 0..100 {
                let opened = s.execute(sql, &[Value::Int64(3)]).unwrap();
                cursor(opened.outcome).into_rows().unwrap();
            }
        };
        text(&mut s);
        let (hits, plans) = measured(&mut s, text);
        assert_eq!((hits.parses, hits.binds, plans), (0, 0, 0), "{sql}");
    }
}

#[test]
fn filling_a_lopsided_expression_visits_each_node_once() {
    let (_engine, mut s) = seed();
    // `((id + ?) + id) + id ...`: each level rebuilds its whole child when the
    // children are copied recursively, which grows with the square.
    let mut cost = |depth: usize| {
        let sql = format!(
            "SELECT (id + ?){} FROM a WHERE id = 1",
            " + id".repeat(depth)
        );
        let statement = s.prepare(&sql).unwrap();
        let (work, _) = measured(&mut s, |s| {
            let opened = s.execute_prepared(&statement, &[Value::Int64(1)]).unwrap();
            let rows = cursor(opened.outcome).into_rows().unwrap();
            assert_eq!(rows[0].values[0].as_i64_lossless(), Some(2 + depth as i64));
        });
        work.filled_nodes
    };
    let (short, long) = (cost(10), cost(40));
    assert!(short > 0);
    assert_eq!(long - short, 2 * 30, "two nodes for every level");

    // An expression that takes no value is shared, however large it is.
    let wide = |terms: usize| format!("SELECT id{} FROM a WHERE id = ?", " + id".repeat(terms));
    let mut fill = |sql: &str| {
        let statement = s.prepare(sql).unwrap();
        measured(&mut s, |s| {
            let opened = s.execute_prepared(&statement, &[Value::Int64(1)]).unwrap();
            cursor(opened.outcome).into_rows().unwrap();
        })
        .0
        .filled_nodes
    };
    assert_eq!(fill(&wide(40)), fill(&wide(2)));
}

#[test]
fn overlapping_cursors_of_one_statement_keep_their_own_values() {
    let (_engine, mut s) = seed();
    let statement = s
        .prepare("SELECT id, grp + ? FROM a WHERE id > ? ORDER BY grp, id")
        .unwrap();
    let mut open = Vec::new();
    let mut costs = Vec::new();
    for value in [100, 200, 300] {
        let binds = [Value::Int64(value), Value::Int64(value / 100)];
        let (work, plans) = measured(&mut s, |s| {
            let opened = s.execute_prepared(&statement, &binds).unwrap();
            open.push((value, cursor(opened.outcome)));
        });
        assert_eq!((work.parses, work.binds, plans), (0, 0, 0));
        costs.push(work.filled_nodes);
    }
    assert_eq!(costs, [costs[0]; 3]);
    // Read in turns, each past the others' opening. Rows cost no filling.
    work::take();
    let mut read = [0; 3];
    for _ in 0..20 {
        for (slot, (value, cursor)) in open.iter_mut().enumerate() {
            if let Some(row) = cursor.next_row().unwrap() {
                let id = row.values[0].as_i64_lossless().unwrap();
                assert!(id > *value / 100);
                assert_eq!(row.values[1].as_i64_lossless(), Some(id % 4 + *value));
                read[slot] += 1;
            }
        }
    }
    assert_eq!(read, [19, 18, 17]);
    assert_eq!(work::take().filled_nodes, 0);
}

/// A handle belongs to the catalog it was compiled on: any definition change,
/// also of an object it does not read, makes it ask to be prepared again. The
/// text of a statement is compiled again once.
#[test]
fn a_definition_change_costs_one_compilation() {
    let (_engine, mut s) = seed();
    for sql in SHAPES {
        let bind = [Value::Int64(3)];
        let read = |s: &mut Session| {
            let opened = s.execute(sql, &bind).unwrap();
            cursor(opened.outcome).into_rows().unwrap()
        };
        let before = read(&mut s);
        for (change, undo) in [
            ("CREATE TABLE other (id NUMBER)", "DROP TABLE other"),
            ("CREATE INDEX a_grp ON a (grp)", "DROP INDEX a_grp"),
        ] {
            let statement = s.prepare(sql).unwrap();
            s.execute(change, &[]).unwrap();
            let stale = s.execute_prepared(&statement, &bind).err().unwrap();
            assert!(matches!(stale, DbError::StaleStatement(_)), "{stale:?}");
            let (first, _) = measured(&mut s, |s| assert_eq!(read(s), before, "{sql}"));
            assert!(first.binds > 0 && first.parses <= 1, "{sql}: {first:?}");
            let (hit, plans) = measured(&mut s, |s| assert_eq!(read(s), before, "{sql}"));
            assert_eq!((hit.parses, hit.binds, plans), (0, 0, 0), "{sql}");
            s.execute(undo, &[]).unwrap();
        }
    }
}

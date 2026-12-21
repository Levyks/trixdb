//! What the parser makes of a text: shapes, limits and refusals.

use trixdb_core::{DbError, SqlModes};
use trixdb_syntax::ast::*;
use trixdb_syntax::visit::{VisitMut, VisitorMut};
use trixdb_syntax::{Dialect, Kw, MAX_DEPTH, Parser};

const MYSQL: Dialect = Dialect::MySql(SqlModes(0));
const ORACLE: Dialect = Dialect::Oracle;

fn parse(dialect: Dialect, sql: &str) -> Result<Statement, DbError> {
    let mut parser = Parser::new(sql, dialect)?;
    let statement = parser.parse_statement()?;
    parser.finish_statement()?;
    Ok(statement)
}

fn query(dialect: Dialect, sql: &str) -> Query {
    match parse(dialect, sql) {
        Ok(Statement::Query(query)) => *query,
        other => panic!("{sql}: {other:?}"),
    }
}

/// `sql` with every operation in parentheses.
fn grouped(dialect: Dialect, sql: &str) -> String {
    struct Group;
    impl VisitorMut for Group {
        fn post_visit_expr(&mut self, expr: &mut Expr) -> std::ops::ControlFlow<()> {
            if matches!(expr, Expr::BinaryOp { .. } | Expr::UnaryOp { .. }) {
                let inner = std::mem::replace(expr, Expr::Value(Value::Null));
                *expr = Expr::Nested(Box::new(inner));
            }
            std::ops::ControlFlow::Continue(())
        }
    }
    let mut parser = Parser::new(sql, dialect).unwrap();
    let mut expr = parser.parse_expr().unwrap();
    parser.finish().unwrap();
    let _ = expr.visit_mut(&mut Group);
    expr.to_string()
}

#[test]
fn mysql_operators_bind_as_its_manual_orders_them() {
    for (sql, shape) in [
        ("1 + 2 * 3 ^ 4", "(1 + (2 * (3 ^ 4)))"),
        ("a OR b XOR c AND d", "(a OR (b XOR (c AND d)))"),
        ("1 | 2 & 3 << 1 + 1", "(1 | (2 & (3 << (1 + 1))))"),
        ("7 DIV 2 + 1", "((7 DIV 2) + 1)"),
        ("7 MOD 2 + 1", "((7 % 2) + 1)"),
        ("a->'$.b' = 1", "((a -> '$.b') = 1)"),
        ("NOT a = b", "(NOT (a = b))"),
        ("! a = b", "((NOT a) = b)"),
        ("a && b || c", "((a AND b) || c)"),
        ("- 2 ^ 2", "((-2) ^ 2)"),
        ("a || b = c", "(a || (b = c))"),
        ("a - b - c", "((a - b) - c)"),
    ] {
        assert_eq!(grouped(MYSQL, sql), shape, "{sql}");
    }
    let pipes = Dialect::MySql(SqlModes(2));
    assert_eq!(grouped(pipes, "a || b = c"), "((a || b) = c)");
}

#[test]
fn oracle_operators_bind_as_its_manual_orders_them() {
    for (sql, shape) in [
        ("1 + 2 * 3", "(1 + (2 * 3))"),
        ("a || b + c", "((a || b) + c)"),
        (
            "a OR b = c AND NOT d = e",
            "(a OR ((b = c) AND (NOT (d = e))))",
        ),
        ("- a + b", "((-a) + b)"),
    ] {
        assert_eq!(grouped(ORACLE, sql), shape, "{sql}");
    }
}

fn chain(first: &str, link: &str, count: usize) -> String {
    format!("SELECT {first}{}", link.repeat(count))
}

#[test]
fn long_associative_chains_keep_their_terms_in_order() {
    for op in ["AND", "OR"] {
        let terms: Vec<String> = (0..50_000).map(|n| format!("a = {n}")).collect();
        let sql = format!("SELECT 1 FROM t WHERE {}", terms.join(&format!(" {op} ")));
        for dialect in [MYSQL, ORACLE] {
            assert_eq!(query(dialect, &sql).to_string(), sql);
        }
    }
    for op in ["UNION", "UNION ALL"] {
        let terms: Vec<String> = (0..50_000).map(|n| format!("SELECT {n}")).collect();
        let sql = terms.join(&format!(" {op} "));
        assert_eq!(query(MYSQL, &sql).to_string(), sql);
    }
}

#[test]
fn trees_are_no_higher_than_the_limit() {
    for link in [" + 1", " || 1", " IS NULL", " EXCEPT SELECT 1"] {
        for dialect in [MYSQL, ORACLE] {
            let links = |count| parse(dialect, &chain("1", link, count));
            assert!(links(62).is_ok(), "{link}");
            for count in [MAX_DEPTH + 1, 20_000, 200_000] {
                assert!(
                    matches!(links(count), Err(DbError::ResourceExceeded(_))),
                    "{link} {count}"
                );
            }
        }
    }
    for (open, close) in [
        ("(", ")"),
        ("NOT ", ""),
        ("- ", ""),
        ("f(", ")"),
        ("(SELECT ", ")"),
    ] {
        for dialect in [MYSQL, ORACLE] {
            let sql = |n: usize| format!("SELECT {}1{}", open.repeat(n), close.repeat(n));
            assert!(parse(dialect, &sql(20)).is_ok(), "{open}");
            assert!(
                matches!(
                    parse(dialect, &sql(50_000)),
                    Err(DbError::ResourceExceeded(_))
                ),
                "{open}"
            );
        }
    }
    let joins = |count| format!("SELECT 1 FROM t{}", " JOIN t ON 1 = 1".repeat(count));
    assert!(parse(ORACLE, &joins(60)).is_ok());
    assert!(matches!(
        parse(ORACLE, &joins(MAX_DEPTH + 1)),
        Err(DbError::ResourceExceeded(_))
    ));
}

#[test]
fn printed_queries_read_back_as_the_same_tree() {
    let both = [
        "SELECT DISTINCT a.*, b c, - -1, NOT (a = 1) FROM s.t a LEFT JOIN u ON a.x = u.x",
        "SELECT CASE a WHEN 1 THEN 2 ELSE 3 END, CASE WHEN a = 1 THEN 2 END FROM t",
        "SELECT SUM(x) OVER (PARTITION BY a ORDER BY b DESC ROWS BETWEEN 1 PRECEDING AND CURRENT ROW) FROM t",
        "WITH c (n) AS (SELECT 1 FROM t) SELECT n FROM c WHERE n IN (1, 2) AND n NOT BETWEEN 1 AND 2",
        "SELECT a FROM t GROUP BY a HAVING COUNT(DISTINCT a) > 1 ORDER BY a DESC FOR UPDATE",
        "SELECT CAST(a AS DECIMAL(10,2)), EXTRACT(YEAR FROM b), TRIM(LEADING 'x' FROM c) FROM t",
        "SELECT a FROM t WHERE a LIKE 'it''s%' ESCAPE '!' OR EXISTS (SELECT 1 FROM u)",
    ];
    let oracle = [
        "SELECT q'[it's]', N'x', DATE '2024-01-01', INTERVAL '1' DAY (3) TO SECOND (2) FROM dual",
        "SELECT MAX(a) KEEP (DENSE_RANK LAST ORDER BY b NULLS FIRST), LISTAGG(a, ',') WITHIN GROUP (ORDER BY a) FROM t",
        "SELECT LEVEL, PRIOR a FROM t START WITH a = 1 CONNECT BY NOCYCLE PRIOR a = b ORDER SIBLINGS BY a",
        "SELECT JSON_VALUE(a, '$.b' RETURNING NUMBER DEFAULT 1 ON EMPTY NULL ON ERROR) FROM t",
        "SELECT * FROM (SELECT a, b FROM t) PIVOT (SUM(b) AS s FOR a IN (1 AS one, 2))",
        "SELECT * FROM t, u WHERE t.a = u.a (+) OFFSET 1 ROWS FETCH NEXT 5 PERCENT ROWS WITH TIES",
        "SELECT CAST(a AS TIMESTAMP(3) WITH LOCAL TIME ZONE), a AT TIME ZONE 'UTC' FROM t FOR UPDATE OF a, b WAIT 3",
        "SELECT x.a FROM t, XMLTABLE('/r' PASSING t.d COLUMNS a NUMBER PATH 'a', n FOR ORDINALITY) x",
    ];
    let mysql = [
        "SELECT a DIV 2, a XOR b, a <=> NULL, a REGEXP 'x', a COLLATE utf8mb4_bin FROM t",
        "SELECT GROUP_CONCAT(DISTINCT a ORDER BY b SEPARATOR ';'), INTERVAL(1, 2, 3) FROM t LIMIT 1, 2",
        "SELECT MATCH(a, b) AGAINST ('x' IN BOOLEAN MODE), CONVERT(a USING utf8mb4), _latin1 'x' FROM t",
        "SELECT TIMESTAMPDIFF(MONTH, a, b), a + INTERVAL 1 DAY_HOUR, CHAR(65 USING ascii) FROM t",
        "SELECT JSON_VALUE(a, '$.b' DEFAULT 1 ON EMPTY ERROR ON ERROR), 1 MEMBER OF ('[1]') FROM t",
        "SELECT * FROM t PARTITION (p0) USE INDEX (i) STRAIGHT_JOIN u USING (a) FOR SHARE OF t SKIP LOCKED",
        "SELECT * FROM JSON_TABLE('[]', '$[*]' COLUMNS(a INT PATH '$' DEFAULT '1' ON EMPTY)) j",
    ];
    for (dialect, list) in [
        (ORACLE, &both[..]),
        (MYSQL, &both[..]),
        (ORACLE, &oracle[..]),
        (MYSQL, &mysql[..]),
    ] {
        for sql in list {
            let first = query(dialect, sql);
            let text = first.to_string();
            assert_eq!(query(dialect, &text).to_string(), text, "{sql}");
        }
    }
}

#[test]
fn binds_are_counted_in_text_order() {
    let sql = "SELECT :b, ':x' FROM t WHERE a = :1 /* :y */";
    let mut parser = Parser::new(sql, ORACLE).unwrap();
    parser.parse_statement().unwrap();
    let binds: Vec<_> = parser
        .take_binds()
        .iter()
        .map(|bind| bind.text(sql))
        .collect();
    assert_eq!(binds, [":b", ":1"]);
}

#[test]
fn create_table_stops_before_its_partition_clause() {
    let sql = "CREATE TABLE t (a NUMBER) PARTITION BY HASH (a) ENABLE ROW MOVEMENT";
    let mut parser = Parser::new(sql, ORACLE).unwrap();
    let Statement::CreateTable(mut create) = parser.parse_statement().unwrap() else {
        panic!("a table");
    };
    assert!(parser.is_kw(Kw::Partition));
    while !parser.is_kw(Kw::Enable) {
        parser.advance();
    }
    parser.create_table_tail(&mut create).unwrap();
    parser.finish().unwrap();
    assert_eq!(create.row_movement, Some(true));
}

#[test]
fn stored_expressions_know_their_text() {
    let sql = "CREATE TABLE t (a INT DEFAULT ( 1 +  2 ) NOT NULL, CHECK ( a  > 0 ))";
    let Statement::CreateTable(create) = parse(MYSQL, sql).unwrap() else {
        panic!("a table");
    };
    let ColumnOption::Default { value, .. } = &create.columns[0].options[0].option else {
        panic!("a default");
    };
    assert_eq!(value.span.text(sql), "( 1 +  2 )");
    assert!(matches!(
        create.columns[0].options[1].option,
        ColumnOption::NotNull
    ));
    let ConstraintKind::Check(check) = &create.constraints[0].kind else {
        panic!("a check");
    };
    assert_eq!(check.span.text(sql), "a  > 0");
}

#[test]
fn only_one_statement_is_read() {
    assert!(parse(MYSQL, "SELECT 1;;").is_ok());
    for (sql, count) in [("SELECT 1; SELECT 2", 2), ("", 0), ("  -- x", 0)] {
        let error = parse(MYSQL, sql).unwrap_err().to_string();
        assert!(
            error.contains(&format!("expected one statement, parsed {count}")),
            "{error}"
        );
    }
}

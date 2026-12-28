//! The SQL of the website runs: the examples of the playground twice in a row in
//! one database, and each block of the guides in a database of its own.

use trixdb::Dialect;
use trixdb_playground::Playground;

fn clock() -> f64 {
    0.0
}

#[test]
fn every_example_runs_and_runs_again() {
    let mut playground = Playground::new().unwrap();
    let mut files: Vec<_> = std::fs::read_dir("sql")
        .unwrap()
        .map(|f| f.unwrap().path())
        .collect();
    files.sort();
    assert!(files.len() > 5);
    let mut problems = Vec::new();
    for round in 0..2 {
        for file in &files {
            let name = file.file_stem().unwrap().to_str().unwrap();
            let dialect = if name.starts_with("oracle") {
                Dialect::Oracle
            } else {
                Dialect::MySql
            };
            let done = playground.run(dialect, &std::fs::read_to_string(file).unwrap(), clock);
            let results = done["results"].as_array().unwrap();
            if std::env::var("SHOW").is_ok() && round == 0 {
                println!("== {name}");
                for r in results {
                    let sql = r["sql"].as_str().unwrap_or("").lines().next().unwrap_or("");
                    println!(
                        "{sql}\n    {}",
                        serde_json::json!([
                            r["columns"],
                            r["rows"],
                            r["affected"],
                            r["output"],
                            r["error"]
                        ])
                    );
                }
            }
            let failed: Vec<_> = results.iter().filter(|r| !r["error"].is_null()).collect();
            if name == "mysql-programs" {
                assert_eq!(failed.len(), 1);
                assert_eq!(failed[0]["error"]["text"], "Not enough left");
                assert_eq!(failed[0]["sql"], "CALL sell('lamp', 2)");
                assert_eq!(results.last(), Some(failed[0]));
            } else {
                problems.extend(failed.iter().map(|f| format!("{name}: {f}")));
            }
            if done["unsaved"] != false {
                problems.push(format!("{name} leaves changes unsaved"));
            }
        }
    }
    assert!(problems.is_empty(), "{problems:#?}");
    let shared = playground.run(
        Dialect::Oracle,
        "SELECT name, NVL(price, 0) AS price FROM products WHERE ROWNUM <= 2;",
        clock,
    );
    assert_eq!(
        shared["results"][0]["rows"].as_array().map(Vec::len),
        Some(2),
        "{shared}"
    );
    let tables = playground.tables().unwrap();
    println!("{tables}");
    let readings = tables
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "readings")
        .unwrap();
    assert_eq!(
        readings["partitions"],
        serde_json::json!(["february", "march"])
    );
}

#[test]
fn every_statement_of_the_guides_runs() {
    let mut blocks = 0;
    for file in std::fs::read_dir("../../docs").unwrap() {
        let path = file.unwrap().path();
        let text = std::fs::read_to_string(&path)
            .unwrap()
            .replace("\r\n", "\n");
        for block in text.split("```sql ").skip(1) {
            let (dialect, sql) = block.split_once('\n').unwrap();
            let dialect = match dialect {
                "mysql" => Dialect::MySql,
                "oracle" => Dialect::Oracle,
                other => panic!("{path:?}: what is {other}?"),
            };
            let sql = sql.split("\n```").next().unwrap();
            let done = Playground::new().unwrap().run(dialect, sql, clock);
            for result in done["results"].as_array().unwrap() {
                assert!(result["error"].is_null(), "{path:?}: {result}");
            }
            let last = &done["results"].as_array().unwrap().last().unwrap()["rows"];
            println!("{path:?} {last}");
            assert!(
                last.as_array().is_some_and(|rows| !rows.is_empty()),
                "{path:?}: {sql}"
            );
            blocks += 1;
        }
    }
    assert!(blocks > 8, "found {blocks}");
}

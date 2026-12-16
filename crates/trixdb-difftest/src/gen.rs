//! Seeded workload generator for both dialects. Cases carry no golden: a
//! reference decides when one is present, otherwise only cross-target
//! consistency is checked.
//!
//! Two seed spaces that cannot overlap. The development space and the
//! held-out space draw from differently keyed streams *and* differ in
//! content: another schema (three tables, quoted mixed-case names), a
//! disjoint set of statement shapes, other value ranges and other words.
//! A held-out seed therefore never reproduces a development case, whatever
//! its number, and nothing tuned against the development shapes covers
//! the held-out ones. Do not use the held-out set while developing a feature.

#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use crate::case::{Bind, Case, Expect, Group, Step};
use crate::observe::Dialect;

/// Stream keys, one per space.
const DEV_KEY: u64 = 0x6465_7665_6c6f_7021;
const HOLDOUT_KEY: u64 = 0x686f_6c64_6f75_7421;

struct Rng(u64);

impl Rng {
    /// SplitMix64 over the space key: nearby seeds give unrelated streams.
    fn new(seed: u64, holdout: bool) -> Self {
        let mut z = seed ^ if holdout { HOLDOUT_KEY } else { DEV_KEY };
        z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        Self((z ^ (z >> 31)) | 1)
    }
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len() as u64) as usize]
    }
}

/// Dialect spellings of the constructs the shapes use.
struct Dia {
    mysql: bool,
}

impl Dia {
    fn int(&self) -> &'static str {
        if self.mysql { "INT" } else { "NUMBER" }
    }
    fn varchar(&self) -> &'static str {
        if self.mysql {
            "VARCHAR(20)"
        } else {
            "VARCHAR2(20)"
        }
    }
    fn nvl(&self) -> &'static str {
        if self.mysql { "IFNULL" } else { "NVL" }
    }
    fn minus(&self) -> &'static str {
        if self.mysql { "EXCEPT" } else { "MINUS" }
    }
    /// A deterministic null order for `col`: MySQL has no NULLS FIRST/LAST.
    fn order(&self, col: &str, dir: &str, nulls: &str) -> String {
        if self.mysql {
            match nulls {
                " NULLS FIRST" => format!("{col} IS NOT NULL, {col} {dir}"),
                " NULLS LAST" => format!("{col} IS NULL, {col} {dir}"),
                _ => format!("{col} {dir}"),
            }
        } else {
            format!("{col} {dir}{nulls}")
        }
    }
    fn quote(&self, name: &str) -> String {
        if self.mysql {
            format!("`{name}`")
        } else {
            format!("\"{name}\"")
        }
    }
    fn first_rows(&self, inner: &str, n: u64) -> String {
        if self.mysql {
            format!("SELECT x FROM ({inner}) q LIMIT {n}")
        } else {
            format!("SELECT x FROM ({inner}) WHERE ROWNUM <= {n}")
        }
    }
}

/// Table and column names. Development uses plain lower-case names; the
/// held-out space uses quoted mixed-case names with spaces.
struct Names {
    fact: String,
    dim: String,
    tag: String,
    id: String,
    key: String,
    value: String,
    text: String,
    weight: String,
    label: String,
}

fn names(d: &Dia, holdout: bool) -> Names {
    let n = |plain: &str, quoted: &str| {
        if holdout {
            d.quote(quoted)
        } else {
            plain.to_string()
        }
    };
    Names {
        fact: n("gen_fact", "Order Lines"),
        dim: n("gen_dim", "Ware House"),
        tag: n("gen_tag", "Line Tags"),
        id: n("id", "LineNo"),
        key: n("k", "Site"),
        value: n("v", "Qty"),
        text: n("s", "Note"),
        weight: n("w", "Rank"),
        label: n("t", "Label"),
    }
}

fn nullable(rng: &mut Rng, value: String) -> String {
    if rng.below(5) == 0 {
        "NULL".into()
    } else {
        value
    }
}

/// Shape tags, one per statement template, per space. The two lists are
/// disjoint by construction (see the tests).
pub const DEV_SHAPES: [&str; 12] = [
    "dev:order-by",
    "dev:group-agg",
    "dev:outer-join-old",
    "dev:left-join",
    "dev:set-op",
    "dev:in-subquery",
    "dev:window",
    "dev:distinct",
    "dev:cte",
    "dev:first-rows",
    "dev:binds",
    "dev:update-delete",
];
pub const HOLDOUT_SHAPES: [&str; 12] = [
    "holdout:having",
    "holdout:exists",
    "holdout:case",
    "holdout:self-join",
    "holdout:coalesce",
    "holdout:scalar-subquery",
    "holdout:derived-agg",
    "holdout:update-in",
    "holdout:insert-select",
    "holdout:delete-not-exists",
    "holdout:two-key-group",
    "holdout:like-in-list",
];

struct Built {
    #[allow(dead_code)]
    tag: &'static str,
    case: Case,
}

fn case(name: String, sql: String) -> Case {
    Case {
        name,
        setup: Vec::new(),
        binds: Vec::new(),
        sql,
        expect: Expect::Differential,
        ordered: None,
        order_keys: None,
        clock: Vec::new(),
        verify: None,
        skip: false,
    }
}

fn dev(d: &Dia, rng: &mut Rng, n: &Names, seed: u64, count: usize) -> (Vec<String>, Vec<Built>) {
    let (f, dm, id, k, v, s, w) = (&n.fact, &n.dim, &n.id, &n.key, &n.value, &n.text, &n.weight);
    let mut fixtures = vec![
        format!(
            "CREATE TABLE {f} ({id} {i} PRIMARY KEY, {k} {i}, {v} {i}, {s} {t})",
            i = d.int(),
            t = d.varchar()
        ),
        format!("CREATE TABLE {dm} ({k} {i}, {w} {i})", i = d.int()),
    ];
    let words = ["'a'", "'b'", "'B'", "'aa'", "''", "' a'"];
    for row in 1..=40 {
        // Skew: half the rows share one join key.
        let key = if rng.below(2) == 0 { 1 } else { rng.below(8) };
        let key = nullable(rng, key.to_string());
        let value = rng.below(21) as i64 - 10;
        let value = nullable(rng, value.to_string());
        let word = rng.pick(&words).to_string();
        let word = nullable(rng, word);
        fixtures.push(format!(
            "INSERT INTO {f} VALUES ({row}, {key}, {value}, {word})"
        ));
    }
    for _ in 0..10 {
        let key = rng.below(8).to_string();
        let key = nullable(rng, key);
        let weight = rng.below(5).to_string();
        let weight = nullable(rng, weight);
        fixtures.push(format!("INSERT INTO {dm} VALUES ({key}, {weight})"));
    }
    let cases = (0..count)
        .map(|i| {
            let op = rng.pick(&["=", "<>", "<", "<=", ">", ">="]);
            let c = rng.below(8);
            let dir = rng.pick(&["ASC", "DESC"]);
            let nulls = rng.pick(&["", " NULLS FIRST", " NULLS LAST"]);
            let order_v = d.order(v, dir, nulls);
            let pred = match rng.below(5) {
                0 => format!("{v} {op} {c}"),
                1 => format!("{k} IS NOT NULL AND {v} {op} {c}"),
                2 => format!("{k} IN (1, {c}) OR {s} IS NULL"),
                3 => format!("{v} BETWEEN -{c} AND {c}"),
                _ => format!("NOT ({s} = 'a' OR {v} {op} {c})"),
            };
            let mut binds = Vec::new();
            let mut setup: Vec<Step> = Vec::new();
            let shape = rng.below(12) as usize;
            let mut sql = match shape {
                0 => format!("SELECT {id}, {k}, {v}, {s} FROM {f} WHERE {pred} ORDER BY {order_v}, {id}"),
                1 => format!("SELECT {k}, COUNT(*), COUNT({v}), SUM({v}), MIN({s}), MAX({v}) FROM {f} WHERE {pred} GROUP BY {k}"),
                2 if d.mysql => format!("SELECT a.{id}, b.{w} FROM {f} a LEFT JOIN {dm} b ON a.{k} = b.{k} WHERE a.{v} {op} {c}"),
                2 => format!("SELECT a.{id}, b.{w} FROM {f} a, {dm} b WHERE a.{k} = b.{k} (+) AND a.{v} {op} {c}"),
                3 => format!("SELECT a.{id}, b.{w} FROM {f} a LEFT JOIN {dm} b ON a.{k} = b.{k} AND b.{w} > {}", c % 5),
                4 => {
                    let set = rng.pick(&["UNION", "UNION ALL", d.minus(), "INTERSECT"]);
                    format!("SELECT {k} FROM {f} {set} SELECT {k} FROM {dm}")
                }
                5 => format!("SELECT {id} FROM {f} WHERE {k} {} (SELECT {k} FROM {dm} WHERE {w} {op} {})", rng.pick(&["IN", "NOT IN"]), c % 5),
                6 => format!(
                    "SELECT {id}, ROW_NUMBER() OVER (PARTITION BY {k} ORDER BY {order_v}, {id}), RANK() OVER (ORDER BY {order_v}), DENSE_RANK() OVER (ORDER BY {k}) FROM {f}"
                ),
                7 => format!("SELECT DISTINCT {v}, {s} FROM {f} WHERE {pred}"),
                8 => format!("WITH q AS (SELECT {k} AS g, SUM({v}) AS t FROM {f} GROUP BY {k}) SELECT g, t FROM q WHERE t IS NOT NULL ORDER BY t {dir}, g"),
                9 => d.first_rows(&format!("SELECT {id} AS x FROM {f} ORDER BY {order_v}, {id}"), c.max(1)),
                10 => {
                    binds = vec![Bind::Int(c as i64), Bind::Null];
                    let p = if d.mysql { ("?", "?") } else { (":1", ":2") };
                    format!("SELECT {id}, {}({s}, '-') FROM {f} WHERE {v} {op} {} OR {k} = {}", d.nvl(), p.0, p.1)
                }
                _ => {
                    setup.push(Step::Run(format!("UPDATE {f} SET {v} = {}({v}, 0) + {c} WHERE {pred}", d.nvl())));
                    format!("DELETE FROM {f} WHERE {v} {op} {c}")
                }
            };
            let mut ordered = None;
            if i % 7 == 0 && sql.starts_with("SELECT") && !sql.contains("ORDER BY") && !sql.contains("LIMIT") {
                sql.push_str(" ORDER BY 1");
                // Ties make ORDER BY 1 non-total: compare as multisets then.
                ordered = Some(false);
            }
            let mut c = case(format!("s{seed}_{i}"), sql);
            c.setup = setup;
            c.binds = binds;
            c.ordered = ordered;
            Built { tag: DEV_SHAPES[shape], case: c }
        })
        .collect();
    (fixtures, cases)
}

fn holdout(
    d: &Dia,
    rng: &mut Rng,
    n: &Names,
    seed: u64,
    count: usize,
) -> (Vec<String>, Vec<Built>) {
    let (f, dm, tg, id, k, v, s, w, t) = (
        &n.fact, &n.dim, &n.tag, &n.id, &n.key, &n.value, &n.text, &n.weight, &n.label,
    );
    let (i, vc) = (d.int(), d.varchar());
    let mut fixtures = vec![
        format!("CREATE TABLE {f} ({id} {i} PRIMARY KEY, {k} {i}, {v} {i}, {s} {vc})"),
        format!("CREATE TABLE {dm} ({k} {i}, {w} {i})"),
        format!("CREATE TABLE {tg} ({id} {i}, {t} {vc})"),
    ];
    // Other value ranges (100..140) and other words than the development space.
    let words = ["'x'", "'Y'", "'xy'", "'  z'", "''", "'zz'"];
    for row in 1..=36 {
        let key = 20 + rng.below(6);
        let key = nullable(rng, key.to_string());
        let value = 100 + rng.below(41);
        let value = nullable(rng, value.to_string());
        let word = rng.pick(&words).to_string();
        let word = nullable(rng, word);
        fixtures.push(format!(
            "INSERT INTO {f} VALUES ({row}, {key}, {value}, {word})"
        ));
    }
    for _ in 0..8 {
        let key = (20 + rng.below(6)).to_string();
        let key = nullable(rng, key);
        let weight = (50 + rng.below(9)).to_string();
        let weight = nullable(rng, weight);
        fixtures.push(format!("INSERT INTO {dm} VALUES ({key}, {weight})"));
    }
    for row in (1..=36).step_by(3) {
        fixtures.push(format!(
            "INSERT INTO {tg} VALUES ({row}, {})",
            rng.pick(&["'red'", "'green'", "'Blue'"])
        ));
    }
    let cases = (0..count)
        .map(|n_case| {
            let op = rng.pick(&["=", "<>", "<", "<=", ">", ">="]);
            let c = 100 + rng.below(41);
            let small = 50 + rng.below(9);
            let shape = rng.below(12) as usize;
            let mut setup: Vec<Step> = Vec::new();
            let sql = match shape {
                0 => format!("SELECT {k}, COUNT(*) FROM {f} WHERE {v} {op} {c} GROUP BY {k} HAVING COUNT(*) > {}", rng.below(3)),
                1 => format!("SELECT {id} FROM {f} x WHERE EXISTS (SELECT 1 FROM {dm} d WHERE d.{k} = x.{k} AND d.{w} {op} {small})"),
                2 => format!("SELECT {id}, CASE WHEN {v} {op} {c} THEN 'hi' WHEN {v} IS NULL THEN 'nil' ELSE 'lo' END FROM {f}"),
                3 => format!("SELECT a.{id}, b.{id} FROM {f} a JOIN {f} b ON a.{k} = b.{k} AND a.{id} < b.{id} WHERE a.{v} {op} {c}"),
                4 => format!("SELECT {id}, COALESCE({v}, 0) * {} FROM {f}", rng.below(4) + 2),
                5 => format!("SELECT {id}, (SELECT MAX({w}) FROM {dm} d WHERE d.{k} = {f}.{k}) FROM {f}"),
                6 => format!("SELECT q.{k}, q.n FROM (SELECT {k}, COUNT(*) AS n FROM {f} GROUP BY {k}) q WHERE q.n > {}", rng.below(4)),
                7 => format!("UPDATE {f} SET {v} = {v} + {} WHERE {k} IN (SELECT {k} FROM {dm} WHERE {w} {op} {small})", rng.below(9) + 1),
                8 => format!("INSERT INTO {f} SELECT {id} + 1000, {k}, {v}, {s} FROM {f} WHERE {v} {op} {c}"),
                9 => format!("DELETE FROM {f} WHERE NOT EXISTS (SELECT 1 FROM {tg} g WHERE g.{id} = {f}.{id}) AND {v} {op} {c}"),
                10 => format!("SELECT {k}, {s}, COUNT(*), MAX({v}) FROM {f} GROUP BY {k}, {s}"),
                _ => format!("SELECT {id}, {s} FROM {f} WHERE {s} LIKE '{}%' OR {k} IN ({}, {})", rng.pick(&["x", "z", "Y"]), 20 + rng.below(6), 20 + rng.below(6)),
            };
            if shape == 7 || shape == 8 || shape == 9 {
                setup.push(Step::Run(format!("UPDATE {tg} SET {t} = 'amber' WHERE {id} < {}", rng.below(12) + 1)));
            }
            let mut cs = case(format!("h{seed}_{n_case}"), sql);
            cs.setup = setup;
            // Shapes without an ORDER BY compare as multisets by default.
            Built { tag: HOLDOUT_SHAPES[shape], case: cs }
        })
        .collect();
    (fixtures, cases)
}

/// The tagged cases of a seed (tags name the statement shape, for the tests
/// and the report).
fn build(dialect: Dialect, seed: u64, count: usize, is_holdout: bool) -> (Vec<String>, Vec<Built>) {
    let d = Dia {
        mysql: dialect.is_mysql(),
    };
    let nm = names(&d, is_holdout);
    let mut rng = Rng::new(seed, is_holdout);
    if is_holdout {
        holdout(&d, &mut rng, &nm, seed, count)
    } else {
        dev(&d, &mut rng, &nm, seed, count)
    }
}

/// A generated workload for `dialect`. The group name carries the space and
/// the seed, so the report names exactly what to re-run.
pub fn generate(dialect: Dialect, seed: u64, count: usize, is_holdout: bool) -> Group {
    let (fixtures, cases) = build(dialect, seed, count, is_holdout);
    Group {
        name: format!(
            "{}_{seed}",
            if is_holdout { "holdout" } else { "generated" }
        ),
        fixtures,
        cases: cases.into_iter().map(|b| b.case).collect(),
    }
}

/// The CLI words that reproduce a generated group, from its name.
pub fn reproduce(group_name: &str) -> Option<String> {
    let (space, seed) = group_name.rsplit_once('_')?;
    let flag = match space {
        "generated" => "--generate",
        "holdout" => "--holdout",
        _ => return None,
    };
    seed.parse::<u64>().ok().map(|s| format!("{flag} {s}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn tags(dialect: Dialect, seed: u64, holdout: bool) -> BTreeSet<&'static str> {
        build(dialect, seed, 120, holdout)
            .1
            .iter()
            .map(|b| b.tag)
            .collect()
    }

    #[test]
    fn generation_is_deterministic_per_seed_dialect_and_space() {
        for dialect in [Dialect::Oracle, Dialect::Mysql] {
            for holdout in [false, true] {
                let a = generate(dialect, 7, 30, holdout);
                let b = generate(dialect, 7, 30, holdout);
                let c = generate(dialect, 8, 30, holdout);
                let text = |g: &Group| {
                    format!(
                        "{:?}|{:?}",
                        g.fixtures,
                        g.cases.iter().map(|c| &c.sql).collect::<Vec<_>>()
                    )
                };
                assert_eq!(text(&a), text(&b));
                assert_ne!(text(&a), text(&c));
            }
        }
    }

    #[test]
    fn the_spaces_share_no_shape_name_value_or_stream() {
        assert!(DEV_SHAPES.iter().all(|t| !HOLDOUT_SHAPES.contains(t)));
        for dialect in [Dialect::Oracle, Dialect::Mysql] {
            for seed in 0..40 {
                let (dev_tags, hold_tags) = (tags(dialect, seed, false), tags(dialect, seed, true));
                assert!(dev_tags.is_disjoint(&hold_tags), "seed {seed}");
                assert!(
                    dev_tags.iter().all(|t| t.starts_with("dev:"))
                        && hold_tags.iter().all(|t| t.starts_with("holdout:"))
                );
                // The same number gives unrelated workloads.
                let (d, h) = (
                    generate(dialect, seed, 10, false),
                    generate(dialect, seed, 10, true),
                );
                assert!(
                    d.cases
                        .iter()
                        .all(|a| h.cases.iter().all(|b| a.sql != b.sql)),
                    "seed {seed}"
                );
                assert!(d.fixtures.iter().all(|a| !h.fixtures.contains(a)));
            }
        }
        // Different value domains: held-out data never uses a development literal.
        let (d, h) = (
            generate(Dialect::Oracle, 3, 1, false),
            generate(Dialect::Oracle, 3, 1, true),
        );
        let in_range = |g: &Group, lo: i64, hi: i64| {
            g.fixtures
                .iter()
                .filter(|f| f.starts_with("INSERT INTO gen_fact") || f.contains("Order Lines"))
                .all(|f| {
                    let body = f.split_once("VALUES (").map_or("", |x| x.1);
                    body.split(',').skip(2).take(1).all(|v| {
                        v.trim() == "NULL"
                            || v.trim()
                                .parse::<i64>()
                                .is_ok_and(|n| (lo..=hi).contains(&n))
                    })
                })
        };
        assert!(in_range(&d, -10, 10) && in_range(&h, 100, 140));
    }

    #[test]
    fn every_shape_of_both_spaces_is_reachable_in_both_dialects() {
        for dialect in [Dialect::Oracle, Dialect::Mysql] {
            let dev: BTreeSet<_> = (0..20).flat_map(|s| tags(dialect, s, false)).collect();
            let hold: BTreeSet<_> = (0..20).flat_map(|s| tags(dialect, s, true)).collect();
            assert_eq!(dev.len(), DEV_SHAPES.len());
            assert_eq!(hold.len(), HOLDOUT_SHAPES.len());
        }
    }

    #[test]
    fn mysql_workloads_use_no_oracle_only_syntax() {
        let number = regex::Regex::new(r"\bNUMBER\b").unwrap();
        for holdout in [false, true] {
            for seed in 0..20 {
                let g = generate(Dialect::Mysql, seed, 60, holdout);
                let mut all: Vec<&str> = g.fixtures.iter().map(String::as_str).collect();
                all.extend(g.cases.iter().map(|c| c.sql.as_str()));
                all.extend(g.cases.iter().flat_map(|c| {
                    c.setup.iter().map(|s| match s {
                        Step::Run(s) | Step::Tolerated(s) | Step::Concurrent(s) | Step::Hold(s) => {
                            s.as_str()
                        }
                    })
                }));
                for sql in all {
                    assert!(!number.is_match(sql), "NUMBER in {sql}");
                    for banned in [
                        "VARCHAR2",
                        "NVL(",
                        "ROWNUM",
                        "MINUS",
                        "NULLS FIRST",
                        "NULLS LAST",
                        "(+)",
                        ":1",
                        "\"",
                    ] {
                        assert!(!sql.contains(banned), "{banned} in {sql}");
                    }
                }
            }
        }
    }

    #[test]
    fn groups_name_what_reproduces_them() {
        assert_eq!(
            reproduce(&generate(Dialect::Oracle, 41, 1, false).name).unwrap(),
            "--generate 41"
        );
        assert_eq!(
            reproduce(&generate(Dialect::Mysql, 9, 1, true).name).unwrap(),
            "--holdout 9"
        );
        assert!(reproduce("hr_schema").is_none());
    }
}

//! Seeded workload generator. Cases carry no golden: Oracle decides when it is
//! available, otherwise only cross-target consistency is checked.
//!
//! The held-out set uses a different schema (quoted mixed-case names, another
//! value skew) and must not be used while developing a feature.

use crate::case::{Bind, Case, Expect, Group, Step};

struct Rng(u64);

impl Rng {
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

struct Names {
    fact: &'static str,
    dim: &'static str,
    id: &'static str,
    key: &'static str,
    value: &'static str,
    text: &'static str,
    weight: &'static str,
}

const DEV: Names = Names {
    fact: "gen_fact",
    dim: "gen_dim",
    id: "id",
    key: "k",
    value: "v",
    text: "s",
    weight: "w",
};

const HOLDOUT: Names = Names {
    fact: "\"Order Lines\"",
    dim: "\"Ware House\"",
    id: "\"LineNo\"",
    key: "\"Site\"",
    value: "\"Qty\"",
    text: "\"Note\"",
    weight: "\"Rank\"",
};

fn nullable(rng: &mut Rng, value: String) -> String {
    if rng.below(5) == 0 { "NULL".into() } else { value }
}

pub fn generate(seed: u64, count: usize, holdout: bool) -> Group {
    let n = if holdout { HOLDOUT } else { DEV };
    let Names {
        fact: f,
        dim: d,
        id,
        key: k,
        value: v,
        text: s,
        weight: w,
    } = n;
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut fixtures = vec![
        format!("CREATE TABLE {f} ({id} NUMBER PRIMARY KEY, {k} NUMBER, {v} NUMBER, {s} VARCHAR2(20))"),
        format!("CREATE TABLE {d} ({k} NUMBER, {w} NUMBER)"),
    ];
    let words = ["'a'", "'b'", "'B'", "'aa'", "''", "' a'"];
    for row in 1..=40 {
        // Skew: half the rows share one join key.
        let key = if rng.below(2) == 0 { 1 } else { rng.below(8) };
        let key = nullable(&mut rng, key.to_string());
        let value = rng.below(21) as i64 - 10;
        let value = nullable(&mut rng, value.to_string());
        let word = rng.pick(&words).to_string();
        let word = nullable(&mut rng, word);
        fixtures.push(format!("INSERT INTO {f} VALUES ({row}, {key}, {value}, {word})"));
    }
    for _ in 0..10 {
        let key = rng.below(8).to_string();
        let key = nullable(&mut rng, key);
        let weight = rng.below(5).to_string();
        let weight = nullable(&mut rng, weight);
        fixtures.push(format!("INSERT INTO {d} VALUES ({key}, {weight})"));
    }

    let cases = (0..count)
        .map(|i| {
            let op = rng.pick(&["=", "<>", "<", "<=", ">", ">="]);
            let c = rng.below(8);
            let dir = rng.pick(&["ASC", "DESC"]);
            let nulls = rng.pick(&["", " NULLS FIRST", " NULLS LAST"]);
            let pred = match rng.below(5) {
                0 => format!("{v} {op} {c}"),
                1 => format!("{k} IS NOT NULL AND {v} {op} {c}"),
                2 => format!("{k} IN (1, {c}) OR {s} IS NULL"),
                3 => format!("{v} BETWEEN -{c} AND {c}"),
                _ => format!("NOT ({s} = 'a' OR {v} {op} {c})"),
            };
            let mut binds = Vec::new();
            let mut setup: Vec<Step> = Vec::new();
            let mut sql = match rng.below(12) {
                0 => format!("SELECT {id}, {k}, {v}, {s} FROM {f} WHERE {pred} ORDER BY {v} {dir}{nulls}, {id}"),
                1 => format!("SELECT {k}, COUNT(*), COUNT({v}), SUM({v}), MIN({s}), MAX({v}) FROM {f} WHERE {pred} GROUP BY {k}"),
                2 => format!("SELECT a.{id}, b.{w} FROM {f} a, {d} b WHERE a.{k} = b.{k} (+) AND a.{v} {op} {c}"),
                3 => format!("SELECT a.{id}, b.{w} FROM {f} a LEFT JOIN {d} b ON a.{k} = b.{k} AND b.{w} > {}", c % 5),
                4 => format!("SELECT {k} FROM {f} {} SELECT {k} FROM {d}", rng.pick(&["UNION", "UNION ALL", "MINUS", "INTERSECT"])),
                5 => format!("SELECT {id} FROM {f} WHERE {k} {} (SELECT {k} FROM {d} WHERE {w} {op} {})", rng.pick(&["IN", "NOT IN"]), c % 5),
                6 => format!("SELECT {id}, ROW_NUMBER() OVER (PARTITION BY {k} ORDER BY {v}{nulls}, {id}), RANK() OVER (ORDER BY {v} {dir}), DENSE_RANK() OVER (ORDER BY {k}) FROM {f}"),
                7 => format!("SELECT DISTINCT {v}, {s} FROM {f} WHERE {pred}"),
                8 => format!("WITH q AS (SELECT {k} AS g, SUM({v}) AS t FROM {f} GROUP BY {k}) SELECT g, t FROM q WHERE t IS NOT NULL ORDER BY t {dir}, g"),
                9 => format!("SELECT x, ROWNUM FROM (SELECT {id} AS x FROM {f} ORDER BY {v} {dir}{nulls}, {id}) WHERE ROWNUM <= {c}"),
                10 => {
                    binds = vec![Bind::Int(c as i64), Bind::Null];
                    format!("SELECT {id}, NVL({s}, '-') FROM {f} WHERE {v} {op} :1 OR {k} = :2")
                }
                _ => {
                    setup.push(Step::Run(format!("UPDATE {f} SET {v} = NVL({v}, 0) + {c} WHERE {pred}")));
                    format!("DELETE FROM {f} WHERE {v} {op} {c}")
                }
            };
            if i % 7 == 0 && sql.starts_with("SELECT") && !sql.contains("ORDER BY") {
                sql.push_str(" ORDER BY 1");
            }
            Case {
                name: format!("s{seed}_{i}"),
                setup,
                binds,
                sql,
                expect: Expect::Differential,
                // Ties make ORDER BY 1 non-total: compare as multisets then.
                ordered: (i % 7 == 0).then_some(false),
                order_keys: None,
                clock: Vec::new(),
                verify: None,
                skip: false,
            }
        })
        .collect();
    Group {
        name: if holdout { "holdout" } else { "generated" }.into(),
        fixtures,
        cases,
    }
}

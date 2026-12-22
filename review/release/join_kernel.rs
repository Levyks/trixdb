// Diagnostic fragment included by join_lab.py in a temporary copy of cost.rs.
// Only for the fixture's nonnull, ascending, single signed INTEGER keys.
fn ordered(tx: &Transaction, lp: &[u8], rp: &[u8], branch: i64) -> i64 {
    let mut lo = lp.to_vec();
    lo.extend(codec::encode_key_component(&Int64(branch), false));
    let hi = codec::prefix_successor(&lo).unwrap();
    let mut ids = Vec::<[u8; 9]>::with_capacity(64);
    tx.scan_visit(0, &lo, &hi, &mut |k, _| {
        ids.push(k[lo.len()..].try_into().unwrap());
        Ok(Visit::Continue)
    })
    .unwrap();
    if ids.is_empty() {
        return 0;
    }
    let mut first = rp.to_vec();
    first.extend_from_slice(&ids[0]);
    let mut last = rp.to_vec();
    last.extend_from_slice(ids.last().unwrap());
    let end = codec::prefix_successor(&last).unwrap();
    let mut pos = 0;
    let mut count = 0;
    tx.scan_visit(0, &first, &end, &mut |k, _| {
        let join_id: &[u8; 9] = k[rp.len()..rp.len() + 9].try_into().unwrap();
        while ids[pos] < *join_id {
            pos += 1;
            if pos == ids.len() {
                return Ok(Visit::Stop);
            }
        }
        if ids[pos] == *join_id {
            count += 1;
        }
        Ok(Visit::Continue)
    })
    .unwrap();
    count
}

fn sqlite_plan() {
    let conn = rusqlite::Connection::open_in_memory().unwrap();
    for sql in setup_sql() {
        conn.execute_batch(sql).unwrap();
    }
    let mut plan = conn.prepare(&format!("EXPLAIN QUERY PLAN {JOIN}")).unwrap();
    println!("SQLite {}", rusqlite::version());
    for detail in plan.query_map([0], |r| r.get::<_, String>(3)).unwrap() {
        println!("{}", detail.unwrap());
    }
}

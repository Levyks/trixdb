#!/usr/bin/env python3
"""Endgame comparison: real Oracle in Docker, via python-oracledb thin,
running the same logical workloads as endgame_trixdb.rs runs in-process
against trixdb file mode. Emits one JSON document with the same schema.

Env:
  ENDGAME_DSN          host:port/service  (default 127.0.0.1:11521/FREEPDB1)
  ENDGAME_USER / ENDGAME_PASSWORD         (default bench / bench)
  ENDGAME_ITERS        latency iterations   (default 2000)
  ENDGAME_HEAVY_ITERS  throughput iterations(default 30)
  ENDGAME_BIG_ROWS     rows in bench_big    (default 100000)
  ENDGAME_OUT          write JSON here      (default stdout)
"""
import json
import os
import statistics
import time

import oracledb

DSN = os.environ.get("ENDGAME_DSN", "127.0.0.1:11521/FREEPDB1")
USER = os.environ.get("ENDGAME_USER", "bench")
PASSWORD = os.environ.get("ENDGAME_PASSWORD", "bench")
LIGHT = int(os.environ.get("ENDGAME_ITERS", "2000"))
HEAVY = int(os.environ.get("ENDGAME_HEAVY_ITERS", "30"))
BIG_ROWS = int(os.environ.get("ENDGAME_BIG_ROWS", "100000"))
SMALL_ROWS = 5000
OUT = os.environ.get("ENDGAME_OUT")


def connect():
    conn = oracledb.connect(user=USER, password=PASSWORD, dsn=DSN)
    cur = conn.cursor()
    cur.arraysize = 1000
    cur.prefetchrows = 1000
    return conn, cur


def stats_json(op, samples):
    if not samples:
        return None
    ordered = sorted(samples)
    total = sum(ordered)
    n = len(ordered)
    mean = total // n
    p50 = ordered[n // 2]
    p95 = ordered[(n * 95) // 100]
    ops = n * 1_000_000.0 / total if total else 0.0
    return (op, {
        "iterations": n,
        "mean_us": mean,
        "p50_us": p50,
        "p95_us": p95,
        "ops_per_sec": round(ops, 1),
    })


def main():
    conn, cur = connect()

    # ---- schema: drop leftovers from a previous run, then create ----
    for table in ("bench_small", "bench_big", "bench_scratch"):
        try:
            cur.execute(f"DROP TABLE {table} PURGE")
        except oracledb.DatabaseError:
            pass
    for table in ("bench_small", "bench_big", "bench_scratch"):
        cur.execute(
            f"CREATE TABLE {table} (id NUMBER PRIMARY KEY, amount NUMBER, label VARCHAR2(40))"
        )
    conn.commit()

    # ---- seed bench_small ----
    started = time.monotonic()
    base = 1
    while base <= SMALL_ROWS:
        count = min(500, SMALL_ROWS - base + 1)
        rows = [
            (base + j, (base + j) % 5000 * 733, f"label-{(base + j) % 997}")
            for j in range(count)
        ]
        cur.executemany("INSERT INTO bench_small VALUES (:1, :2, :3)", rows)
        conn.commit()
        base += 500
    print(f"seeded bench_small in {time.monotonic() - started:.2f}s")

    # ---- seed bench_big ----
    started = time.monotonic()
    base = 1
    while base <= BIG_ROWS:
        count = min(1000, BIG_ROWS - base + 1)
        rows = [
            (base + j, (base + j) % 5000 * 733, f"big-label-{(base + j) % 997}")
            for j in range(count)
        ]
        cur.executemany("INSERT INTO bench_big VALUES (:1, :2, :3)", rows)
        conn.commit()
        base += 1000
    print(f"seeded bench_big ({BIG_ROWS} rows) in {time.monotonic() - started:.2f}s")

    ops = {}

    def time_op(name, iterations, warmup, fn):
        samples = []
        for i in range(iterations + warmup):
            started = time.perf_counter_ns()
            fn(i)
            if i >= warmup:
                samples.append((time.perf_counter_ns() - started) // 1000)
        result = stats_json(name, samples)
        if result:
            ops[result[0]] = result[1]

    # ---- latency: point select by pk ----
    def point_select(i):
        key = (i * 37) % SMALL_ROWS + 1
        cur.execute(
            "SELECT amount, label FROM bench_small WHERE id = :1", [key]
        )
        rows = cur.fetchall()
        assert len(rows) == 1, f"point select missed key {key}"

    time_op("point_select", LIGHT, 200, point_select)

    # ---- latency: single-row insert + commit ----
    state = {"scratch": 10_000_000}

    def point_insert(i):
        state["scratch"] += 1
        cur.execute(
            "INSERT INTO bench_scratch VALUES (:1, :2, :3)",
            [state["scratch"], 4242, "scratch"],
        )
        conn.commit()

    time_op("point_insert_commit", LIGHT, 200, point_insert)

    # ---- latency: point update + commit ----
    def point_update(i):
        key = (i * 53) % SMALL_ROWS + 1
        cur.execute(
            "UPDATE bench_small SET amount = amount + 1 WHERE id = :1", [key]
        )
        conn.commit()

    time_op("point_update_commit", LIGHT, 200, point_update)

    # ---- throughput: bulk insert rows/sec ----
    samples = []
    rows_total = 0
    for i in range(HEAVY + 3):
        batch = [
            (state["scratch"] + j + 1, 101, "bulk") for j in range(1000)
        ]
        state["scratch"] += 1000
        started = time.perf_counter_ns()
        cur.executemany(
            "INSERT INTO bench_scratch VALUES (:1, :2, :3)", batch
        )
        conn.commit()
        if i >= 3:
            samples.append((time.perf_counter_ns() - started) // 1000)
            rows_total += 1000
    total_us = sum(samples)
    ops["bulk_insert"] = {
        "iterations": len(samples),
        "batch_rows": 1000,
        "rows_per_sec": round(rows_total * 1_000_000.0 / total_us, 1) if total_us else 0.0,
        "mean_us": total_us // max(len(samples), 1),
    }

    # ---- throughput: full scan count ----
    def full_count(_i):
        cur.execute("SELECT COUNT(*) FROM bench_big")
        rows = cur.fetchall()
        assert rows[0][0] == BIG_ROWS, "row count drifted"

    time_op("full_scan_count", HEAVY, 3, full_count)

    # ---- throughput: sum aggregate ----
    def sum_agg(_i):
        cur.execute("SELECT SUM(amount) FROM bench_big")
        rows = cur.fetchall()
        assert len(rows) == 1

    time_op("sum_aggregate", HEAVY, 3, sum_agg)

    # ---- throughput: ordered scan, first page ----
    def ordered_page(_i):
        cur.execute(
            "SELECT id, amount FROM bench_big ORDER BY id DESC FETCH FIRST 10 ROWS ONLY"
        )
        rows = cur.fetchall()
        assert len(rows) == 10

    time_op("ordered_first_page", HEAVY, 3, ordered_page)

    document = {
        "side": "oracle-docker",
        "big_rows": BIG_ROWS,
        "small_rows": SMALL_ROWS,
        "ops": ops,
    }
    text = json.dumps(document, indent=2)
    if OUT:
        with open(OUT, "w") as handle:
            handle.write(text)
    else:
        print(text)
    print("endgame oracle side complete")


if __name__ == "__main__":
    main()

"""Run via cancel.rs only. Its listener is local, ephemeral and disposable."""
import sys
import threading
import time
import oracledb

print("python-oracledb", oracledb.__version__, "thin", oracledb.is_thin_mode())
for stage, delay in [(s, d) for s in ("execute", "fetch") for d in (None, 0.05, 0.05)]:
    print(stage, "delay", delay)
    with oracledb.connect(user=sys.argv[2], password=sys.argv[3], dsn=f"127.0.0.1:{sys.argv[1]}/TRIXDB") as conn:
        conn.call_timeout = 15000
        cur = conn.cursor()
        cur.execute("SELECT 1 FROM DUAL")
        assert cur.fetchone() == (1,)
        if stage == "fetch":
            cur = conn.cursor()
            cur.arraysize = cur.prefetchrows = 1
            cur.execute("SELECT a.id FROM x a CROSS JOIN x b WHERE a.id+b.id IN (2,5000)")
            assert cur.fetchone() == (1,)
        start = time.perf_counter()

        def interrupt():
            print("calling cancel", round(time.perf_counter() - start, 4))
            conn.cancel()
            print("cancel returned", round(time.perf_counter() - start, 4))

        if delay:
            timer = threading.Timer(delay, interrupt)
            timer.start()
        try:
            if stage == "execute":
                cur.execute("SELECT COUNT(*) FROM x a CROSS JOIN x b WHERE a.id + b.id = -1")
            print("result", cur.fetchone(), round(time.perf_counter() - start, 4))
        except oracledb.Error as exc:
            print("query error", str(exc).splitlines()[0], round(time.perf_counter() - start, 4))
        if delay:
            timer.join()
        try:
            cur.execute("SELECT 2 FROM DUAL")
            print("reuse", cur.fetchone())
        except oracledb.Error as exc:
            print("reuse error", str(exc).splitlines()[0])

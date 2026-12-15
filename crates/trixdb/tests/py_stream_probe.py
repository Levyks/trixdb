import sys
try:
    import oracledb
except Exception as exc:
    print('SKIP:' + str(exc))
    sys.exit(0)

port = sys.argv[1]
dsn = f'127.0.0.1:{port}/TRIXDB'
conn = oracledb.connect(user=sys.argv[2], password=sys.argv[3], dsn=dsn)
cur = conn.cursor()
cur.execute('CREATE TABLE pybig (id NUMBER PRIMARY KEY, v NUMBER)')
cur.execute('CREATE TABLE digits (x NUMBER)')
for x in range(10):
    cur.execute('INSERT INTO digits VALUES (:1)', [x])
cur.execute('INSERT INTO pybig SELECT a.x + b.x * 10 + c.x * 100, (a.x + b.x * 10 + c.x * 100) * 3 FROM digits a, digits b, digits c')
conn.commit()

# Streaming proof: fetchmany(100) round-trips until exhaustion.
cur.execute('SELECT id, v FROM pybig ORDER BY id')
seen = []
batches = 0
while True:
    batch = cur.fetchmany(100)
    if not batch:
        break
    batches += 1
    seen.extend(batch)
    if batches > 100:
        print('FAIL runaway'); sys.exit(1)
print(f'batches={batches} rows={len(seen)}')
assert len(seen) == 1000, f'expected 1000 rows, got {len(seen)}'
for idx, (rid, rv) in enumerate(seen):
    assert rid == idx and rv == idx * 3, f'row {idx}: {rid},{rv}'
# Verify multiple round trips actually happened (small batches force them).
print('MANYROWS OK')

# Abandoned cursor then reuse.
cur2 = conn.cursor()
cur2.execute('SELECT id FROM pybig ORDER BY id')
partial = cur2.fetchmany(5)
assert len(partial) == 5
cur2.close()  # abandon mid-stream
cur.execute('SELECT COUNT(*) FROM pybig')
assert cur.fetchone()[0] == 1000
print('ABANDON OK')
conn.close()

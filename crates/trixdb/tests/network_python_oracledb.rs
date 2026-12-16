#![cfg(feature = "tns")]
#[allow(unused_imports)]
use trixdb_sql::SessionExt as _;
use std::process::Command;

#[path = "support/facade.rs"]
mod facade;

fn python_probe(port: u16, user: &str, password: &str) -> Result<String, String> {
    let script = r#"
import sys
import datetime
try:
    import oracledb
except Exception as exc:
    print('SKIP:' + str(exc))
    sys.exit(0)

dsn = f'127.0.0.1:{sys.argv[1]}/TRIXDB'
conn = oracledb.connect(user=sys.argv[2], password=sys.argv[3], dsn=dsn)
cur = conn.cursor()
cur.execute('SELECT 1 FROM DUAL')
one = cur.fetchone()
cur.execute('CREATE TABLE py_wire (id NUMBER PRIMARY KEY, name VARCHAR2(100))')
cur.execute('INSERT INTO py_wire VALUES (:1, :2)', [7, 'python'])
conn.commit()
cur.execute('SELECT name FROM py_wire WHERE id = :1', [7])
name = cur.fetchone()
cur.execute('CREATE TABLE py_types (n NUMBER(10,2), ts TIMESTAMP, f BINARY_DOUBLE, r RAW(16))')
cur.execute('INSERT INTO py_types VALUES (:1, :2, :3, :4)', [
    1234.56,
    datetime.datetime(2024, 2, 29, 13, 14, 15),
    3.5,
    bytes.fromhex('abcd'),
])
conn.commit()
cur.execute('SELECT n, ts, f, r FROM py_types')
desc = cur.description
type_row = cur.fetchone()
expected_ts = datetime.datetime(2024, 2, 29, 13, 14, 15)
if desc[0][4] != 10 or desc[0][5] != 2:
    raise RuntimeError('NUMBER(10,2) metadata mismatch: ' + repr(desc))
if type_row is None or abs(type_row[0] - 1234.56) > 0.000001 or type_row[1] != expected_ts or abs(type_row[2] - 3.5) > 0.000001 or type_row[3] != bytes.fromhex('abcd'):
    raise RuntimeError('type row mismatch: ' + repr(type_row))
cur.close()
conn.close()
print('RESULT', repr(one), repr(name), 'TYPES_OK')
"#;
    let output = Command::new("python")
        .arg("-c")
        .arg(script)
        .arg(port.to_string())
        .arg(user)
        .arg(password)
        .output()
        .map_err(|e| format!("python could not start: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if output.status.success() {
        Ok(stdout)
    } else {
        Err(format!(
            "python exited with {:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
            output.status.code()
        ))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn python_oracledb_thin_connects_and_executes() {
    let db = facade::developer_database();
    let listener = db.serve_tns("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().port();

    let output = match python_probe(
        port,
        facade::accounts::DEVELOPER,
        facade::accounts::DEVELOPER_PASSWORD,
    ) {
        Ok(output) => output,
        Err(error) => panic!("python-oracledb probe failed: {error}"),
    };
    if output.starts_with("SKIP:") {
        eprintln!("skipping python-oracledb probe: {output}");
        listener.stop().await;
        return;
    }

    assert!(
        output.contains("RESULT (1,)"),
        "unexpected probe output: {output}"
    );
    assert!(
        output.contains("('python',)"),
        "unexpected probe output: {output}"
    );
    assert!(
        output.contains("TYPES_OK"),
        "type round-trip probe failed: {output}"
    );
    listener.stop().await;
}

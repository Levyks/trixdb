"""Reference histories for MySQL record, gap and SERIALIZABLE read locks.

Requires the official mysql:8.4.13 image already present locally. Creates and
removes only its own network-isolated, tmpfs-backed container.
"""
import queue
import subprocess
import threading
import time
import uuid


def command(*args, timeout=120):
    return subprocess.run(args, text=True, capture_output=True, check=True,
                          timeout=timeout).stdout.strip()


class Client:
    def __init__(self, container):
        self.process = subprocess.Popen(
            ["docker", "exec", "-i", container, "mysql", "--batch", "--raw",
             "--unbuffered", "--skip-column-names", "--force", "-uroot"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
            text=True, bufsize=1)
        self.lines = queue.Queue()

        def collect():
            for line in self.process.stdout:
                self.lines.put(line.rstrip("\r\n"))
            self.lines.put(None)

        threading.Thread(target=collect, daemon=True).start()

    def query(self, sql, error=None):
        marker = "END_" + uuid.uuid4().hex
        self.process.stdin.write(sql + "; SELECT '" + marker + "';\n")
        self.process.stdin.flush()
        result = []
        while True:
            line = self.lines.get(timeout=30)
            if line == marker:
                break
            if line is None:
                raise RuntimeError("mysql client exited")
            result.append(line)
        errors = [line for line in result if line.startswith("ERROR")]
        if error is None and errors:
            raise AssertionError((sql, result))
        if error is not None and not any(line.startswith("ERROR " + str(error)) for line in errors):
            raise AssertionError((sql, "expected", error, result))
        return result

    def close(self):
        if self.process.poll() is None:
            self.process.stdin.close()
            self.process.wait(timeout=10)


def main():
    container = None
    clients = []
    try:
        container = command("docker", "run", "-d", "--rm", "--pull=never",
                            "--network", "none", "--tmpfs", "/var/lib/mysql:rw,size=1073741824",
                            "-e", "MYSQL_ALLOW_EMPTY_PASSWORD=yes", "mysql:8.4.13", "--skip-log-bin")
        if len(container) != 64:
            raise RuntimeError("Unexpected container ID")
        deadline = time.monotonic() + 180
        while True:
            try:
                if command("docker", "exec", container, "mysql", "-uroot", "-Nse",
                           "SELECT @@skip_networking", timeout=10) == "0":
                    break
            except (subprocess.CalledProcessError, subprocess.TimeoutExpired):
                pass
            if time.monotonic() >= deadline:
                raise TimeoutError("MySQL startup")
            time.sleep(2)
        a, b = Client(container), Client(container)
        clients.extend([a, b])
        print("reference", a.query("SELECT VERSION(), @@transaction_isolation, @@autocommit"))
        a.query("CREATE DATABASE isolation_fixture")
        for client in clients:
            client.query("USE isolation_fixture")
        a.query("CREATE TABLE t (id INT PRIMARY KEY, k INT NOT NULL UNIQUE, v INT NOT NULL, INDEX ix_v(v)) ENGINE=InnoDB")
        a.query("INSERT INTO t VALUES (1,10,1),(2,20,2),(3,40,4)")
        b.query("SET SESSION innodb_lock_wait_timeout=1")
        a.query("START TRANSACTION")
        a.query("SELECT id FROM t FORCE INDEX(k) WHERE k=10 FOR UPDATE")
        b.query("INSERT INTO t VALUES (4,11,3)")
        a.query("SELECT id FROM t FORCE INDEX(k) WHERE k=15 FOR UPDATE")
        b.query("START TRANSACTION")
        b.query("SELECT id FROM t FORCE INDEX(k) WHERE k=16 FOR UPDATE")
        b.query("ROLLBACK")
        b.query("INSERT INTO t VALUES (5,16,3)", error=1205)
        a.query("ROLLBACK")
        b.query("INSERT INTO t VALUES (5,16,3)")
        print("unique hit permits neighboring insert; exclusive gaps coexist and block inserts")
        for statement in ["UPDATE t FORCE INDEX(k) SET v=9 WHERE k BETWEEN 12 AND 14",
                          "DELETE FROM t WHERE k BETWEEN 12 AND 14"]:
            a.query("START TRANSACTION")
            a.query(statement)
            b.query("INSERT INTO t VALUES (8,13,8)", error=1205)
            a.query("ROLLBACK")
        print("empty UPDATE and DELETE ranges block inserts")
        a.query("START TRANSACTION")
        a.query("SELECT id FROM t FORCE INDEX(ix_v) WHERE v BETWEEN 1 AND 2 FOR SHARE")
        b.query("INSERT INTO t VALUES (6,60,2)", error=1205)
        b.query("UPDATE t SET v=1 WHERE id=3", error=1205)
        a.query("ROLLBACK")
        b.query("UPDATE t SET v=1 WHERE id=3")
        print("secondary range blocks insert and key move, releases on rollback")
        a.query("SET SESSION TRANSACTION ISOLATION LEVEL SERIALIZABLE")
        a.query("SELECT id FROM t WHERE id=1")
        b.query("UPDATE t SET v=5 WHERE id=1")
        a.query("START TRANSACTION")
        a.query("SELECT COUNT(*) FROM t WHERE id BETWEEN 1 AND 2")
        b.query("UPDATE t SET v=6 WHERE id=1", error=1205)
        b.query("INSERT INTO t VALUES (7,70,7)")
        a.query("ROLLBACK")
        b.query("UPDATE t SET v=6 WHERE id=1")
        print("serializable autocommit read is nonlocking; explicit aggregate locks rows")
    finally:
        try:
            for client in clients:
                client.close()
        finally:
            if container and len(container) == 64:
                command("docker", "stop", "--time", "5", container)


if __name__ == "__main__":
    main()

"""Compare stale literal writes and atomic increments on a disposable MySQL 8.4."""

import subprocess, threading, queue, time, uuid

def run(*args, timeout=120):
    return subprocess.run(args, text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                          timeout=timeout, check=True).stdout.strip()

class Client:
    def __init__(self, container):
        self.p = subprocess.Popen(["docker", "exec", "-i", container, "mysql", "--batch",
            "--raw", "--unbuffered", "--skip-column-names", "--force", "-uroot"],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
            text=True, bufsize=1)
        self.lines = queue.Queue()
        def collect():
            for line in self.p.stdout:
                self.lines.put(line.rstrip("\r\n"))
            self.lines.put(None)
        threading.Thread(target=collect, daemon=True).start()
    def query(self, sql):
        marker = "END_" + uuid.uuid4().hex
        self.p.stdin.write(sql + "; SELECT '" + marker + "';\n")
        self.p.stdin.flush()
        result = []
        while True:
            line = self.lines.get(timeout=30)
            if line == marker:
                return result
            if line is None or line.startswith("ERROR"):
                raise RuntimeError("mysql client failed: " + str(line))
            result.append(line)
    def close(self):
        if self.p.poll() is None:
            self.p.stdin.close()
            self.p.wait(timeout=10)

container = None
clients = []
try:
    container = run("docker", "run", "-d", "--rm", "--pull=never", "--network", "none",
                    "--tmpfs", "/var/lib/mysql:rw,size=1073741824",
                    "-e", "MYSQL_ALLOW_EMPTY_PASSWORD=yes", "mysql:8.4.13", "--skip-log-bin")
    if len(container) != 64:
        raise RuntimeError("Unexpected container ID")
    deadline = time.monotonic() + 180
    while True:
        try:
            ready = run("docker", "exec", container, "mysql", "-uroot", "-Nse",
                "SELECT @@skip_networking", timeout=10)
            if ready == "0":
                break
            if time.monotonic() >= deadline:
                raise TimeoutError("MySQL startup")
            time.sleep(2)
        except (subprocess.CalledProcessError, subprocess.TimeoutExpired):
            if time.monotonic() >= deadline:
                raise TimeoutError("MySQL startup")
            time.sleep(2)
    a, b = Client(container), Client(container)
    clients.extend([a, b])
    print("version, isolation, autocommit:", a.query("SELECT VERSION(), @@transaction_isolation, @@autocommit"))
    a.query("CREATE DATABASE isolation_fixture")
    a.query("USE isolation_fixture")
    b.query("USE isolation_fixture")
    a.query("CREATE TABLE counters (id INT PRIMARY KEY, n INT NOT NULL) ENGINE=InnoDB")
    a.query("INSERT INTO counters VALUES (1,0)")
    for mode in ["stale literal", "atomic increment"]:
        a.query("UPDATE counters SET n=0 WHERE id=1")
        a.query("START TRANSACTION")
        b.query("START TRANSACTION")
        x = a.query("SELECT n FROM counters WHERE id=1")
        y = b.query("SELECT n FROM counters WHERE id=1")
        assert x == y == ["0"], (x, y)
        update = "UPDATE counters SET n=1 WHERE id=1" if mode == "stale literal" else "UPDATE counters SET n=n+1 WHERE id=1"
        u1 = a.query(update + "; SELECT ROW_COUNT()")
        a.query("COMMIT")
        u2 = b.query(update + "; SELECT ROW_COUNT()")
        b.query("COMMIT")
        final = a.query("SELECT n FROM counters WHERE id=1")
        expected = ["1"] if mode == "stale literal" else ["2"]
        assert final == expected, (mode, final)
        print(mode, "reads", x, y, "affected", u1, u2, "both commits succeeded; final", final)
finally:
    try:
        for client in clients:
            client.close()
    finally:
        if container and len(container) == 64:
            run("docker", "stop", "--time", "5", container)

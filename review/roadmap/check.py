"""Bound one cargo invocation including its children. No shell or implicit cargo flags."""
import contextlib
import errno
import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import time

ROOT = Path(__file__).resolve().parents[2]
DIRS = dict(root=ROOT, bench=ROOT / "bench", wire=ROOT.parent / "tnswire",
            sybil=ROOT.parent / "sybil", mysqlwire=ROOT.parent / "mysqlwire")
if len(sys.argv) < 4 or sys.argv[1] not in DIRS or not sys.argv[2].isdigit() or int(sys.argv[2]) < 1:
    sys.exit("usage: python -B review/roadmap/check.py root|bench|wire|mysqlwire|sybil SECONDS CARGO_SUBCOMMAND [ARGS...]")
@contextlib.contextmanager
def cargo_queue():
    # Every checkout on this host uses the same lock, including release scripts.
    # OS locks are released if the owning process exits unexpectedly.
    path = Path(tempfile.gettempdir()) / "trixdb-cargo-queue.lock"
    with path.open("a+b") as lock:
        if os.name == "nt":
            import msvcrt
            if lock.seek(0, os.SEEK_END) == 0:
                lock.write(b"0")
                lock.flush()
            while True:
                lock.seek(0)
                try:
                    msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
                    break
                except OSError as err:
                    if err.errno not in (errno.EACCES, errno.EAGAIN, errno.EDEADLK):
                        raise
                    time.sleep(0.1)
            try:
                yield
            finally:
                lock.seek(0)
                msvcrt.locking(lock.fileno(), msvcrt.LK_UNLCK, 1)
        else:
            import fcntl
            fcntl.flock(lock.fileno(), fcntl.LOCK_EX)
            try:
                yield
            finally:
                fcntl.flock(lock.fileno(), fcntl.LOCK_UN)


def run_cargo():
    windows = os.name == "nt"
    env = None
    if os.environ.get("TRIXDB_CARGO_QUEUE") == "1":
        # Release builds must not inherit credentials from the publishing shell.
        publish = (sys.argv[3] == "publish" and "--registry" in sys.argv[4:]
                   and sys.argv[sys.argv.index("--registry") + 1:sys.argv.index("--registry") + 2] == ["crates-io"])
        env = {key: value for key, value in os.environ.items()
               if (publish and key == "CARGO_REGISTRY_TOKEN")
               or not any(part in key.upper() for part in
                          ("TOKEN", "PASSWORD", "SECRET", "CREDENTIAL", "API_KEY"))}
    proc = subprocess.Popen(["cargo", *sys.argv[3:]], cwd=DIRS[sys.argv[1]], env=env,
                            start_new_session=not windows,
                            creationflags=subprocess.CREATE_NEW_PROCESS_GROUP if windows else 0)
    try:
        return proc.wait(timeout=int(sys.argv[2]))
    except (KeyboardInterrupt, subprocess.TimeoutExpired) as err:
        print(f"{type(err).__name__} stopping cargo process tree {proc.pid}", file=sys.stderr)
        if proc.poll() is None:
            if windows:
                subprocess.run(["taskkill.exe", "/PID", str(proc.pid), "/T", "/F"], timeout=20, check=True)
            else:
                try:
                    os.killpg(proc.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
        proc.wait(timeout=20)
        return 124 if isinstance(err, subprocess.TimeoutExpired) else 130


with cargo_queue() if os.environ.get("TRIXDB_CARGO_QUEUE") == "1" else contextlib.nullcontext():
    sys.exit(run_cargo())

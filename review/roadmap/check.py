"""Bound one cargo invocation including its children. No shell or implicit cargo flags."""
import os
from pathlib import Path
import signal
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[2]
DIRS = dict(root=ROOT, bench=ROOT / "bench", wire=ROOT.parent / "tnswire",
            sybil=ROOT.parent / "sybil")
if len(sys.argv) < 4 or sys.argv[1] not in DIRS or not sys.argv[2].isdigit() or int(sys.argv[2]) < 1:
    sys.exit("usage: python -B review/roadmap/check.py root|bench|wire|sybil SECONDS CARGO_SUBCOMMAND [ARGS...]")
windows = os.name == "nt"
proc = subprocess.Popen(["cargo", *sys.argv[3:]], cwd=DIRS[sys.argv[1]],
                        start_new_session=not windows,
                        creationflags=subprocess.CREATE_NEW_PROCESS_GROUP if windows else 0)
try:
    sys.exit(proc.wait(timeout=int(sys.argv[2])))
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
    sys.exit(124 if isinstance(err, subprocess.TimeoutExpired) else 130)

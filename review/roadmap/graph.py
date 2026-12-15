"""G08 dependency-graph enforcement. Usage: python -B review/roadmap/graph.py check

Commands: check | graph | modules | init-exceptions | shrink-exceptions | selftest
Every cargo call goes through review/roadmap/check.py (the watchdog).
"""
import sys
from pathlib import Path

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))

from depgraph.cli import main  # noqa: E402

if __name__ == "__main__":
    sys.exit(main())

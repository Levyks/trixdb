"""Reproduce the baseline on f29545a in a clean temporary copy."""
from pathlib import Path
import shutil
import sys
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from probes import stage, cargo

lab = stage("review-fixture-")
shutil.copy(Path(__file__).with_name("fixture_probe.rs"), lab / "bench/examples")
log = cargo(lab, "fixture", lab / "bench", ["run", "--release", "--locked", "--example", "fixture_probe"])
print(log.read_text(encoding="utf8", errors="replace").split("Running `")[-1])

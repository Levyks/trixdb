"""Shared staging and external process watchdog for this Windows review."""
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

here = Path(__file__).resolve().parent
root = here.parent


def stage(prefix):
    target = root / "target"
    target.mkdir(exist_ok=True)
    lab = Path(tempfile.mkdtemp(prefix=prefix, dir=target))
    print(lab, flush=True)
    for item in ["crates", "bench/src"]:
        shutil.copytree(root / item, lab / item)
    for item in ["Cargo.toml", "Cargo.lock", "bench/Cargo.toml", "bench/Cargo.lock"]:
        shutil.copy(root / item, lab / item)
    manifest = lab / "Cargo.toml"
    manifest.write_text(manifest.read_text(encoding="utf8").replace(
        '"../tnswire"', '"../../../tnswire"'), encoding="utf8")
    for package, example in [("crates/trixdb", "review_cases"), ("bench", "review_load")]:
        examples = lab / package / "examples"
        examples.mkdir(exist_ok=True)
        shutil.copy(here / (example + ".rs"), examples)
    return lab


def cargo(lab, name, directory, args, mode="", timeout=360):
    print(name, flush=True)
    # Keep each patched checkout independent. Sharing one target with the
    # real workspace can link an earlier local library into a new test.
    cache = directory / "target"
    env = dict(os.environ, CARGO_TARGET_DIR=str(cache), REVIEW=mode)
    log = lab / (name + ".log")
    with log.open("w") as stream:
        proc = subprocess.Popen(["cargo", *map(str, args)], cwd=directory, env=env,
                                stdout=stream, stderr=subprocess.STDOUT)
        try:
            code = proc.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            subprocess.run(["taskkill", "/F", "/T", "/PID", str(proc.pid)], check=True)
            raise
    if code:
        raise RuntimeError(f"Exit {code}. See {log}")
    return log


if __name__ == "__main__":
    lab = stage("review-stock-")
    log = cargo(lab, "cases", lab, ["run", "--locked", "-p", "trixdb", "--example", "review_cases"])
    print(log.read_text(encoding="utf8", errors="replace"))
    cargo(lab, "load", lab / "bench", ["run", "--locked", "--release", "--example", "review_load"])

"""Profile the native library on its own training and print the profile's path.

    python -B review/release/pgo.py TARGET OUTPUT_DIRECTORY

The release scripts then build with `-Cprofile-use`. Needs the `llvm-tools`
component of the pinned toolchain and a host that can run TARGET.
"""
import os
from pathlib import Path
import shutil
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[2]
FFI = ROOT / "crates/trixdb-ffi/Cargo.toml"
CLIENT = ROOT / "review/release/pgo-client/Cargo.toml"


def run(command, **options):
    # Standard output is kept for the result.
    subprocess.run([str(part) for part in command], check=True, stdout=sys.stderr, **options)


def rustc(*arguments):
    return subprocess.check_output(["rustc", *arguments], text=True, cwd=ROOT).strip()


def cargo(env, *arguments):
    run([sys.executable, "-B", ROOT / "review/roadmap/check.py", "root", "3600", *arguments],
        env=os.environ | {"TRIXDB_CARGO_QUEUE": "1"} | env)


def main():
    if len(sys.argv) != 3:
        sys.exit(__doc__)
    target, out = sys.argv[1], Path(sys.argv[2]).resolve()
    host = next(line.split()[1] for line in rustc("-vV").splitlines() if line.startswith("host:"))
    suffix = ".exe" if "windows" in target else ""
    tool = Path(rustc("--print", "sysroot")) / "lib/rustlib" / host / "bin" / f"llvm-profdata{suffix}"
    if not tool.exists():
        sys.exit("llvm-profdata is missing: rustup component add llvm-tools")
    raw, work, profile = out / "raw", out / "work", out / f"{target}.profdata"
    for directory in (raw, work):
        shutil.rmtree(directory, ignore_errors=True)
        directory.mkdir(parents=True)
    offline = ["--offline"] if os.environ.get("CARGO_NET_OFFLINE") == "true" else []
    # In one process with the library, so built for the same target.
    cargo({"CARGO_TARGET_DIR": str(out / "client")},
          "build", "--locked", *offline, "--manifest-path", CLIENT, "--target", target)
    instrumented = {
        "CARGO_TARGET_DIR": str(out / "instrumented"),
        # Encoded, so the path may hold spaces. With --target it does not
        # reach build scripts.
        "CARGO_ENCODED_RUSTFLAGS": f"-Cprofile-generate={raw}\x1f--cfg=trixdb_pgo_training",
    }
    # The profile names functions by the build they are in, so this command is
    # the one the release scripts give. Flags in the environment do not count.
    cargo(instrumented, "rustc", "--locked", *offline, "--manifest-path", FFI, "--lib",
          "--target", target, "--release", "--features", "native-package")
    library = "trixdb_ffi.dll" if "windows" in target else "libtrixdb_ffi.so"
    run([out / "client" / target / "debug" / f"pgo-client{suffix}",
         out / "instrumented" / target / "release" / library, work])
    run([tool, "merge", "-o", profile, raw])
    shutil.rmtree(raw)
    shutil.rmtree(work)
    print(profile)


main()

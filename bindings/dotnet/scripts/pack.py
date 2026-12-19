"""Build a local NuGet package with the native asset for the current host."""
import argparse
import os
from pathlib import Path
import platform
import subprocess

root = Path(__file__).resolve().parents[3]
dotnet = root / "bindings" / "dotnet"
ffi = root / "crates" / "trixdb-ffi"
parser = argparse.ArgumentParser()
parser.add_argument("--output", required=True, type=Path)
args = parser.parse_args()
if platform.machine().lower() not in ("amd64", "x86_64"):
    raise SystemExit("Only x64 packaging is currently qualified.")
if os.name == "nt":
    rid, target, library = "win-x64", "x86_64-pc-windows-msvc", "trixdb_ffi.dll"
elif platform.system() == "Linux":
    rid, target, library = "linux-x64", "x86_64-unknown-linux-gnu", "libtrixdb_ffi.so"
else:
    raise SystemExit("Unsupported packaging host.")
subprocess.run(["python", "-B", str(root / "review/roadmap/check.py"), "root", "1800",
                "build", "--locked", "--manifest-path", str(ffi / "Cargo.toml"),
                "--release", "--target", target], cwd=root, check=True)
target_dir = Path(os.environ.get("CARGO_TARGET_DIR", str(ffi / "target")))
if not target_dir.is_absolute():
    target_dir = root / target_dir
native = target_dir / target / "release" / library
if not native.is_file():
    raise SystemExit(f"Native library not found: {native}")
subprocess.run(["dotnet", "pack", str(dotnet / "src/TrixDB/TrixDB.csproj"),
                "-c", "Release", "-o", str(args.output.resolve()),
                f"-p:TrixDbNativePath={native}", f"-p:TrixDbRuntimeIdentifier={rid}"],
               cwd=dotnet, check=True)

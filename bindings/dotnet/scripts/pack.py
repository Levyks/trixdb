"""Pack the ADO.NET and EF providers using four prebuilt ABI-3 native libraries."""
import argparse
import hashlib
from pathlib import Path
import struct
import subprocess
from tempfile import TemporaryDirectory
import xml.etree.ElementTree as ET
import zipfile

ROOT = Path(__file__).resolve().parents[1]
ASSETS = {
    "win-x86": ("trixdb_ffi.dll", 0x14C),
    "win-x64": ("trixdb_ffi.dll", 0x8664),
    "linux-x64": ("libtrixdb_ffi.so", 62),
    "linux-arm64": ("libtrixdb_ffi.so", 183),
}
VERSION = "0.2.0-rc.1"


def validate_native(path, rid):
    data = path.read_bytes()
    if rid.startswith("win-"):
        if data[:2] != b"MZ" or len(data) < 64:
            raise ValueError(f"Invalid PE file: {path}")
        offset = struct.unpack_from("<I", data, 0x3C)[0]
        if offset + 24 > len(data) or data[offset:offset + 4] != b"PE\0\0":
            raise ValueError(f"Invalid PE header: {path}")
        machine = struct.unpack_from("<H", data, offset + 4)[0]
    else:
        if len(data) < 64 or data[:6] != b"\x7fELF\x02\x01":
            raise ValueError(f"Expected little-endian ELF64: {path}")
        machine = struct.unpack_from("<H", data, 18)[0]
    if machine != ASSETS[rid][1]:
        raise ValueError(f"Wrong architecture for {rid}: {path} ({machine:#x})")
    return hashlib.sha256(data).hexdigest()


def verify_packages(output, native):
    expected = {f"runtimes/{rid}/native/{name}": validate_native(native / rid / name, rid)
                for rid, (name, _) in ASSETS.items()}
    for package in ("TrixDB", "TrixDB.EntityFrameworkCore"):
        with zipfile.ZipFile(output / f"{package}.{VERSION}.nupkg") as archive:
            names = archive.namelist()
            if len(names) != len(set(names)) or any("\\" in n or n.startswith("/") or ".." in n.split("/") for n in names):
                raise ValueError(f"Invalid package paths in {package}")
            if any(n.lower().endswith((".pdb", ".lib", ".a", ".dylib")) for n in names):
                raise ValueError(f"Unexpected debug or link assets in {package}")
            for name in names:
                if name.startswith("lib/") and name.endswith(".dll"):
                    data = archive.read(name)
                    for path in (str(ROOT), str(native)):
                        if any(path.encode(encoding) in data for encoding in ("utf-8", "utf-16le")):
                            raise ValueError(f"Build path in {package}/{name}")
            spec = ET.fromstring(archive.read(f"{package}.nuspec"))
            ns = {"n": spec.tag.split("}")[0].lstrip("{")}
            meta = spec.find("n:metadata", ns)
            if meta.findtext("n:id", namespaces=ns) != package or meta.findtext("n:version", namespaces=ns) != VERSION:
                raise ValueError(f"Unexpected identity for {package}")
            license_element = meta.find("n:license", ns)
            if license_element is None or license_element.text != "Apache-2.0" or license_element.get("type") != "expression":
                raise ValueError(f"Missing license metadata for {package}")
            native_names = {n for n in names if n.startswith("runtimes/")}
            if package == "TrixDB":
                if native_names != set(expected):
                    raise ValueError(f"Unexpected native assets: {native_names}")
                for name, digest in expected.items():
                    if hashlib.sha256(archive.read(name)).hexdigest() != digest:
                        raise ValueError(f"Native hash mismatch: {name}")
            else:
                dependencies = meta.findall(".//n:dependency", ns)
                if not any(d.get("id") == "TrixDB" and VERSION in d.get("version", "") for d in dependencies):
                    raise ValueError("EF package is missing its TrixDB dependency")
                if native_names:
                    raise ValueError("EF package unexpectedly duplicates native assets")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--native-root", required=True, type=Path)
    parser.add_argument("--output", required=True, type=Path)
    parser.add_argument("--verify-only", action="store_true")
    args = parser.parse_args()
    native = args.native_root.resolve(strict=True)
    output = args.output.resolve()
    for rid, (name, _) in ASSETS.items():
        print(rid, validate_native(native / rid / name, rid))
    if not args.verify_only:
        output.mkdir(parents=True, exist_ok=True)
        with TemporaryDirectory(prefix="trixdb-pack-") as directory:
            config = Path(directory) / "NuGet.Config"
            config.write_text('<configuration><packageSources><clear />'
                              '<add key="nuget" value="https://api.nuget.org/v3/index.json" />'
                              '</packageSources></configuration>', encoding="utf-8")
            subprocess.run(["dotnet", "restore", str(ROOT / "src/TrixDB.EntityFrameworkCore"),
                            "--configfile", str(config)], cwd=ROOT, check=True)
            for project in ("TrixDB", "TrixDB.EntityFrameworkCore"):
                subprocess.run(["dotnet", "pack", str(ROOT / "src" / project), "-c", "Release", "-o", str(output),
                                "--no-restore", f"-p:TrixDbNativeRoot={native}", "-p:ContinuousIntegrationBuild=true",
                                "-p:DebugType=None", "-p:DebugSymbols=false",
                                "-p:RepositoryCommit=" + subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()], cwd=ROOT, check=True)
    verify_packages(output, native)


if __name__ == "__main__":
    main()

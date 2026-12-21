"""Pack and verify TrixDB ADO.NET 0.1.2 with four prebuilt native assets."""
import argparse
import hashlib
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import xml.etree.ElementTree as ET
import zipfile

from pack import ASSETS, ROOT, validate_native

VERSION = "0.1.2"


def verify(output, native):
    expected = {f"runtimes/{rid}/native/{name}": validate_native(native / rid / name, rid)
                for rid, (name, _) in ASSETS.items()}
    with zipfile.ZipFile(output / f"TrixDB.{VERSION}.nupkg") as archive:
        names = archive.namelist()
        if len(names) != len(set(names)) or any("\\" in n or n.startswith("/") or ".." in n.split("/") for n in names):
            raise ValueError("Invalid package paths")
        if {n for n in names if n.startswith("runtimes/")} != set(expected):
            raise ValueError("Unexpected native assets")
        for name, digest in expected.items():
            if hashlib.sha256(archive.read(name)).hexdigest() != digest:
                raise ValueError(f"Native hash mismatch: {name}")
        if any(n.lower().endswith((".pdb", ".lib", ".a", ".dylib")) for n in names):
            raise ValueError("Unexpected debug or link asset")
        if not {"LICENSE", "NOTICE", "README.md", "lib/net10.0/TrixDB.dll"}.issubset(names):
            raise ValueError("Missing package content")
        spec = ET.fromstring(archive.read("TrixDB.nuspec"))
        ns = {"n": spec.tag.split("}")[0].lstrip("{")}
        metadata = spec.find("n:metadata", ns)
        if (metadata.findtext("n:id", namespaces=ns) != "TrixDB"
                or metadata.findtext("n:version", namespaces=ns) != VERSION
                or metadata.findtext("n:license", namespaces=ns) != "Apache-2.0"
                or metadata.findall(".//n:dependency", ns)):
            raise ValueError("Unexpected package metadata")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--native-root", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--verify-only", action="store_true")
    args = parser.parse_args()
    native = args.native_root.resolve(strict=True)
    output = args.output.resolve()
    for rid, (name, _) in ASSETS.items():
        print(rid, validate_native(native / rid / name, rid))
    if not args.verify_only:
        output.mkdir(parents=True, exist_ok=True)
        with TemporaryDirectory(prefix="trixdb-ado-pack-") as directory:
            config = Path(directory) / "NuGet.Config"
            config.write_text('<configuration><packageSources><clear />'
                              '<add key="nuget" value="https://api.nuget.org/v3/index.json" />'
                              '</packageSources></configuration>', encoding="utf-8")
            project = str(ROOT / "src/TrixDB")
            subprocess.run(["dotnet", "restore", project, "--configfile", str(config)], cwd=ROOT, check=True)
            revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip()
            subprocess.run(["dotnet", "pack", project, "-c", "Release", "-o", str(output),
                            "--no-restore", f"-p:TrixDbNativeRoot={native}", "-p:ContinuousIntegrationBuild=true",
                            "-p:DebugType=None", "-p:DebugSymbols=false", f"-p:RepositoryCommit={revision}"],
                           cwd=ROOT, check=True)
    verify(output, native)


if __name__ == "__main__":
    main()

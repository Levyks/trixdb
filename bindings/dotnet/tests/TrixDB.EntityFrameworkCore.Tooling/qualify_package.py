"""Restore and publish the actual local packages into isolated consumers."""
import argparse
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
from tempfile import TemporaryDirectory
import xml.etree.ElementTree as ET
import zipfile

ROOT = Path(__file__).resolve().parents[2]
VERSION = "0.1.0"
RIDS = ("win-x86", "win-x64", "linux-x64", "linux-arm64")
parser = argparse.ArgumentParser()
parser.add_argument("--packages", required=True, type=Path)
parser.add_argument("--run-rid", choices=RIDS, action="append", default=[],
                    help="Run the published consumers on a matching host")
parser.add_argument("--dotnet", default="dotnet", help="Runtime executable matching --run-rid")
parser.add_argument("--publish-output", type=Path, help="Retain published consumers in this owned directory")
args = parser.parse_args()
feed = args.packages.resolve(strict=True)
with zipfile.ZipFile(feed / f"TrixDB.{VERSION}.nupkg") as package:
    hashes = {rid: hashlib.sha256(package.read(
        f"runtimes/{rid}/native/" + ("trixdb_ffi.dll" if rid.startswith("win-") else "libtrixdb_ffi.so")
    )).hexdigest() for rid in RIDS}

ADO = '''using TrixDB;
foreach (var dialect in new[] { "MySql", "Oracle" })
{
    using var source = TrixDbDataSource.Create($"Data Source=package_{Guid.NewGuid():N};Mode=Memory;Dialect={dialect}");
    using var connection = source.OpenConnection();
    using var command = connection.CreateCommand();
    command.CommandText = "CREATE TABLE t(id INTEGER PRIMARY KEY, v INTEGER)";
    command.ExecuteNonQuery();
    command.CommandText = "INSERT INTO t VALUES (1, 42)";
    if (command.ExecuteNonQuery() != 1) throw new Exception("insert count");
    command.CommandText = "SELECT v FROM t WHERE id=1";
    if (Convert.ToInt64(command.ExecuteScalar()) != 42) throw new Exception("read value");
    Console.WriteLine($"{dialect}: ADO package passed");
}
'''

with TemporaryDirectory(prefix="trixdb-nuget-qualification-") as directory:
    temp = Path(directory)
    env = os.environ.copy()
    env["NUGET_PACKAGES"] = str(temp / "packages")
    env["DOTNET_CLI_HOME"] = str(temp / "cli")
    env["DOTNET_NOLOGO"] = "1"
    config = ET.Element("configuration")
    sources = ET.SubElement(config, "packageSources")
    ET.SubElement(sources, "clear")
    ET.SubElement(sources, "add", key="local", value=str(feed))
    ET.SubElement(sources, "add", key="nuget", value="https://api.nuget.org/v3/index.json")
    mapping = ET.SubElement(config, "packageSourceMapping")
    local = ET.SubElement(mapping, "packageSource", key="local")
    for package in ("TrixDB", "TrixDB.EntityFrameworkCore"):
        ET.SubElement(local, "package", pattern=package)
    ET.SubElement(ET.SubElement(mapping, "packageSource", key="nuget"), "package", pattern="*")
    ET.ElementTree(config).write(temp / "NuGet.Config", encoding="utf-8", xml_declaration=True)

    def run(command, cwd):
        subprocess.run(command, cwd=cwd, env=env, check=True)

    for kind, package in (("ado", "TrixDB"), ("ef", "TrixDB.EntityFrameworkCore")):
        consumer = temp / kind
        consumer.mkdir()
        shutil.copy(ROOT / "global.json", consumer)
        if kind == "ado":
            (consumer / "Program.cs").write_text(ADO, encoding="utf-8")
        else:
            shutil.copy(ROOT / "tests/TrixDB.EntityFrameworkCore.Tests/Program.cs", consumer)
        (consumer / "Consumer.csproj").write_text(
            '<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><OutputType>Exe</OutputType>'
            '<TargetFramework>net10.0</TargetFramework><ImplicitUsings>enable</ImplicitUsings>'
            '<Nullable>enable</Nullable></PropertyGroup><ItemGroup>'
            f'<PackageReference Include="{package}" Version="{VERSION}" />'
            '</ItemGroup></Project>', encoding="utf-8")
        for rid in RIDS:
            run(["dotnet", "restore", "--configfile", str(temp / "NuGet.Config"), "-r", rid,
                 "-p:UseAppHost=false", "-p:NuGetAudit=false"], consumer)
            output = (args.publish_output.resolve() if args.publish_output else temp) / f"{kind}-{rid}"
            run(["dotnet", "publish", "--no-restore", "-c", "Release", "-r", rid,
                 "--no-self-contained", "-p:UseAppHost=false", "-o", str(output)], consumer)
            native = output / ("trixdb_ffi.dll" if rid.startswith("win-") else "libtrixdb_ffi.so")
            if hashlib.sha256(native.read_bytes()).hexdigest() != hashes[rid]:
                raise RuntimeError(f"Incorrect native asset selected for {kind}/{rid}")
            if rid in args.run_rid:
                checks = ([],) if kind == "ado" else ([], ["--derived"], ["--migrations"], ["--metadata"])
                for check in checks:
                    run([args.dotnet, str(output / "Consumer.dll"), *check], output)
            print(f"{kind}/{rid}: package restore and native selection verified", flush=True)

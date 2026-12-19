"""Qualify a locally packed EF provider with a fresh NuGet cache and native asset."""
import argparse
from pathlib import Path
from tempfile import TemporaryDirectory
from xml.sax.saxutils import escape
import os
import shutil
import subprocess

parser = argparse.ArgumentParser()
parser.add_argument("--native", required=True, type=Path)
parser.add_argument("--rid", required=True, choices=["win-x64", "linux-x64"])
parser.add_argument("--source", type=Path, help="Alternate bindings/dotnet source directory")
args = parser.parse_args()
native = args.native.resolve(strict=True)
root = args.source.resolve() if args.source else Path(__file__).resolve().parents[2]

with TemporaryDirectory(prefix="trixdb-ef-package-") as directory:
    temp = Path(directory)
    source = temp / "source"
    source.mkdir()
    for name in ("src", "generated"):
        shutil.copytree(root / name, source / name, ignore=shutil.ignore_patterns("bin", "obj"))
    shutil.copy(root / "global.json", source)
    feed = temp / "feed"
    feed.mkdir()
    env = os.environ.copy()
    def run(command, cwd, environment=env):
        subprocess.run(command, cwd=cwd, env=environment, check=True)
    run(["dotnet", "pack", "src/TrixDB", "-c", "Release", "-o", str(feed),
         f"-p:TrixDbNativePath={native}", f"-p:TrixDbRuntimeIdentifier={args.rid}"], source)
    run(["dotnet", "pack", "src/TrixDB.EntityFrameworkCore", "-c", "Release", "-o", str(feed)], source)

    consumer = temp / "consumer"
    consumer.mkdir()
    shutil.copy(root / "global.json", consumer)
    shutil.copy(root / "tests/TrixDB.EntityFrameworkCore.Tests/Program.cs", consumer)
    (consumer / "Consumer.csproj").write_text(
        '<Project Sdk="Microsoft.NET.Sdk"><PropertyGroup><OutputType>Exe</OutputType>'
        '<TargetFramework>net10.0</TargetFramework><ImplicitUsings>enable</ImplicitUsings>'
        '<Nullable>enable</Nullable></PropertyGroup><ItemGroup>'
        '<PackageReference Include="TrixDB.EntityFrameworkCore" Version="0.1.0" />'
        '</ItemGroup></Project>', encoding="utf-8")
    (consumer / "NuGet.Config").write_text(
        '<configuration><packageSources><clear />'
        f'<add key="local" value="{escape(str(feed))}" />'
        '<add key="nuget" value="https://api.nuget.org/v3/index.json" />'
        '</packageSources><packageSourceMapping>'
        '<packageSource key="local"><package pattern="TrixDB" />'
        '<package pattern="TrixDB.EntityFrameworkCore" /></packageSource>'
        '<packageSource key="nuget"><package pattern="*" /></packageSource>'
        '</packageSourceMapping></configuration>', encoding="utf-8")
    isolated = env.copy()
    isolated["NUGET_PACKAGES"] = str(temp / "packages")
    run(["dotnet", "restore", "--configfile", "NuGet.Config"], consumer, isolated)
    run(["dotnet", "build", "--no-restore"], consumer, isolated)
    for check in ([], ["--derived"], ["--migrations"], ["--metadata"]):
        run(["dotnet", "run", "--no-build", "--", *check], consumer, isolated)
    print(f"{args.rid}: packed EF consumer checks passed")

"""Run ADO.NET and EF Core acceptance against one explicitly supplied native library."""
import argparse
from pathlib import Path
import subprocess

dotnet = Path(__file__).resolve().parents[1]
parser = argparse.ArgumentParser()
parser.add_argument("--native", type=Path, required=True)
args = parser.parse_args()
native = args.native.resolve(strict=True)
for name in ("TrixDB.Acceptance", "TrixDB.EntityFrameworkCore.Tests"):
    project = dotnet / "tests" / name
    subprocess.run(["dotnet", "build", str(project / (name + ".csproj")),
                    "-p:NuGetAudit=false", f"-p:TrixDbNativePath={native}"], cwd=dotnet, check=True)
    assembly = project / "bin" / "Debug" / "net10.0" / (name + ".dll")
    subprocess.run(["dotnet", str(assembly)], cwd=dotnet, check=True)
    if name.endswith(".Tests"):
        subprocess.run(["dotnet", str(assembly), "--offline"], cwd=dotnet, check=True)

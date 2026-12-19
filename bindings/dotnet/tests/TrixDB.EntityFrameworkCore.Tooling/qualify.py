"""Exercise dotnet-ef against disposable file databases. Set TRIXDB_DOTNET_EF to the pinned tool executable if needed."""
from pathlib import Path
from tempfile import TemporaryDirectory
from xml.sax.saxutils import escape
import os
import shutil
import subprocess

root = Path(__file__).resolve().parents[2]
provider = root / "src/TrixDB.EntityFrameworkCore/TrixDB.EntityFrameworkCore.csproj"
tool = [os.environ["TRIXDB_DOTNET_EF"]] if "TRIXDB_DOTNET_EF" in os.environ else ["dotnet", "ef"]

for dialect in ("MySql", "Oracle"):
    with TemporaryDirectory(prefix="trixdb-ef-tooling-") as directory:
        work = Path(directory)
        shutil.copy(root / "global.json", work)
        shutil.copy(Path(__file__).parent / "Program.cs", work)
        project = (Path(__file__).parent / "TrixDB.EntityFrameworkCore.Tooling.csproj").read_text()
        project = project.replace("../../src/TrixDB.EntityFrameworkCore/TrixDB.EntityFrameworkCore.csproj", escape(str(provider)))
        (work / "Tooling.csproj").write_text(project)
        env = os.environ.copy()
        env["TRIXDB_EF_TOOL_CONNECTION"] = f"Data Source={work / 'store'};Mode=File;Dialect={dialect}"
        def run(command):
            subprocess.run(command, cwd=work, env=env, check=True)
        run(["dotnet", "restore"])
        run(tool + ["migrations", "add", "Initial", "--context", "ToolContext"])
        run(["dotnet", "build", "--no-restore"])
        run(tool + ["database", "update", "--context", "ToolContext", "--no-build"])
        run(tool + ["migrations", "script", "--context", "ToolContext", "--no-build", "--output", "migration.sql"])
        run(tool + ["dbcontext", "scaffold", env["TRIXDB_EF_TOOL_CONNECTION"], "TrixDB.EntityFrameworkCore",
                    "--output-dir", "Scaffold", "--no-onconfiguring", "--context", "ScaffoldContext", "--no-build"])
        assert (work / "Scaffold/ToolItem.cs").exists()
        run(["dotnet", "build", "--no-restore"])
        run(tool + ["database", "update", "0", "--context", "ToolContext", "--no-build"])
        print(f"{dialect}: tooling checks passed")

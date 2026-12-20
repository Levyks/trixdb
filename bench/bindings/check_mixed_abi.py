"""Verify that current managed loaders reject an older native ABI before use."""
import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import zipfile


def native_jar(command):
    for item in command[command.index("-cp") + 1].split(os.pathsep):
        path = Path(item)
        if path.suffix == ".jar" and path.is_file():
            with zipfile.ZipFile(path) as jar:
                for entry in jar.namelist():
                    if entry.endswith(("trixdb_ffi_jni.dll", "libtrixdb_ffi_jni.so")):
                        return path, entry
    raise ValueError("No native JNI jar in classpath")


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("config", type=Path)
    args = parser.parse_args()
    config = json.loads(args.config.read_text(encoding="utf-8-sig"))
    with tempfile.TemporaryDirectory(prefix="trixdb-abi-") as directory:
        temp = Path(directory)
        old_jar, old_entry = native_jar(config["java"]["old"])
        new_jar, new_entry = native_jar(config["java"]["final"])
        if old_entry != new_entry:
            raise ValueError("JNI platform mismatch")
        with zipfile.ZipFile(old_jar) as jar:
            old_native = jar.read(old_entry)
        mixed = temp / "mixed.jar"
        with zipfile.ZipFile(new_jar) as src, zipfile.ZipFile(mixed, "w") as dst:
            for entry in src.infolist():
                dst.writestr(entry, old_native if entry.filename == new_entry else src.read(entry))
        java = shutil.which(config["java"]["final"][0]) or config["java"]["final"][0]
        javac = str(Path(java).with_name("javac.exe" if os.name == "nt" else "javac"))
        probe = temp / "Probe.java"
        probe.write_text("import io.trixdb.nativeffi.TrixNative; "
                         "public class Probe { public static void main(String[] a) { TrixNative.ensureLoaded(); } }",
                         encoding="utf-8")
        subprocess.run([javac, "-cp", str(mixed), str(probe)], check=True)
        result = subprocess.run([java, "-cp", str(temp) + os.pathsep + str(mixed), "Probe"],
                                text=True, capture_output=True)
        if result.returncode == 0 or "ABI mismatch" not in result.stderr:
            raise RuntimeError(f"Java accepted mismatched ABI: {result.stdout} {result.stderr}")

        old_cs = Path(config["csharp"]["old"][1]).parent
        new_cs = Path(config["csharp"]["final"][1]).parent
        mixed_cs = temp / "cs"
        shutil.copytree(new_cs, mixed_cs)
        name = "trixdb_ffi.dll" if os.name == "nt" else "libtrixdb_ffi.so"
        shutil.copy2(old_cs / name, mixed_cs / name)
        result = subprocess.run([config["csharp"]["final"][0], str(mixed_cs / "Bench.dll"),
                                 "--engine", "trixdb", "--mode", "memory", "--path", str(temp / "db"),
                                 "--workload", "point", "--warmup", "0", "--iterations", "1"],
                                text=True, capture_output=True)
        if result.returncode == 0 or "ABI mismatch" not in result.stderr:
            raise RuntimeError(f"C# accepted mismatched ABI: {result.stdout} {result.stderr}")
    print("Java and C# rejected the older native ABI")


if __name__ == "__main__":
    main()

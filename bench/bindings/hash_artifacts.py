"""Print SHA-256 identities of the managed and native benchmark artifacts."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import zipfile


def digest(data):
    return hashlib.sha256(data).hexdigest()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("config", type=Path)
    args = parser.parse_args()
    config = json.loads(args.config.read_text(encoding="utf-8-sig"))
    result = {}
    for version, command in config["java"].items():
        files = {}
        for item in command[command.index("-cp") + 1].split(os.pathsep):
            path = Path(item)
            if not path.is_file() or path.suffix != ".jar":
                continue
            files[path.name] = digest(path.read_bytes())
            with zipfile.ZipFile(path) as jar:
                for name in jar.namelist():
                    if name.endswith(("trixdb_ffi_jni.dll", "libtrixdb_ffi_jni.so")):
                        files[Path(name).name] = digest(jar.read(name))
        result["java/" + version] = files
    for version, command in config["csharp"].items():
        folder = Path(command[1]).parent
        files = {}
        for name in ("Bench.dll", "TrixDB.dll", "trixdb_ffi.dll", "libtrixdb_ffi.so"):
            path = folder / name
            if path.is_file():
                files[name] = digest(path.read_bytes())
        result["csharp/" + version] = files
    print(json.dumps(result, indent=2, sort_keys=True))


if __name__ == "__main__":
    main()

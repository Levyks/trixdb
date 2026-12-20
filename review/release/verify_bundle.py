"""Verify native architecture and byte identity in NuGet and Maven archives."""

import argparse
import hashlib
from pathlib import Path
import struct
import zipfile


PLATFORMS = {
    "win-x86": ("trixdb_ffi.dll", "trixdb_ffi_jni.dll", 0x14C, "windows-x86"),
    "win-x64": ("trixdb_ffi.dll", "trixdb_ffi_jni.dll", 0x8664, "windows-x86_64"),
    "linux-x64": ("libtrixdb_ffi.so", "libtrixdb_ffi_jni.so", 62, "linux-x86_64"),
    "linux-arm64": ("libtrixdb_ffi.so", "libtrixdb_ffi_jni.so", 183, "linux-aarch64"),
}


def digest(stream):
    h = hashlib.sha256()
    for chunk in iter(lambda: stream.read(1024 * 1024), b""):
        h.update(chunk)
    return h.hexdigest()


def machine(path):
    with path.open("rb") as f:
        header = f.read(64)
        if header[:4] == b"\x7fELF" and header[4:6] == b"\x02\x01":
            return struct.unpack_from("<H", header, 18)[0]
        if header[:2] == b"MZ":
            f.seek(struct.unpack_from("<I", header, 60)[0])
            pe = f.read(6)
            if pe[:4] == b"PE\0\0":
                return struct.unpack_from("<H", pe, 4)[0]
    raise ValueError(f"Unrecognized native binary {path}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("root", type=Path)
    parser.add_argument("nuget", type=Path)
    parser.add_argument("maven_native", type=Path)
    args = parser.parse_args()
    with zipfile.ZipFile(args.nuget) as nuget, zipfile.ZipFile(args.maven_native) as maven:
        for rid, (ffi, jni, expected, java_rid) in PLATFORMS.items():
            for name, archive, entry in (
                (ffi, nuget, f"runtimes/{rid}/native/{ffi}"),
                (jni, maven, f"native/{java_rid}/{jni}"),
            ):
                path = args.root / "native" / rid / name
                if machine(path) != expected:
                    raise ValueError(f"Wrong machine type: {path}")
                with path.open("rb") as f, archive.open(entry) as packaged:
                    sha = digest(f)
                    if sha != digest(packaged):
                        raise ValueError(f"Package differs from native build: {entry}")
                print(f"{rid} {name} {sha}")


if __name__ == "__main__":
    main()

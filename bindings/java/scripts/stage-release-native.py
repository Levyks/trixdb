"""Stage JNI libraries for the Maven release JAR.

Usage: python stage-release-native.py <artifact-root>
The input layout is native/<rid>/<library>. No compiler or network is used.
"""

import argparse
import hashlib
import json
from pathlib import Path
import shutil
import struct


PLATFORMS = {
    "win-x86": ("windows-x86", "trixdb_ffi_jni.dll", "pe", 0x14C),
    "win-x64": ("windows-x86_64", "trixdb_ffi_jni.dll", "pe", 0x8664),
    "linux-x64": ("linux-x86_64", "libtrixdb_ffi_jni.so", "elf", 62),
    "linux-arm64": ("linux-aarch64", "libtrixdb_ffi_jni.so", "elf", 183),
}


def machine(path, kind):
    with path.open("rb") as stream:
        header = stream.read(64)
        if kind == "pe" and header[:2] == b"MZ" and len(header) == 64:
            stream.seek(struct.unpack_from("<I", header, 60)[0])
            pe = stream.read(6)
            if len(pe) == 6 and pe[:4] == b"PE\0\0":
                return struct.unpack_from("<H", pe, 4)[0]
        if kind == "elf" and len(header) == 64 and header[:6] == b"\x7fELF\x02\x01":
            return struct.unpack_from("<H", header, 18)[0]
    raise ValueError(f"Invalid {kind} header: {path}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("artifact_root", type=Path)
    parser.add_argument("--windows-x64-only", action="store_true",
                        help="Stage a local Windows x64 bundle, not a universal release")
    args = parser.parse_args()
    destination = Path(__file__).resolve().parent.parent / "trixdb-native/target/release-native"
    inputs = []
    platforms = {"win-x64": PLATFORMS["win-x64"]} if args.windows_x64_only else PLATFORMS
    if destination.exists() and any(destination.iterdir()):
        raise FileExistsError(f"Stage into an empty directory: {destination}")
    for rid, (directory, name, kind, expected) in platforms.items():
        source = args.artifact_root / "native" / rid / name
        actual = machine(source, kind)
        if actual != expected:
            raise ValueError(f"{source}: machine {actual:#x}, expected {expected:#x}")
        inputs.append((rid, source, destination / directory / name))
    manifest = {}
    for rid, source, target in inputs:
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source, target)
        with target.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        manifest[rid] = {"resource": str(target.relative_to(destination)).replace("\\", "/"),
                         "sha256": digest}
    (destination / "native-manifest.json").write_text(
        json.dumps(manifest, indent=2) + "\n", encoding="utf-8"
    )
    print(destination)


if __name__ == "__main__":
    main()

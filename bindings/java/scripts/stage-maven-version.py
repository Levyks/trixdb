"""Create an isolated Maven release build tree with a fixed version.

Usage: python stage-maven-version.py 0.1.0 <new-directory>
Run after stage-release-native.py. The development POMs remain unchanged.
"""

import argparse
from pathlib import Path
import re
import shutil


MODULES = ("trixdb-native", "trixdb-jdbc", "trixdb-flyway", "trixdb-micronaut")
DEV_VERSION = "0.2.0-rc.1-SNAPSHOT"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("version")
    parser.add_argument("destination", type=Path)
    args = parser.parse_args()
    if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+(-rc\.[0-9]+)?", args.version):
        raise ValueError("Expected a release version such as 0.2.0 or 0.2.0-rc.1")
    if args.destination.exists():
        raise FileExistsError(args.destination)
    source = Path(__file__).resolve().parent.parent
    dest = args.destination.resolve() / "bindings/java"
    generated = source / "trixdb-native/generated/io"
    native = source / "trixdb-native/target/release-native"
    if not generated.is_dir() or not (native / "native-manifest.json").is_file():
        raise FileNotFoundError("Generate Java and stage all native libraries first")
    dest.mkdir(parents=True)

    def pom(src, target, parent=False):
        text = src.read_text(encoding="utf-8")
        if DEV_VERSION not in text:
            raise ValueError(f"Expected development version in {src}")
        text = text.replace(DEV_VERSION, args.version)
        if parent:
            modules = "    <modules>\n" + "".join(
                f"        <module>{module}</module>\n" for module in MODULES if module != "trixdb-micronaut"
            ) + "    </modules>"
            text, count = re.subn(r"    <modules>.*?</modules>", modules, text, count=1, flags=re.S)
            if count != 1:
                raise ValueError("Missing parent module list")
        target.write_text(text, encoding="utf-8")

    pom(source / "pom.xml", dest / "pom.xml", parent=True)
    shutil.copyfile(source / "LICENSE", dest / "LICENSE")
    shutil.copyfile(source / "NOTICE", dest / "NOTICE")
    for module in (*MODULES, "release-consumer"):
        target = dest / module
        target.mkdir()
        pom(source / module / "pom.xml", target / "pom.xml")
        shutil.copytree(source / module / "src", target / "src")
    shutil.copytree(generated, dest / "trixdb-native/generated/io")
    shutil.copytree(native, dest / "trixdb-native/target/release-native")
    (dest / "scripts").mkdir()
    shutil.copyfile(source / "scripts/collect-maven-release.py", dest / "scripts/collect-maven-release.py")
    golden = args.destination / "crates/trixdb-ffi/tests/data/packed-v1.hex"
    golden.parent.mkdir(parents=True)
    shutil.copyfile(source / "../../crates/trixdb-ffi/tests/data/packed-v1.hex", golden)
    print(dest)


if __name__ == "__main__":
    main()

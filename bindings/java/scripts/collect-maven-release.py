"""Collect locally built Maven artifacts without signing or publishing.

Usage: python collect-maven-release.py <empty-output-directory>
Run after the release-artifacts Maven build. With --only RID it takes a bundle
of that platform alone, and adds one JAR holding the driver, the bindings and the
library, for use without a dependency manager.
"""

import argparse
import hashlib
import json
from pathlib import Path
import shutil
import xml.etree.ElementTree as ET
import zipfile


MODULES = ("trixdb-native", "trixdb-jdbc", "trixdb-flyway", "trixdb-micronaut")
NS = {"m": "http://maven.apache.org/POM/4.0.0"}
NATIVE_FILES = {
    "win-x86": "windows-x86/trixdb_ffi_jni.dll",
    "win-x64": "windows-x86_64/trixdb_ffi_jni.dll",
    "linux-x64": "linux-x86_64/libtrixdb_ffi_jni.so",
    "linux-arm64": "linux-aarch64/libtrixdb_ffi_jni.so",
}


def sha256(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def standalone(jars, output):
    """Merge JARs whose entries do not disagree."""
    seen = {}
    with zipfile.ZipFile(output, "w", zipfile.ZIP_DEFLATED) as merged:
        for path in jars:
            with zipfile.ZipFile(path) as jar:
                for entry in jar.infolist():
                    # Each module describes itself. The merged JAR is neither.
                    if entry.is_dir() or entry.filename.startswith("META-INF/maven/"):
                        continue
                    content = jar.read(entry)
                    if entry.filename not in seen:
                        seen[entry.filename] = content
                        merged.writestr(entry, content, zipfile.ZIP_DEFLATED)
                    elif seen[entry.filename] != content:
                        raise ValueError(f"JARs disagree on {entry.filename}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    parser.add_argument("--only", choices=NATIVE_FILES, metavar="RID",
                        help="Collect local main JARs for a bundle of one platform")
    args = parser.parse_args()
    root = Path(__file__).resolve().parent.parent
    version = ET.parse(root / "pom.xml").findtext("m:version", namespaces=NS)
    if not version:
        raise ValueError("Missing parent version")
    if args.output.exists() and any(args.output.iterdir()):
        raise ValueError("Output directory must be empty")
    files = [(root / "pom.xml", f"trixdb-java-parent-{version}.pom")]
    for module in MODULES:
        base = f"{module}-{version}"
        files.append((root / module / "pom.xml", base + ".pom"))
        suffixes = (".jar",) if args.only else (".jar", "-sources.jar", "-javadoc.jar")
        for suffix in suffixes:
            files.append((root / module / "target" / (base + suffix), base + suffix))
    for source, _ in files:
        if not source.is_file():
            raise FileNotFoundError(source)
    native_jar = root / "trixdb-native" / "target" / f"trixdb-native-{version}.jar"
    with zipfile.ZipFile(native_jar) as jar:
        actual = {name for name in jar.namelist()
                  if name.startswith("native/") and name.endswith((".dll", ".so", ".dylib"))}
        expected = (NATIVE_FILES[args.only],) if args.only else tuple(NATIVE_FILES.values())
        if actual != {"native/" + name for name in expected}:
            raise ValueError(f"Unexpected JNI resources: {actual}")
        manifest = json.loads(jar.read("native/native-manifest.json"))
        for name in expected:
            entry = "native/" + name
            digest = hashlib.sha256(jar.read(entry)).hexdigest()
            matches = [v for v in manifest.values() if v["resource"] == name]
            if len(matches) != 1 or matches[0]["sha256"] != digest:
                raise ValueError(f"Native manifest mismatch: {entry}")
    args.output.mkdir(parents=True, exist_ok=True)
    hashes = {}
    for source, name in files:
        target = args.output / name
        shutil.copyfile(source, target)
        hashes[name] = sha256(target)
    if args.only:
        name = f"trixdb-{version}-{args.only}.jar"
        standalone([args.output / f"{module}-{version}.jar" for module in ("trixdb-jdbc", "trixdb-native")],
                   args.output / name)
        hashes[name] = sha256(args.output / name)
    (args.output / "sha256.json").write_text(
        json.dumps(hashes, indent=2) + "\n", encoding="utf-8"
    )
    print(args.output.resolve())


if __name__ == "__main__":
    main()

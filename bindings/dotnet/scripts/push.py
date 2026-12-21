"""Push the two verified 0.1.1 packages to nuget.org. Read the API key from stdin."""
import argparse
import getpass
import http.client
from pathlib import Path
import secrets
import ssl
import sys
import xml.etree.ElementTree as ET
import zipfile

PACKAGES = ("TrixDB", "TrixDB.EntityFrameworkCore")
VERSION = "0.1.1"


def validate(path, package, version=VERSION):
    with zipfile.ZipFile(path) as archive:
        root = ET.fromstring(archive.read(f"{package}.nuspec"))
    ns = {"n": root.tag.split("}")[0].lstrip("{")}
    metadata = root.find("n:metadata", ns)
    if (metadata is None or metadata.findtext("n:id", namespaces=ns) != package
            or metadata.findtext("n:version", namespaces=ns) != version):
        raise ValueError("Unexpected package identity")


def push(path, key):
    boundary = "trixdb-" + secrets.token_hex(24)
    prefix = (f"--{boundary}\r\n"
              'Content-Disposition: form-data; name="package"; filename="package.nupkg"\r\n'
              "Content-Type: application/octet-stream\r\n\r\n").encode("ascii")
    suffix = f"\r\n--{boundary}--\r\n".encode("ascii")
    # http.client does not follow redirects. The key is sent only to this host.
    connection = http.client.HTTPSConnection(
        "www.nuget.org", timeout=180, context=ssl.create_default_context())
    try:
        connection.putrequest("PUT", "/api/v2/package")
        connection.putheader("X-NuGet-ApiKey", key)
        connection.putheader("Content-Type", f"multipart/form-data; boundary={boundary}")
        connection.putheader("Content-Length", str(len(prefix) + path.stat().st_size + len(suffix)))
        connection.endheaders()
        connection.send(prefix)
        with path.open("rb") as package:
            while chunk := package.read(1024 * 1024):
                connection.send(chunk)
        connection.send(suffix)
        return connection.getresponse().status
    finally:
        connection.close()


def main(packages=PACKAGES, version=VERSION):
    parser = argparse.ArgumentParser()
    parser.add_argument("--packages", type=Path, required=True)
    parser.add_argument("--execute", action="store_true", help="Authorize upload")
    args = parser.parse_args()
    if not args.execute:
        parser.error("--execute is required for publication")
    paths = [args.packages / f"{package}.{version}.nupkg" for package in packages]
    try:
        for path, package in zip(paths, packages):
            validate(path, package, version)
    except (OSError, ValueError, KeyError, ET.ParseError, zipfile.BadZipFile):
        sys.exit("Package validation failed; nothing uploaded.")
    if sys.stdin.isatty():
        key = getpass.getpass("NuGet API key: ")
    else:
        key = sys.stdin.buffer.readline(4097).rstrip(b"\r\n").decode("ascii", errors="strict")
    if not key or len(key) > 4096 or not all(33 <= ord(c) <= 126 for c in key):
        sys.exit("Invalid API key input; nothing uploaded.")
    for path in paths:
        try:
            status = push(path, key)
        except Exception:
            sys.exit(f"{path.name}: transport failed; check nuget.org before retrying.")
        if status not in (201, 202):
            sys.exit(f"{path.name}: HTTP {status}; check nuget.org before retrying.")
        print(f"{path.name}: HTTP {status}", flush=True)


if __name__ == "__main__":
    main()

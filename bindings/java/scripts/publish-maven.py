"""Sign a collected Maven release and publish it on Maven Central.

    python publish-maven.py JARS --credentials DIRECTORY [--execute]

JARS is the output of collect-maven-release.py. DIRECTORY holds the signing key
as maven-central-private.asc, without a passphrase, and a Central Portal token
as sonatype-credentials.xml with <username> and <password>. Neither is printed
or copied anywhere else, except into a keyring that is deleted at the end.
Without --execute it signs and checks, and uploads nothing.
"""

import argparse
import base64
import hashlib
import io
import json
from pathlib import Path
import secrets
import shutil
import subprocess
import tempfile
import time
import urllib.error
import urllib.request
import xml.etree.ElementTree as ET
import zipfile

GROUP = "com.levyks"
PARENT = "trixdb-java-parent"
API = "https://central.sonatype.com/api/v1/publisher"
NS = {"m": "http://maven.apache.org/POM/4.0.0"}


def release_files(jars):
    """The artifact each file belongs to, after comparing it with its hash."""
    hashes = json.loads((jars / "sha256.json").read_text(encoding="utf-8"))
    parent = next(name for name in hashes if name.startswith(PARENT + "-"))
    version = parent.removeprefix(PARENT + "-").removesuffix(".pom")
    if "SNAPSHOT" in version:
        raise SystemExit("A snapshot cannot be published")
    found = []
    for name, expected in hashes.items():
        if hashlib.sha256((jars / name).read_bytes()).hexdigest() != expected:
            raise SystemExit(f"{name} is not the file that was collected")
        artifact = name[: name.index("-" + version)]
        if name.endswith(".pom"):
            pom = ET.parse(jars / name)
            own = [pom.findtext(f"m:{tag}", namespaces=NS) or pom.findtext(f"m:parent/m:{tag}", namespaces=NS)
                   for tag in ("groupId", "artifactId", "version")]
            if own != [GROUP, artifact, version]:
                raise SystemExit(f"{name} describes {own}")
        found.append((artifact, jars / name))
    for artifact in {artifact for artifact, _ in found}:
        endings = {path.name.removeprefix(f"{artifact}-{version}") for a, path in found if a == artifact}
        wanted = {".pom"} if artifact == PARENT else {".pom", ".jar", "-sources.jar", "-javadoc.jar"}
        if endings != wanted:
            raise SystemExit(f"{artifact} has {sorted(endings)}")
    return version, found


def sign(files, key):
    """A detached signature for each file."""
    git = Path(shutil.which("git") or "").parents[1] / "usr/bin/gpg.exe"
    gpg = str(git) if git.is_file() else shutil.which("gpg")
    if not gpg:
        raise SystemExit("gpg is missing")
    tool = lambda name: str(Path(gpg).with_name(name + Path(gpg).suffix))

    def posix(path):
        # The gpg of Git for Windows takes only its own kind of path.
        converter = Path(tool("cygpath"))
        return subprocess.check_output([str(converter), "-u", str(path)], text=True).strip() if converter.is_file() else str(path)

    with tempfile.TemporaryDirectory(prefix="trixdb-sign-", ignore_cleanup_errors=True) as home:
        def run(*arguments, data=None):
            done = subprocess.run([gpg, "--homedir", posix(home), "--batch", "--no-tty", *arguments], input=data, capture_output=True)
            if done.returncode:
                raise SystemExit(f"gpg {arguments[0]} failed")
            return done.stdout

        try:
            run("--import", data=key.read_bytes())
            signatures = []
            for _, path in files:
                signature = run("--pinentry-mode", "loopback", "--passphrase", "", "--armor", "--detach-sign", data=path.read_bytes())
                proof = Path(home) / "signature.asc"
                proof.write_bytes(signature)
                run("--verify", posix(proof), "-", data=path.read_bytes())
                signatures.append(signature)
            return signatures
        finally:
            subprocess.run([tool("gpgconf"), "--homedir", posix(home), "--kill", "gpg-agent"], capture_output=True)


def bundle(version, files, signatures):
    out = io.BytesIO()
    with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as archive:
        for (artifact, path), signature in zip(files, signatures):
            name = f"{GROUP.replace('.', '/')}/{artifact}/{version}/{path.name}"
            data = path.read_bytes()
            archive.writestr(name, data)
            archive.writestr(name + ".asc", signature)
            for algorithm in ("md5", "sha1", "sha256", "sha512"):
                archive.writestr(f"{name}.{algorithm}", hashlib.new(algorithm, data).hexdigest())
    return out.getvalue()


class NoRedirect(urllib.request.HTTPRedirectHandler):
    """The token is for one host."""

    def redirect_request(self, *_):
        return None


def post(token, path, data=b"", content="application/octet-stream"):
    request = urllib.request.Request(API + path, data=data, method="POST",
                                     headers={"Authorization": "Bearer " + token, "Content-Type": content})
    try:
        with urllib.request.build_opener(NoRedirect).open(request, timeout=900) as response:
            return response.read().decode()
    except urllib.error.HTTPError as error:
        raise SystemExit(f"Central answered HTTP {error.code}") from None


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("jars", type=Path)
    parser.add_argument("--credentials", type=Path, required=True)
    parser.add_argument("--execute", action="store_true", help="upload and publish, which cannot be undone")
    args = parser.parse_args()
    version, files = release_files(args.jars)
    print(f"Signing {len(files)} files of {version}", flush=True)
    data = bundle(version, files, sign(files, args.credentials / "maven-central-private.asc"))
    print(f"Signed and checked, {len(data) / 1e6:.0f} MB", flush=True)
    if not args.execute:
        print("Nothing was uploaded: add --execute to publish")
        return
    login = ET.parse(args.credentials / "sonatype-credentials.xml").getroot()
    token = base64.b64encode(f"{login.findtext('username')}:{login.findtext('password')}".encode()).decode()
    boundary = "trixdb-" + secrets.token_hex(16)
    head = (f'--{boundary}\r\nContent-Disposition: form-data; name="bundle"; filename="trixdb-{version}.zip"\r\n'
            "Content-Type: application/zip\r\n\r\n").encode()
    body = head + data + f"\r\n--{boundary}--\r\n".encode()
    deployment = post(token, f"/upload?publishingType=AUTOMATIC&name=trixdb-{version}", body,
                      "multipart/form-data; boundary=" + boundary).strip()
    print(f"Uploaded as {deployment}. Central checks it now, which takes some minutes.", flush=True)
    seen = None
    for _ in range(180):
        status = json.loads(post(token, "/status?id=" + deployment))
        if status["deploymentState"] != seen:
            seen = status["deploymentState"]
            print(seen, flush=True)
        if seen == "PUBLISHED":
            return
        if seen == "FAILED":
            raise SystemExit(json.dumps(status.get("errors"), indent=2))
        time.sleep(10)
    print("Still at work: look at https://central.sonatype.com/publishing/deployments")


if __name__ == "__main__":
    main()

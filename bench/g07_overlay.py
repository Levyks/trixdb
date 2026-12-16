"""Overlay the G07 bench tools on another revision's worktree (default: the
last pre-G08 commit b773fc0) so the same tools measure both trees.

    python -B bench/g07_overlay.py create  [--rev b773fc0] [--dir ../trixdb-wt-prega]
    python -B bench/g07_overlay.py refresh [--dir ...]   # re-copy tool files into an existing overlay worktree
    python -B bench/g07_overlay.py remove  [--dir ../trixdb-wt-prega]

`create` makes a detached worktree next to the repository (so ../tnswire
resolves), applies bench/patches/*.patch (build-only fixes, recorded by hash),
copies the tool files and writes bench/overlay.json in the worktree. A tree
without crates/trixdb-ir predates the engine API the tools are written against,
so bench/patches/tools/pre-g08-api.patch is applied to the copied files (same
workloads, that tree's own entry points; recorded by hash too). build.rs
embeds that file in every report's manifest, so a report states the base
revision, the patch hashes and the overlay file hashes explicitly; it never
claims a clean checkout. bench/Cargo.lock is not copied (the old tree resolves
its own); build without --locked there the first time.
"""
import argparse, hashlib, json, pathlib, subprocess, sys

ROOT = pathlib.Path(__file__).resolve().parents[1]
FILES = ["bench/Cargo.toml", "bench/build.rs", "bench/src/bin/layer_baseline.rs", "bench/src/bin/g07_compare.rs"]
DIRS = ["bench/src/g07"]


def sha(path):
    return hashlib.sha256(pathlib.Path(path).read_bytes()).hexdigest()


def patch_bytes(path):
    """The patch as committed: an autocrlf checkout rewrites it to CRLF, which
    `git apply` rejects against LF sources."""
    return pathlib.Path(path).read_bytes().replace(b"\r\n", b"\n")


def apply_patch(path, target):
    subprocess.run(["git", "apply", "--whitespace=nowarn", "-"], cwd=target, check=True, input=patch_bytes(path))


def tool_patches(target):
    """Patches for the copied tool files, needed by trees older than the tools' engine API."""
    if (target / "crates/trixdb-ir").exists():
        return []
    return [ROOT / "bench/patches/tools/pre-g08-api.patch"]


def patch_record(path):
    return {"file": path.name, "sha256": hashlib.sha256(patch_bytes(path)).hexdigest()}


def git(*args, cwd=ROOT):
    return subprocess.run(["git", *args], cwd=cwd, check=True, capture_output=True, text=True).stdout.strip()


def create(rev, target, refresh=False):
    if refresh:
        base = git("rev-parse", "HEAD", cwd=target)
        patches = [patch_record(p) for p in sorted((ROOT / "bench/patches").glob("*.patch"))]
    else:
        if target.exists():
            sys.exit(f"{target} exists; remove it first")
        # LF checkout, so the committed patches match the sources they edit.
        git("-c", "core.autocrlf=false", "worktree", "add", "--detach", str(target), rev)
        base = git("rev-parse", "HEAD", cwd=target)
        patches = []
        for patch in sorted((ROOT / "bench/patches").glob("*.patch")):
            apply_patch(patch, target)
            patches.append(patch_record(patch))
    srcs = list(FILES)
    for d in DIRS:
        srcs += sorted(str(p.relative_to(ROOT)).replace("\\", "/") for p in (ROOT / d).rglob("*") if p.is_file())
    for rel in srcs:
        dst = target / rel
        dst.parent.mkdir(parents=True, exist_ok=True)
        # LF, so the tool patches apply whatever this checkout's line endings are.
        dst.write_bytes(patch_bytes(ROOT / rel))
    for patch in tool_patches(target):
        apply_patch(patch, target)
        patches.append(patch_record(patch))
    files = [{"path": rel, "sha256": sha(target / rel)} for rel in srcs]
    overlay = {
        "base_revision": base,
        "base_note": "clean checkout of base_revision plus the build-only and tool-adaptation patches below; not a pristine tree",
        "patches": patches,
        "overlay_from_revision": git("rev-parse", "HEAD"),
        "overlay_files": files,
    }
    (target / "bench/overlay.json").write_text(json.dumps(overlay, indent=1))
    print(json.dumps({k: overlay[k] for k in ("base_revision", "patches", "overlay_from_revision")}, indent=1))
    print(f"\nbuild: python -B review/roadmap/check.py bench 3000 build --release --bin layer_baseline --bin g07_compare   (cwd {target})")


def remove(target):
    git("worktree", "remove", "--force", str(target))
    print("removed", target)


if __name__ == "__main__":
    ap = argparse.ArgumentParser()
    ap.add_argument("action", choices=["create", "refresh", "remove"])
    ap.add_argument("--rev", default="b773fc0")
    ap.add_argument("--dir", default=str(ROOT.parent / "trixdb-wt-prega"))
    a = ap.parse_args()
    d = pathlib.Path(a.dir).resolve()
    remove(d) if a.action == "remove" else create(a.rev, d, a.action == "refresh")

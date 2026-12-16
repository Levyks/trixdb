#!/usr/bin/env python3
"""Packaging verification (staged-consumer form).

Publication is forbidden and the internal crates are not on crates.io, so
`cargo package` cannot resolve rewritten manifests offline — that residue is
the documented publish-time gate. What CAN be verified today, and what this
script proves, is the substantive risk behind finding H: that every publishable
crate can be staged standalone, outside the workspace, with concrete dependency
versions, and that a clean consumer depending only on released-style
coordinates can use the library with default features and with `tns`.

Method: copy each publishable crate's sources into a staging dir, rewrite the
manifest exactly as `cargo package` does (workspace inheritance resolved to
concrete values, workspace deps resolved to versions, internal paths dropped),
also stage the path-patched dependencies (`tnswire`, `opensrv-mysql`,
`oracle-rs`), then build and run a consumer binary that depends on
`trixdb = "0.1.0"` with `[patch.crates-io]` aimed at the staged copies.

Usage: python -B review/release/stage_packages.py
"""

import json
import shutil
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent
TNSWIRE = ROOT.parent / "tnswire"
WORKSPACE_CRATES = [
    "trixdb-core",
    "trixdb-ir",
    "trixdb-storage",
    "trixdb-catalog",
    "trixdb-rowstore",
    "trixdb-planner",
    "trixdb-executor",
    "trixdb-frontend-support",
    "trixdb-dialect-oracle",
    "trixdb-dialect-mysql",
    "trixdb-engine",
    "trixdb-server-tns",
    "trixdb-server-mysql",
    "trixdb",
]
PATH_PACKAGES = {
    "tnswire": TNSWIRE,
    "opensrv-mysql": ROOT / "vendor" / "opensrv-mysql",
    "oracle-rs": ROOT / "vendor" / "oracle-rs",
}
VERSION = "0.1.0"


def run(cmd, cwd, check=True):
    proc = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True)
    if check and proc.returncode != 0:
        print(proc.stdout[-1500:])
        print(proc.stderr[-3000:], file=sys.stderr)
        raise SystemExit(f"FAILED: {' '.join(cmd)}")
    return proc


def load_workspace():
    root = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))
    package = root["workspace"]["package"]
    deps = root["workspace"]["dependencies"]
    return package, deps


def package_version(manifest_path, fallback):
    manifest = tomllib.loads(manifest_path.read_text(encoding="utf-8"))
    version = manifest["package"]["version"]
    if isinstance(version, dict):
        return fallback
    return version


def render_dep(spec, crate_dir, ws_package):
    """Render a dependency spec as a concrete published-style one."""
    if isinstance(spec, str):
        return f'{{ version = "{spec}" }}'
    parts = []
    if "version" in spec:
        parts.append(f'version = "{spec["version"]}"')
    elif spec.get("path"):
        target = (crate_dir / spec["path"]).resolve()
        parts.append(f'version = "{package_version(target / "Cargo.toml", ws_package["version"])}"')
    if spec.get("features"):
        feats = ", ".join(f'"{f}"' for f in spec["features"])
        parts.append(f"features = [{feats}]")
    if spec.get("optional"):
        parts.append("optional = true")
    if spec.get("default-features") is False or spec.get("default_features") is False:
        parts.append("default-features = false")
    return "{ " + ", ".join(parts) + " }"


def rewrite_manifest(crate_dir, out_dir, ws_package, ws_deps):
    text = (crate_dir / "Cargo.toml").read_text(encoding="utf-8")
    manifest = tomllib.loads(text)
    lines = []
    lines.append("[package]")
    lines.append(f'name = "{manifest["package"]["name"]}"')
    lines.append(f'version = "{ws_package["version"]}"')
    lines.append(f'edition = "{ws_package["edition"]}"')
    lines.append(f'license = "{ws_package["license"]}"')
    lines.append(f'repository = "{ws_package["repository"]}"')
    if manifest["package"].get("publish") is False:
        lines.append("publish = false")
    lines.append("")

    def emit_deps(section, deps):
        if not deps:
            return
        lines.append(f"[{section}]")
        for name, spec in deps.items():
            if isinstance(spec, dict) and spec.get("workspace"):
                base = ws_deps.get(name)
                if base is None:
                    raise SystemExit(f"{crate_dir}: workspace dep {name} missing from workspace table")
                # Member-level extras (optional, features) merge over the
                # workspace spec, mirroring cargo's inheritance rules.
                if isinstance(base, str):
                    merged = {"version": base}
                else:
                    merged = dict(base)
                for key, value in spec.items():
                    if key == "workspace":
                        continue
                    if key == "features":
                        merged["features"] = list(dict.fromkeys(merged.get("features", []) + list(value)))
                    else:
                        merged[key] = value
                lines.append(f"{name} = {render_dep(merged, crate_dir, ws_package)}")
            elif isinstance(spec, str):
                lines.append(f'{name} = {{ version = "{spec}" }}')
            elif isinstance(spec, dict):
                rendered = render_dep(spec, crate_dir, ws_package)
                lines.append(f"{name} = {rendered}")
            else:
                raise SystemExit(f"unsupported dep form for {name}: {spec!r}")
        lines.append("")

    emit_deps("dependencies", manifest.get("dependencies"))
    emit_deps("dev-dependencies", manifest.get("dev-dependencies"))
    emit_deps("build-dependencies", manifest.get("build-dependencies"))
    for target, tables in manifest.get("target", {}).items():
        for kind in ("dependencies", "dev-dependencies", "build-dependencies"):
            deps = tables.get(kind)
            if deps:
                emit_deps(f"target.{json.dumps(target)}.{kind}", deps)
    if manifest.get("features"):
        lines.append("[features]")
        for name, values in manifest["features"].items():
            rendered = ", ".join(f'"{v}"' for v in values)
            lines.append(f"{name} = [{rendered}]")
        lines.append("")
    out_dir.mkdir(parents=True, exist_ok=True)
    (out_dir / "Cargo.toml").write_text("\n".join(lines), encoding="utf-8")


def copy_sources(crate_dir, out_dir):
    """Copy package-relevant sources, mirroring cargo's default inclusion."""
    for item in crate_dir.rglob("*"):
        rel = item.relative_to(crate_dir)
        if any(part in {"target", ".git"} for part in rel.parts):
            continue
        if item.is_dir():
            continue
        if item.name in {"Cargo.toml", "Cargo.lock"} and rel == Path(item.name):
            continue
        dest = out_dir / rel
        dest.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(item, dest)


def stage():
    ws_package, ws_deps = load_workspace()
    staged = ROOT / "target" / "staged-packages"
    if staged.exists():
        shutil.rmtree(staged)
    staged.mkdir(parents=True)
    paths = {}
    for crate in WORKSPACE_CRATES:
        crate_dir = ROOT / "crates" / crate
        out = staged / crate
        copy_sources(crate_dir, out)
        rewrite_manifest(crate_dir, out, ws_package, ws_deps)
        paths[crate] = out
    for name, source in PATH_PACKAGES.items():
        if not source.is_dir():
            raise SystemExit(f"missing path dependency source: {source}")
        out = staged / name
        copy_sources(source, out)
        shutil.copy2(source / "Cargo.toml", out / "Cargo.toml")
        paths[name] = out
    return paths


def build_consumer(paths, features):
    consumer = Path(tempfile.mkdtemp(prefix="trixdb-consumer-")) / "consumer"
    consumer.mkdir(parents=True)
    feature_spec = f', features = ["{features}"]' if features else ""
    patch = "\n".join(
        '{} = {{ path = "{}" }}'.format(name, str(path).replace("\\", "/"))
        for name, path in sorted(paths.items())
    )
    (consumer / "Cargo.toml").write_text(
        f"""[package]
name = "consumer"
version = "0.0.0"
edition = "2021"

[dependencies]
trixdb = {{ version = "{VERSION}"{feature_spec} }}

[workspace]

[patch.crates-io]
{patch}
""",
        encoding="utf-8",
    )
    src = consumer / "src"
    src.mkdir()
    (src / "main.rs").write_text(
        """use trixdb::{Database, DbError, Outcome, Value};

fn main() -> Result<(), DbError> {
    let db = Database::in_memory()?;
    let mut session = db.session()?;
    session.execute("CREATE TABLE smoke(id NUMBER PRIMARY KEY, v VARCHAR2(10))", &[])?;
    session.execute("INSERT INTO smoke VALUES(1, 'a')", &[])?;
    session.commit()?;
    let Outcome::Rows(rows) = session.execute("SELECT v FROM smoke WHERE id = 1", &[])?.outcome else {
        panic!("expected rows");
    };
    let rows = rows.into_rows()?;
    assert_eq!(rows[0].values[0], Value::Varchar("a".into()));
    println!("consumer ok");
    Ok(())
}
""",
        encoding="utf-8",
    )
    label = features or "default"
    proc = run(["cargo", "run", "--offline"], cwd=consumer, check=False)
    if proc.returncode != 0 or "consumer ok" not in proc.stdout:
        print(proc.stdout[-1500:])
        print(proc.stderr[-3000:], file=sys.stderr)
        raise SystemExit(f"consumer build/run FAILED ({label})")
    print(f"consumer verified ({label})")
    shutil.rmtree(consumer.parent, ignore_errors=True)


def main():
    paths = stage()
    print(f"staged {len(paths)} crates")
    build_consumer(paths, "")
    build_consumer(paths, "tns")
    print("PACKAGING GATE PASS")


if __name__ == "__main__":
    main()

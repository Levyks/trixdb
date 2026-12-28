"""Generate C# bindings, correcting BoltFFI 0.33.1's Release name collision."""
from pathlib import Path
import subprocess
import sys

root = Path(__file__).resolve().parents[3]
ffi = root / "crates" / "trixdb-ffi"
generated = root / "bindings" / "dotnet" / "generated"
if "--lifetime-only" not in sys.argv:
    if "--existing" not in sys.argv:
        subprocess.run(["boltffi", "generate", "csharp", "--cargo-arg=--features", "--cargo-arg=listeners",
                        "--deny-skipped"], cwd=ffi, check=True)
    generated = root / "bindings" / "dotnet" / "generated"
    native = generated / "TrixNative.cs"
    text = native.read_text(encoding="utf-8")
    for name in ("TrixSession", "TrixPrepared", "TrixTemplate"):
        old = f"extern FfiStatus Native{name}Release("
        if text.count(old) != 1:
            raise RuntimeError(f"Unexpected BoltFFI declaration for {name}")
        text = text.replace(old, f"extern FfiStatus Native{name}Invalidate(")
        path = generated / f"{name}.cs"
        source = path.read_text(encoding="utf-8")
        call = f"FfiStatus status = NativeMethods.Native{name}Release(this.Handle);"
        if source.count(call) != 1 or source.count("private void Release()") != 1:
            raise RuntimeError(f"Unexpected BoltFFI wrapper for {name}")
        source = source.replace(call, f"FfiStatus status = NativeMethods.Native{name}Invalidate(this.Handle);")
        source = source.replace("private void Release()", "private void ReleaseHandle()")
        source = source.replace("=> Release();", "=> ReleaseHandle();").replace("            Release();", "            ReleaseHandle();")
        path.write_text(source, encoding="utf-8")
    native.write_text(text, encoding="utf-8")


# Keep each raw receiver and handle argument alive through its native call.
# Destruction waits for active leases, while cancellation can take a second
# lease on the same token without waiting for execution.
import re

for name in ("TrixDatabase", "TrixSession", "TrixPrepared", "TrixCursor",
             "TrixExecution", "TrixCancelToken", "TrixCancelHandle", "TrixTemplate", "TrixListener"):
    path = generated / f"{name}.cs"
    source = path.read_text(encoding="utf-8")
    if "private void Release()" in source:
        source = source.replace("private void Release()", "private void ReleaseHandle()")
        source = source.replace("=> Release();", "=> ReleaseHandle();").replace("            Release();", "            ReleaseHandle();")
    marker = f"public sealed class {name} : global::System.IDisposable"
    if "private readonly NativeLifetime lifetime" in source or source.count(marker) != 1 or source.count("private void ReleaseHandle()") != 1:
        raise RuntimeError(f"Unexpected lifetime wrapper for {name}")
    opening = marker + "\n    {"
    if source.count(opening) != 1:
        raise RuntimeError(f"Unexpected class body for {name}")
    source = source.replace(opening, opening + "\n        private readonly NativeLifetime lifetime = new();\n"
        "        internal NativeLease AcquireLease() => lifetime.Acquire(this);", 1)
    # Match only generated instance method bodies, whose closing brace is at
    # the class member indentation.
    pattern = r"            ThrowIfDisposed\(\);\n(.*?)(?=^        \})"
    def lease_arguments(match):
        body = match.group(1)
        args = sorted(set(re.findall(r"\b([A-Za-z_][A-Za-z_0-9]*)\.Handle\b", body)) - {"this"})
        leases = "            using var receiverLease = AcquireLease();\n"
        for i, arg in enumerate(args):
            leases += f"            using var argumentLease{i} = {arg}.AcquireLease();\n"
        return leases + "            ThrowIfDisposed();\n" + body
    source, count = re.subn(pattern, lease_arguments, source, flags=re.M | re.S)
    if count == 0:
        raise RuntimeError(f"No native methods found for {name}")
    release_pattern = r"        private void ReleaseHandle\(\)\n        \{(.*?)\n        \}"
    def close_handle(match):
        return ("        private void ReleaseHandle()\n        {\n"
                "            lifetime.Close(() =>\n            {" +
                match.group(1).replace("\n            ", "\n                ") +
                "\n            });\n        }")
    source, count = re.subn(release_pattern, close_handle, source, count=1, flags=re.S)
    if count != 1:
        raise RuntimeError(f"Unexpected release body for {name}")
    path.write_text(source, encoding="utf-8")

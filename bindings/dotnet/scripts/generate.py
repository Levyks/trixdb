"""Generate C# bindings, correcting BoltFFI 0.32.1's Release name collision."""
from pathlib import Path
import subprocess
import sys

root = Path(__file__).resolve().parents[3]
ffi = root / "crates" / "trixdb-ffi"
if "--existing" not in sys.argv:
    subprocess.run(["boltffi", "generate", "csharp", "--deny-skipped"], cwd=ffi, check=True)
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


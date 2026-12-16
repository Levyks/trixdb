# Tooling request — BoltFFI 0.32.1 MSVC `/WHOLEARCHIVE` duplicate raw-dylib import descriptors (B6)

**Status:** reported upstream to `boltffi/boltffi`; local clean-link workaround is in `bindings/java/scripts/build-native.ps1`.
**Owner:** BoltFFI CLI (`pack/java/link.rs` MSVC JNI link step).
**Reproducer:** [`reproduce.ps1`](reproduce.ps1) (runs `boltffi pack java --deny-skipped` in `crates/trixdb-ffi` with no `LINK` suppression).

## Observed failure

On Windows x86_64 with Visual Studio 2022 Build Tools MSVC 14.44, BoltFFI 0.32.1, rustc 1.98.0, JDK 21, running from `crates/trixdb-ffi`:

```powershell
boltffi pack java --deny-skipped
```

fails during the desktop JNI link step:

```text
trixdb_ffi.lib(api-ms-win-core-synch-l1-2-0.dll) : error LNK2005:
  __IMPORT_DESCRIPTOR_api-ms-win-core-synch-l1-2-0 already defined in
  trixdb_ffi.lib(api-ms-win-core-synch-l1-2-0.dll)
trixdb_ffi.lib(api-ms-win-core-synch-l1-2-0.dll) : error LNK2005:
  __NULL_IMPORT_DESCRIPTOR_api-ms-win-core-synch-l1-2-0 already defined ...
trixdb_ffi.lib(api-ms-win-core-synch-l1-2-0.dll) : error LNK2005:
  api-ms-win-core-synch-l1-2-0_NULL_THUNK_DATA already defined ...
... fatal error LNK1169: one or more multiply defined symbols found
error: command failed: desktop linker failed to compile JNI library for 'windows-x86_64'
```

The failing linker command includes `/WHOLEARCHIVE:C:\...\target\x86_64-pc-windows-msvc\debug\trixdb_ffi.lib` emitted by BoltFFI's `msvc_style_jni_linker_args` (`pack/java/link.rs`, `JvmNativeLinkInput::Staticlib` branch).

## Root cause captured from the archive

Parsing the COFF archive `trixdb_ffi.lib` shows two identical sets of raw-dylib import object members (both named `api-ms-win-core-synch-l1-2-0.dll`, at archive member indices 1357 and 1910, plus `bcryptprimitives.dll` sets). One set comes from Rust `std`, and the other from cargo `windows-link 0.2.1` (pulled by `sqlparser -> recursive -> stacker -> windows-sys 0.61.2 -> windows-link`). Both sets define the same `__IMPORT_DESCRIPTOR_*`, `__NULL_IMPORT_DESCRIPTOR_*` and NULL thunk symbols.

Without `/WHOLEARCHIVE`, ordinary archive resolution links the JNI DLL cleanly (the `jni_glue.obj` references pull the needed Rust objects), with cargo's reported `native-static-libs` (`bcrypt.lib advapi32.lib legacy_stdio_definitions.lib kernel32.lib ntdll.lib userenv.lib ws2_32.lib dbghelp.lib`) and no global suppression. BoltFFI's `/WHOLEARCHIVE` forces both copies of the raw-dylib import descriptors to be linked, producing LNK2005 even when the application has no duplicate symbols of its own.

## Expected behavior / suggested fix

BoltFFI should not pass `/WHOLEARCHIVE:<rust staticlib>` on MSVC for a JNI glue object that already references the exported Rust entry points. Use normal archive resolution plus the static library's reported native system libraries (or selectively keep only required symbols/sections); alternatively deduplicate identical import objects before linking or use an export/symbol-driven link. Ordinary linking should succeed without `LINK=/FORCE:MULTIPLE`.

A minimal reproduction needs a Rust `staticlib`/`cdylib` BoltFFI crate whose dependency graph includes cargo's `windows-link` (e.g. any crate pulling `windows-sys 0.61.x`) on Windows x86_64; the Rust std bundled copy and cargo copy both enter the staticlib. TrixDB's full reproducer is `crates/trixdb-ffi` and the command above.

## Workaround in this repository

`bindings/java/scripts/build-native.ps1` runs `boltffi generate java --deny-skipped` (pinned generator) and then links the same staticlib with ordinary MSVC archive resolution plus cargo's `native-static-libs`, producing one self-contained `trixdb_ffi_jni.dll` without `/WHOLEARCHIVE` or `/FORCE:MULTIPLE`. `bindings/requests/boltffi-wholearchive/reproduce.ps1` reproduces the defect in `boltffi pack java --deny-skipped` itself.

Upstream report: https://github.com/boltffi/boltffi/issues/1116

# Native release builds

Build the C ABI and JNI libraries from the same TrixDB revision and pinned
siblings `../tnswire` and `../mysqlwire`. The scripts use the release profile and
`native-package` feature. It includes both listeners and the native allocator.
The standalone libraries install no Rust debug logger, so this feature caps
release `log` output at INFO to avoid linking the recursive AST debug formatter.
Rust applications can enable `listeners` independently for full logging. ABI 3 consumers must ship with matching native
libraries. The JNI library statically links the same Rust library used to
produce the C ABI library.

Install Rust targets for the requested platforms, the BoltFFI 0.33.1 generator,
and JDK 21. On Windows install Visual Studio C++ x86/x64 tools and the Windows
SDK. Run from the repository root with an existing output directory.

~~~powershell
python -B review/roadmap/check.py root 1800 check --locked --manifest-path crates/trixdb-ffi/Cargo.toml
./review/release/build_native_windows.ps1 -Rid win-x64 -OutputRoot C:/release -JdkHome C:/jdk21
./review/release/build_native_windows.ps1 -Rid win-x86 -OutputRoot C:/release -JdkHome C:/jdk21
~~~

The Windows script generates the JNI sources before building. On Linux,
generate them once from `crates/trixdb-ffi` with
`boltffi generate java --cargo-arg=--features --cargo-arg=listeners --deny-skipped`. Supply GCC, GNU binutils, the GNU
aarch64 cross compiler and sysroot, and the corresponding Rust targets.
The Linux script uses the JDK's platform-independent JNI declarations and
Linux JNI headers.

~~~sh
(cd crates/trixdb-ffi && boltffi generate java --cargo-arg=--features --cargo-arg=listeners --deny-skipped)
sh review/release/build_native_linux.sh linux-x64 /release /opt/jdk21
sh review/release/build_native_linux.sh linux-arm64 /release /opt/jdk21
~~~

Each script records architecture and dependency inspection in `scripts/`
and places libraries under `native/<rid>/`. Build one target at a time.
Linux artifacts target glibc. Verify the minimum required glibc symbol
versions and Windows Visual C++ runtime dependencies on the intended
deployment platforms. Rebuild against an appropriate older sysroot when
support for older systems is required.

## Profile-guided optimization

Both scripts first run `pgo.py`. It builds the library with counters and with
its [training](../../crates/trixdb-ffi/src/pgo_training.rs), has it train, and
hands the compiler what was counted. The
library is then smaller and faster than one built without
([measurements](../../PERFORMANCE.md#profile-guided-release-builds)). This
needs the `llvm-tools` component (`rustup component add llvm-tools`), and
about doubles the build time.

The training covers both dialects, in memory and on disk, prepared and textual
statements, reports, bulk writes, and both listeners driven by
`pgo-client`. The compiler takes what training never runs for rare. When a new
path must be fast, add it there.

A profile fits only the sources, features and toolchain it was made with, and
the platform it was made on. To build for a platform the host cannot run, such
as `linux-arm64` on x64, make the profile there and name it in
`TRIXDB_PGO_PROFILE`. Without one the script says so and builds unprofiled.

## Library size and symbol policy

Run the checked-in release scripts for packaged binaries. The FFI release
profile uses speed optimization, one codegen unit and full LTO. Keep unwinding
enabled for FFI panic containment. Both listeners are part of the released Java
API. An embedded-only build of the standalone C ABI can omit `listeners`, but
must use matching generated bindings. Do not substitute it in the full package.

The Linux linker exports only JNI entry points from the JNI library and
discards unused sections. Consumers of the C ABI use `libtrixdb_ffi.so`.
The build keeps the original ELF files in `symbols/<rid>/` for offline
symbolication and compares dynamic exports before and after stripping.
Archive that directory separately. Only package files from `native/<rid>/`.
Windows uses MSVC reference elimination and identical code folding. Keep
debugging artifacts out of packages on both platforms.

## Updating IANA offsets

The engine uses the names from chrono-tz and a pointer-free projection of
its UTC offsets. This avoids linking abbreviation strings and per-transition
relocations. The checked-in table requires no generator at build time.
When upgrading chrono-tz, review the generated source format, update the
exact workspace pin and the source hash in `zone_offsets.py`, then regenerate
from the crate's `src/prebuilt/timezones.rs`. Check the zone count and
interval count against the new data. The tests compare the offsets with
chrono-tz at both sides of every transition, the epoch and the date limits.

~~~sh
python -B review/release/zone_offsets.py /path/to/chrono-tz-0.10.4/src/prebuilt/timezones.rs
python -B review/roadmap/check.py root 900 test --locked -p trixdb-ir projected_offsets
~~~

# Native release builds

Build the C ABI and JNI libraries from the same TrixDB revision and pinned
sibling `../tnswire`. The scripts use the release profile and
`native-allocator` feature. ABI 3 consumers must ship with matching native
libraries. The JNI library statically links the same Rust library used to
produce the C ABI library.

Install Rust targets for the requested platforms, the BoltFFI 0.32.1 generator,
and JDK 21. On Windows install Visual Studio C++ x86/x64 tools and the Windows
SDK. Run from the repository root with an existing output directory.

~~~powershell
python -B review/roadmap/check.py root 1800 check --locked --manifest-path crates/trixdb-ffi/Cargo.toml
./review/release/build_native_windows.ps1 -Rid win-x64 -OutputRoot C:/release -JdkHome C:/jdk21
./review/release/build_native_windows.ps1 -Rid win-x86 -OutputRoot C:/release -JdkHome C:/jdk21
~~~

The Windows script generates the JNI sources before building. On Linux,
generate them once from `crates/trixdb-ffi` with
`boltffi generate java --deny-skipped`. Supply GCC, GNU binutils, the GNU
aarch64 cross compiler and sysroot, and the corresponding Rust targets.
The Linux script uses the JDK's platform-independent JNI declarations and
Linux JNI headers.

~~~sh
(cd crates/trixdb-ffi && boltffi generate java --deny-skipped)
sh review/release/build_native_linux.sh linux-x64 /release /opt/jdk21
sh review/release/build_native_linux.sh linux-arm64 /release /opt/jdk21
~~~

Each script records architecture and dependency inspection in `scripts/`
and places libraries under `native/<rid>/`. Build one target at a time.
Linux artifacts target glibc. Verify the minimum required glibc symbol
versions and Windows Visual C++ runtime dependencies on the intended
deployment platforms. Rebuild against an appropriate older sysroot when
support for older systems is required.

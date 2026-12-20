#!/bin/sh
set -eu

rid=${1:?usage: build_native_linux.sh linux-x64|linux-arm64 OUTPUT_ROOT JDK_HOME}
out=${2:?missing output root}
jdk=${3:?missing JDK home}
repo=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
case "$rid" in
    linux-x64) target=x86_64-unknown-linux-gnu; cc=gcc; elf='Advanced Micro Devices X86-64' ;;
    linux-arm64)
        target=aarch64-unknown-linux-gnu
        cc=aarch64-linux-gnu-gcc
        elf='AArch64'
        export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
        export CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc
        export AR_aarch64_unknown_linux_gnu=aarch64-linux-gnu-ar
        ;;
    *) echo "Unknown RID $rid" >&2; exit 2 ;;
esac
grep -q '^JAVA_VERSION="21[."]' "$jdk/release" || { echo 'JDK 21 required' >&2; exit 2; }
mkdir -p "$out/native/$rid" "$out/scripts"
cd "$repo"
log="$out/scripts/$rid-build.log"
if ! python3 -B review/roadmap/check.py root 3600 rustc --locked \
    --manifest-path crates/trixdb-ffi/Cargo.toml --lib --target "$target" \
    --release --features native-allocator -- --print native-static-libs >"$log" 2>&1; then
    tail -n 50 "$log" >&2
    exit 1
fi
target_dir="$repo/crates/trixdb-ffi/target/$target/release"
jni="$repo/bindings/java/trixdb-native/generated/jni"
native="$out/native/$rid"
"$cc" -shared -fPIC -O2 -Wl,-z,defs -I"$jni" -I"$jdk/include" -I"$jdk/include/linux" \
    "$jni/jni_glue.c" "$target_dir/libtrixdb_ffi.a" -ldl -lpthread -lm -lrt -lutil \
    -o "$native/libtrixdb_ffi_jni.so"
cp "$target_dir/libtrixdb_ffi.so" "$native/libtrixdb_ffi.so"
for lib in "$native/libtrixdb_ffi.so" "$native/libtrixdb_ffi_jni.so"; do
    audit="$out/scripts/$rid-$(basename "$lib")-elf.txt"
    readelf -W -h -d --dyn-syms --version-info "$lib" > "$audit"
    grep -q "$elf" "$audit" || { echo "Wrong ELF architecture: $lib" >&2; exit 1; }
    grep -q 'boltffi_function_10trixdb_ffi18trixdb_abi_version' "$audit" || {
        echo "Missing ABI export: $lib" >&2; exit 1;
    }
done
grep -q 'Java_io_trixdb_nativeffi_Native_' "$out/scripts/$rid-libtrixdb_ffi_jni.so-elf.txt" || {
    echo 'Missing JNI exports' >&2; exit 1;
}
sha256sum "$native/"*.so

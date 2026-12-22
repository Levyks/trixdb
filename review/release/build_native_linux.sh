#!/bin/sh
set -eu

rid=${1:?usage: build_native_linux.sh linux-x64|linux-arm64 OUTPUT_ROOT JDK_HOME}
out=${2:?missing output root}
jdk=${3:?missing JDK home}
repo=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
case "$rid" in
    linux-x64) target=x86_64-unknown-linux-gnu; cc=gcc; tools=; elf='Advanced Micro Devices X86-64' ;;
    linux-arm64)
        target=aarch64-unknown-linux-gnu
        cc=aarch64-linux-gnu-gcc
        tools=aarch64-linux-gnu-
        elf='AArch64'
        export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER=aarch64-linux-gnu-gcc
        export CC_aarch64_unknown_linux_gnu=aarch64-linux-gnu-gcc
        export AR_aarch64_unknown_linux_gnu=aarch64-linux-gnu-ar
        ;;
    *) echo "Unknown RID $rid" >&2; exit 2 ;;
esac
grep -q '^JAVA_VERSION="21[."]' "$jdk/release" || { echo 'JDK 21 required' >&2; exit 2; }
out=$(mkdir -p "$out" && cd "$out" && pwd)
symbols="$out/symbols/$rid"
mkdir -p "$out/native/$rid" "$out/scripts" "$symbols"
export TRIXDB_CARGO_QUEUE=1
cd "$repo"
log="$out/scripts/$rid-build.log"
# A profile made elsewhere for the same sources, or one made now. A host that
# cannot run the target has to be given one.
profile=${TRIXDB_PGO_PROFILE:-}
if [ -z "$profile" ] && [ "$(rustc -vV | sed -n 's/^host: //p')" = "$target" ]; then
    profile=$(python3 -B review/release/pgo.py "$target" "$repo/crates/trixdb-ffi/target/pgo/$rid")
fi
if [ -n "$profile" ]; then
    # Only the code that does most of the work grows for speed. The default
    # reaches further, for two megabytes and one or two percent.
    export CARGO_ENCODED_RUSTFLAGS="-Cprofile-use=$(realpath "$profile")$(printf '\037')-Cllvm-args=-profile-summary-cutoff-hot=950000"
else
    echo "Building $rid without a profile: set TRIXDB_PGO_PROFILE to one made on that platform" >&2
fi
if ! python3 -B review/roadmap/check.py root 3600 rustc --locked \
    --manifest-path crates/trixdb-ffi/Cargo.toml --lib --target "$target" \
    --release --features native-package -- --print native-static-libs >"$log" 2>&1; then
    tail -n 50 "$log" >&2
    exit 1
fi
target_dir="${CARGO_TARGET_DIR:-$repo/crates/trixdb-ffi/target}/$target/release"
jni="$repo/bindings/java/trixdb-native/generated/jni"
native="$out/native/$rid"
# Keep the JNI boundary narrow. Exporting every Rust symbol in the static
# archive would root otherwise unreachable code during section collection.
"$cc" -shared -fPIC -O2 -Wl,-z,defs,--gc-sections \
    -Wl,--version-script="$repo/review/release/jni.map" -I"$jni" -I"$jdk/include" -I"$jdk/include/linux" \
    "$jni/jni_glue.c" "$target_dir/libtrixdb_ffi.a" -ldl -lpthread -lm -lrt -lutil \
    -o "$symbols/libtrixdb_ffi_jni.so"
cp "$target_dir/libtrixdb_ffi.so" "$symbols/libtrixdb_ffi.so"
for name in libtrixdb_ffi.so libtrixdb_ffi_jni.so; do
    lib="$native/$name"
    "${tools}strip" --strip-unneeded -o "$lib" "$symbols/$name"
    # Compare the whole public ABI, not just a single sentinel entry point.
    "${tools}nm" -D --defined-only -P "$symbols/$name" > "$out/scripts/$rid-$name-before.txt"
    "${tools}nm" -D --defined-only -P "$lib" > "$out/scripts/$rid-$name-after.txt"
    cmp "$out/scripts/$rid-$name-before.txt" "$out/scripts/$rid-$name-after.txt"
    audit="$out/scripts/$rid-$(basename "$lib")-elf.txt"
    readelf -W -h -d --dyn-syms --version-info "$lib" > "$audit"
    grep -q "$elf" "$audit" || { echo "Wrong ELF architecture: $lib" >&2; exit 1; }
    if [ "$name" = libtrixdb_ffi.so ]; then
        grep -q 'boltffi_function_10trixdb_ffi18trixdb_abi_version' "$audit" || {
            echo "Missing ABI export: $lib" >&2; exit 1;
        }
    elif grep -Ev '^(Java_|JNI_OnLoad |JNI_OnUnload )' "$out/scripts/$rid-$name-after.txt"; then
        echo "Unexpected JNI library export" >&2; exit 1
    fi
done
grep -q 'Java_io_trixdb_nativeffi_Native_' "$out/scripts/$rid-libtrixdb_ffi_jni.so-elf.txt" || {
    echo 'Missing JNI exports' >&2; exit 1;
}
sha256sum "$native/"*.so

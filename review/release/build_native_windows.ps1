param(
    [Parameter(Mandatory)][ValidateSet("win-x86", "win-x64")][string]$Rid,
    [Parameter(Mandatory)][string]$OutputRoot,
    [Parameter(Mandatory)][string]$JdkHome
)

$ErrorActionPreference = "Stop"
$env:TRIXDB_CARGO_QUEUE = "1"
$repo = (Resolve-Path (Join-Path $PSScriptRoot "../..")).Path
$output = (Resolve-Path $OutputRoot).Path
$target = if ($Rid -eq "win-x86") { "i686-pc-windows-msvc" } else { "x86_64-pc-windows-msvc" }
$arch = if ($Rid -eq "win-x86") { "x86" } else { "amd64" }
if (!(Select-String -Path (Join-Path $JdkHome "release") -Pattern '^JAVA_VERSION="21[."]' -Quiet)) {
    throw "JdkHome must point to JDK 21"
}
$vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio/Installer/vswhere.exe"
$install = & $vswhere -latest -products "*" -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
if (!$install) { throw "MSVC x86/x64 tools not found" }
$vs = Join-Path $install "Common7/Tools/VsDevCmd.bat"
& cmd.exe /d /s /c "`"$vs`" -arch=$arch -host_arch=amd64 >nul && set" | ForEach-Object {
    if ($_ -match '^([^=]+)=(.*)$') { Set-Item -Path "Env:$($Matches[1])" -Value $Matches[2] }
}
if ($LASTEXITCODE -ne 0) { throw "VsDevCmd failed" }
$env:JAVA_HOME = (Resolve-Path $JdkHome).Path
$env:PATH = "$env:JAVA_HOME/bin;$env:PATH"
$native = Join-Path $output "native/$Rid"
$logs = Join-Path $output "scripts"
$link = Join-Path $repo "crates/trixdb-ffi/target/jni-link/$Rid"
New-Item -ItemType Directory -Force $native, $logs, $link | Out-Null
$log = Join-Path $logs "$Rid-build.log"
Push-Location (Join-Path $repo "crates/trixdb-ffi")
try {
    & boltffi generate java --cargo-arg=--features --cargo-arg=listeners --deny-skipped
    if ($LASTEXITCODE -ne 0) { throw "Java binding generation failed" }
} finally { Pop-Location }
Push-Location $repo
try {
    # A profile made elsewhere for the same sources, or one made now.
    $pgoProfile = $env:TRIXDB_PGO_PROFILE
    if (!$pgoProfile) {
        $pgoProfile = & python -B review/release/pgo.py $target (Join-Path $repo "crates/trixdb-ffi/target/pgo/$Rid")
        if ($LASTEXITCODE -ne 0) { throw "Profiling failed" }
    }
    # Only the code that does most of the work grows for speed. The default
    # reaches further, for two megabytes and one or two percent.
    $env:CARGO_ENCODED_RUSTFLAGS = "-Cprofile-use=$((Resolve-Path $pgoProfile).Path)$([char]0x1f)-Cllvm-args=-profile-summary-cutoff-hot=950000"
    $lines = & python -B review/roadmap/check.py root 3600 rustc --locked --manifest-path crates/trixdb-ffi/Cargo.toml --lib --target $target --release --features native-package -- --print native-static-libs 2>&1
    $exit = $LASTEXITCODE
    $lines | ForEach-Object { "$_" } | Set-Content -Encoding utf8 $log
    if ($exit -ne 0) { throw "Rust build failed. See $log" }
    $note = $lines | ForEach-Object { "$_" } | Where-Object { $_ -match 'native-static-libs:' } | Select-Object -Last 1
    if (!$note) { throw "Rust did not report native-static-libs. See $log" }
    $libs = ($note -replace '^.*native-static-libs:\s*', '').Trim() -split '\s+'
    $targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $repo "crates/trixdb-ffi/target" }
    $libDir = Join-Path $targetDir "$target/release"
    $jni = Join-Path $repo "bindings/java/trixdb-native/generated/jni"
    $cl = (Get-Command cl.exe).Source
    & $cl /nologo /LD /MD /O2 "/Fo$link/" "$jni/jni_glue.c" "/I$jni" "/I$env:JAVA_HOME/include" "/I$env:JAVA_HOME/include/win32" /link /INCREMENTAL:NO /OPT:REF /OPT:ICF "/OUT:$native/trixdb_ffi_jni.dll" "/IMPLIB:$link/trixdb_ffi_jni.lib" "$libDir/trixdb_ffi.lib" @libs
    if ($LASTEXITCODE -ne 0) { throw "JNI link failed" }
    Copy-Item "$libDir/trixdb_ffi.dll" "$native/trixdb_ffi.dll" -Force
    $dumpbin = (Get-Command dumpbin.exe).Source
    foreach ($name in @("trixdb_ffi.dll", "trixdb_ffi_jni.dll")) {
        $audit = Join-Path $logs "$Rid-$name-pe.txt"
        & $dumpbin /headers /dependents /exports "$native/$name" | Set-Content -Encoding utf8 $audit
        if ($LASTEXITCODE -ne 0) { throw "dumpbin failed for $name" }
        $machine = if ($Rid -eq "win-x86") { "14C machine \(x86\)" } else { "8664 machine \(x64\)" }
        if (!(Select-String -Path $audit -Pattern $machine -Quiet)) { throw "Wrong machine for $name" }
        if ($name -eq "trixdb_ffi.dll" -and !(Select-String -Path $audit -Pattern "boltffi_function_10trixdb_ffi18trixdb_abi_version" -Quiet)) {
            throw "Missing ABI export in $name"
        }
        if ($name -eq "trixdb_ffi_jni.dll" -and !(Select-String -Path $audit -Pattern "Java_io_trixdb_nativeffi_Native_" -Quiet)) {
            throw "Missing JNI exports"
        }
    }
    Get-FileHash "$native/trixdb_ffi.dll", "$native/trixdb_ffi_jni.dll" -Algorithm SHA256
} finally { Pop-Location }

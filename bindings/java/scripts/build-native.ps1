param(
    [switch]$Release
)

$ErrorActionPreference = "Stop"

# Build the pinned BoltFFI Java bindings and the standalone MSVC JNI library.
#
# Why this script exists instead of `boltffi pack java`:
# BoltFFI 0.32.1 links the Rust staticlib into the JNI DLL with
# /WHOLEARCHIVE on MSVC. Rust std and the cargo-resolved windows-link crate
# both embed identical raw-dylib import descriptors for
# api-ms-win-core-synch-l1-2-0 (and bcryptprimitives). /WHOLEARCHIVE forces
# both copies to be linked, so MSVC fails with LNK2005 on
# __IMPORT_DESCRIPTOR_api-ms-win-core-synch-l1-2-0. Ordinary archive
# resolution (referenced JNI entry points pull the needed Rust objects) links
# cleanly without /FORCE:MULTIPLE or any other global suppression. The
# duplicate inputs and the upstream tool defect are documented in BINDINGS.md.

$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$javaRoot = Resolve-Path (Join-Path $scriptDir "..")
$repoRoot = Resolve-Path (Join-Path $javaRoot "..\..")
$crateDir = Join-Path $repoRoot "crates\trixdb-ffi"
$generatedDir = Join-Path $javaRoot "trixdb-native\generated"
$jniDir = Join-Path $generatedDir "jni"

$target = "x86_64-pc-windows-msvc"
$profileDir = if ($Release) { "release" } else { "debug" }
$profileArgs = if ($Release) { @("--release") } else { @() }

if (-not $env:JAVA_HOME) {
    throw "JAVA_HOME must point at a JDK 21 installation"
}
$javaInclude = Join-Path $env:JAVA_HOME "include"
$javaPlatformInclude = Join-Path $javaInclude "win32"
if (-not (Test-Path (Join-Path $javaInclude "jni.h")) -or
    -not (Test-Path (Join-Path $javaPlatformInclude "jni_md.h"))) {
    throw "JAVA_HOME does not contain jni.h/jni_md.h: $env:JAVA_HOME"
}

function Find-VsDevCmd {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} "Microsoft Visual Studio\Installer\vswhere.exe"
    if (Test-Path $vswhere) {
        $install = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
        if ($install) {
            $candidate = Join-Path $install "Common7\Tools\VsDevCmd.bat"
            if (Test-Path $candidate) { return $candidate }
        }
    }
    foreach ($root in @("$env:ProgramFiles\Microsoft Visual Studio", "${env:ProgramFiles(x86)}\Microsoft Visual Studio")) {
        if (-not (Test-Path $root)) { continue }
        $candidate = Get-ChildItem $root -Recurse -Filter VsDevCmd.bat -ErrorAction SilentlyContinue |
            Where-Object { $_.FullName -match "\\Common7\\Tools\\VsDevCmd\.bat$" } |
            Select-Object -First 1
        if ($candidate) { return $candidate.FullName }
    }
    return $null
}

$env:Path = "$env:JAVA_HOME\bin;$env:Path"

# Generating, compiling and linking all need the MSVC tools, so a plain shell
# takes on the environment of the developer prompt once.
if (-not (Get-Command cl.exe -ErrorAction SilentlyContinue)) {
    $vsDevCmd = Find-VsDevCmd
    if (-not $vsDevCmd) { throw "MSVC cl.exe was not found and VsDevCmd.bat could not be located" }
    & cmd.exe /d /s /c "`"$vsDevCmd`" -arch=amd64 >nul && set" | ForEach-Object {
        if ($_ -match "^([^=]+)=(.*)$") { Set-Item -Path "Env:$($Matches[1])" -Value $Matches[2] }
    }
}

Push-Location $crateDir
try {
    Write-Host "Generating Java bindings with pinned BoltFFI..."
    & boltffi generate java --cargo-arg=--features --cargo-arg=listeners --deny-skipped
    if ($LASTEXITCODE -ne 0) { throw "boltffi generate failed with exit code $LASTEXITCODE" }

    Write-Host "Building Rust staticlib ($profileDir)..."
    $previousErrorAction = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    $cargoArgs = @("-B", (Join-Path $repoRoot "review/roadmap/check.py"), "root", "1800", "rustc",
        "--manifest-path", (Join-Path $crateDir "Cargo.toml"), "--lib", "--target", $target,
        "--features", "native-allocator,listeners") + $profileArgs + @("--", "--print", "native-static-libs")
    $cargoOutput = & python @cargoArgs 2>&1
    $cargoExit = $LASTEXITCODE
    $ErrorActionPreference = $previousErrorAction
    $cargoOutput = $cargoOutput | ForEach-Object { "$_" }
    if ($cargoExit -ne 0) {
        $cargoOutput | Write-Host
        throw "cargo rustc failed with exit code $cargoExit"
    }
    $noteLine = $cargoOutput | Where-Object { "$_" -match "native-static-libs:" } | Select-Object -Last 1
    if (-not $noteLine) { throw "cargo did not report native-static-libs" }
    $nativeLibs = ("$noteLine" -replace "^.*native-static-libs:\s*", "").Trim() -split "\s+"
    $staticlib = Join-Path $crateDir "target\$target\$profileDir\trixdb_ffi.lib"
    if (-not (Test-Path $staticlib)) { throw "Rust staticlib was not produced: $staticlib" }
    $jniGlue = Join-Path $jniDir "jni_glue.c"
    if (-not (Test-Path $jniGlue)) { throw "Generated jni_glue.c is missing: $jniGlue" }

    $linkDir = Join-Path $crateDir "target\jni-link\$profileDir"
    if (Test-Path $linkDir) { Remove-Item -Recurse -Force $linkDir }
    New-Item -ItemType Directory -Path $linkDir | Out-Null

    $outDir = Join-Path $generatedDir "native\windows-x86_64"
    New-Item -ItemType Directory -Path $outDir -Force | Out-Null
    $outputDll = Join-Path $outDir "trixdb_ffi_jni.dll"

    $clArgs = @("/nologo", "/LD", "/MD")
    if ($Release) {
        $clArgs += "/O2"
    } else {
        $clArgs += "/Z7"
    }
    $clArgs += @(
        "/Fo$linkDir\\",
        $jniGlue,
        "/I$jniDir",
        "/I$javaInclude",
        "/I$javaPlatformInclude",
        "/link",
        "/INCREMENTAL:NO",
        "/OPT:REF",
        "/OPT:ICF",
        "/OUT:$outputDll",
        "/IMPLIB:$linkDir\trixdb_ffi_jni.lib",
        $staticlib
    )
    if (-not $Release) {
        $clArgs += "/PDB:$linkDir\trixdb_ffi_jni.pdb"
    }
    $clArgs += $nativeLibs
    if (-not $Release) {
        $clArgs += "/DEBUG"
    }

    $ErrorActionPreference = "Continue"
    Write-Host "Linking JNI library with MSVC (no /WHOLEARCHIVE)..."
    & cl.exe @clArgs
    $clExit = $LASTEXITCODE
    $ErrorActionPreference = "Stop"
    if ($clExit -ne 0) { throw "MSVC JNI link failed with exit code $clExit" }

    Copy-Item -Force $outputDll (Join-Path $generatedDir "trixdb_ffi_jni.dll")
    Write-Host "Built $outputDll"
} finally {
    Pop-Location
}

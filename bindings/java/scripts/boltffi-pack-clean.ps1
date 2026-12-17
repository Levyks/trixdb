param(
    [Parameter(ValueFromRemainingArguments = $true)]
    [string[]]$BoltffiArgs = @()
)

# Run the unmodified pinned BoltFFI CLI (`boltffi pack java --deny-skipped`)
# through a local MSVC cl.exe shim that removes /WHOLEARCHIVE for the Rust
# staticlib link. This is the local workaround for upstream boltffi issue
# #1116 (duplicate raw-dylib import descriptors in Rust std + windows-link).
# No LINK=/FORCE:MULTIPLE or global linker suppression is used.
$ErrorActionPreference = "Stop"
$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$repoRoot = Resolve-Path (Join-Path $scriptDir "..\..\..")
$crateDir = Join-Path $repoRoot "crates\trixdb-ffi"
$shimDir = Join-Path $crateDir "target\boltffi-cl-shim"
$shimSource = Join-Path $scriptDir "msvc-cl-shim.c"
$shimExe = Join-Path $shimDir "cl.exe"

if (-not $env:JAVA_HOME) {
    throw "JAVA_HOME must point at a JDK 21 installation"
}
if ($env:LINK -and $env:LINK -match "FORCE:MULTIPLE") {
    throw "Refusing to run with LINK=/FORCE:MULTIPLE; this workflow must not use global linker suppression"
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

New-Item -ItemType Directory -Path $shimDir -Force | Out-Null
$cl = Get-Command cl.exe -ErrorAction SilentlyContinue
if ($cl) {
    & cl.exe /nologo /O2 /Fe"$shimExe" /Fo"$shimDir\msvc-cl-shim.obj" $shimSource
    if ($LASTEXITCODE -ne 0) { throw "building MSVC cl shim failed" }
} else {
    $vsDevCmd = Find-VsDevCmd
    if (-not $vsDevCmd) { throw "MSVC cl.exe was not found and VsDevCmd.bat could not be located" }
    $argList = "/nologo /O2 /Fe`"$shimExe`" /Fo`"$shimDir\msvc-cl-shim.obj`" `"$shimSource`""
    $cmd = "call `"$vsDevCmd`" -arch=amd64 >nul && cl.exe $argList"
    & cmd.exe /d /s /c $cmd
    if ($LASTEXITCODE -ne 0) { throw "building MSVC cl shim failed" }
}

$oldPath = $env:Path
$oldLINK = $env:LINK
try {
    $env:Path = "$shimDir;$oldPath"
    Remove-Item Env:LINK -ErrorAction SilentlyContinue
    Push-Location $crateDir
    try {
        $argsToPass = if ($BoltffiArgs.Count -gt 0) { $BoltffiArgs } else { @("pack", "java", "--deny-skipped") }
        Write-Host "Running pinned boltffi $($argsToPass -join ' ') with local cl.exe /WHOLEARCHIVE filter..."
        & boltffi @argsToPass
        $code = $LASTEXITCODE
        if ($code -ne 0) { throw "boltffi command failed with exit code $code" }
    } finally {
        Pop-Location
    }
} finally {
    $env:Path = $oldPath
    if ($null -ne $oldLINK) { $env:LINK = $oldLINK }
}

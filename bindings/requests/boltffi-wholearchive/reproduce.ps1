# Reproduce the BoltFFI 0.32.1 MSVC /WHOLEARCHIVE LNK2005 defect.
# Do not set LINK=/FORCE:MULTIPLE. Run from a Visual Studio developer
# environment (VsDevCmd) with JDK 21 available.
$ErrorActionPreference = "Continue"
$crate = Resolve-Path (Join-Path $PSScriptRoot "..\..\..\crates\trixdb-ffi")
Push-Location $crate
try {
    if ($env:LINK) {
        Write-Host "LINK is set to: $env:LINK"
    }
    & boltffi pack java --deny-skipped
    $code = $LASTEXITCODE
    Write-Host "boltffi exit code: $code"
    if ($code -eq 0) {
        Write-Host "UNEXPECTED: pack succeeded; full archive duplicate no longer reproduces?"
    } else {
        Write-Host "REPRODUCED: observe LNK2005 __IMPORT_DESCRIPTOR_api-ms-win-core-synch-l1-2-0 on /WHOLEARCHIVE:<staticlib>"
    }
} finally {
    Pop-Location
}

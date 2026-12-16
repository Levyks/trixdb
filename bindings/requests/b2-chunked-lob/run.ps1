$ErrorActionPreference = "Stop"
$root = Resolve-Path (Join-Path $PSScriptRoot "..\..\..")
$jdbc = Join-Path $root "bindings\java\trixdb-jdbc\target\classes"
$native = Join-Path $root "bindings\java\trixdb-native\target\classes"
if (-not (Test-Path $jdbc) -or -not (Test-Path $native)) {
    throw "Build bindings/java first (mvn package -DskipTests)"
}
$cp = "$jdbc;$native"
$work = Join-Path ([System.IO.Path]::GetTempPath()) ("trixdb-lob-probe-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $work | Out-Null
try {
    & javac -cp $cp -d $work (Join-Path $PSScriptRoot "ChunkedLobProbe.java")
    if ($LASTEXITCODE -ne 0) { throw "javac failed" }
    & java -cp "$work;$cp" ChunkedLobProbe
    if ($LASTEXITCODE -ne 0) { throw "probe failed with exit code $LASTEXITCODE" }
} finally {
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}

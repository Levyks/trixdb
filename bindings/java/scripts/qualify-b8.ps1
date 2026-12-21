param(
    [string]$JdbcJar = ""
)

$ErrorActionPreference = "Stop"
$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$javaRoot = Resolve-Path (Join-Path $scriptDir "..")
$repoRoot = Resolve-Path (Join-Path $javaRoot "..\..")
if (-not $JdbcJar) {
    $JdbcJar = Join-Path $javaRoot "trixdb-jdbc\target\trixdb-jdbc-0.1.4-SNAPSHOT.jar"
}
$appJar = Join-Path $javaRoot "trixdb-qualification-app\target\trixdb-qualification-app-0.1.4-SNAPSHOT.jar"
if (-not (Test-Path $appJar)) { throw "qualification app jar not built: $appJar; run mvn package -DskipTests" }
if (-not $env:JAVA_HOME) { throw "JAVA_HOME must point at a JDK 21 installation" }
$java = Join-Path $env:JAVA_HOME "bin\java.exe"

$work = Join-Path ([System.IO.Path]::GetTempPath()) ("trixdb-app-qualify-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $work | Out-Null
try {
    $dbPath = Join-Path $work "store"
    $url = "jdbc:trixdb:file:$dbPath`?dialect=mysql"
    for ($run = 1; $run -le 2; $run++) {
        $output = & $java -jar $appJar "--spring.datasource.url=$url" 2>&1
        $text = ($output -join "`n")
        Write-Host ("packaged-spring-boot run={0} exit={1}" -f $run, $LASTEXITCODE)
        if ($LASTEXITCODE -ne 0 -or $text -notmatch "qualification-app=ok rows=3") {
            Write-Host $text
            throw "packaged Spring Boot application run $run failed"
        }
        if ($text -match "marked as broken") {
            throw "packaged Spring Boot application evicted a pooled connection"
        }
    }
    Write-Host "packaged-spring-boot-file-reopen=ok (2 independent JVM launches, migrated+persisted rows=3)"

    if (-not (Test-Path $JdbcJar)) { throw "trixdb-jdbc jar not built: $JdbcJar" }
    & powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $scriptDir "qualify-native.ps1") -JdbcJar $JdbcJar
    if ($LASTEXITCODE -ne 0) { throw "native/external JAR qualification failed" }
} finally {
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}

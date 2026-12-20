param(
    [string]$NativeJar = "",
    [string]$JdbcJar = ""
)

$ErrorActionPreference = "Stop"
$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$javaRoot = Resolve-Path (Join-Path $scriptDir "..")
$targetRoot = Join-Path $javaRoot "trixdb-native\target"
$benchRoot = Join-Path $javaRoot "trixdb-bench\target"
if (-not $NativeJar) {
    $NativeJar = Get-ChildItem (Join-Path $targetRoot "trixdb-native-*.jar") |
        Where-Object { $_.Name -notmatch "sources|javadoc" } | Select-Object -First 1 -ExpandProperty FullName
}
if (-not $NativeJar -or -not (Test-Path $NativeJar)) { throw "trixdb-native jar not built; run mvn package first" }
if (-not $env:JAVA_HOME) { throw "JAVA_HOME must point at a JDK 21 installation" }
$java = Join-Path $env:JAVA_HOME "bin\java.exe"
$javac = Join-Path $env:JAVA_HOME "bin\javac.exe"

$work = Join-Path ([System.IO.Path]::GetTempPath()) ("trixdb-qualify-" + [guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $work | Out-Null
try {
    $probeSource = Join-Path $work "NativeProbe.java"
    Set-Content -Path $probeSource -Encoding ASCII -Value @'
import io.trixdb.nativeffi.TrixNative;
public final class NativeProbe {
    public static void main(String[] args) {
        try {
            int abi = TrixNative.abiVersion();
            System.out.println("abi=" + abi + " engine=" + TrixNative.engineVersion());
            System.exit(abi == TrixNative.EXPECTED_ABI_VERSION ? 0 : 2);
        } catch (Throwable failure) {
            System.out.println("error=" + failure.getClass().getName() + ": " + failure.getMessage());
            Throwable cause = failure.getCause();
            if (cause != null) {
                System.out.println("cause=" + cause.getClass().getName() + ": " + cause.getMessage());
            }
            System.exit(3);
        }
    }
}
'@
    & $javac -cp $NativeJar -d $work $probeSource
    if ($LASTEXITCODE -ne 0) { throw "probe compilation failed" }

    function Invoke-Probe([string]$classpath) {
        $output = & $java -cp $classpath NativeProbe 2>&1
        return [pscustomobject]@{ ExitCode = $LASTEXITCODE; Output = ($output -join "`n") }
    }

    Write-Host "== packaged native jar loading =="
    $loaded = Invoke-Probe "$work;$NativeJar"
    Write-Host ("exit={0} {1}" -f $loaded.ExitCode, $loaded.Output)
    if ($loaded.ExitCode -ne 0 -or $loaded.Output -notmatch "abi=3\b") { throw "packaged native jar failed to load" }

    Write-Host "== missing native library =="
    $stripped = Join-Path $work "stripped-native"
    Copy-Item -Recurse -Path (Join-Path $targetRoot "classes") -Destination $stripped
    Remove-Item -Recurse -Force (Join-Path $stripped "native") -ErrorAction SilentlyContinue
    $missing = Invoke-Probe "$work;$stripped"
    Write-Host ("exit={0} {1}" -f $missing.ExitCode, $missing.Output)
    if ($missing.ExitCode -eq 0 -or $missing.Output -notmatch "UnsatisfiedLinkError|Could not|native") {
        throw "missing native library did not fail with a clear UnsatisfiedLinkError"
    }

    Write-Host "== mismatched ABI native library =="
    $stubDir = Join-Path $work "stub"
    $stubNative = Join-Path $stubDir "native\windows-x86_64"
    New-Item -ItemType Directory -Path $stubNative -Force | Out-Null
    $stubSource = Join-Path $work "abi_stub.c"
    Set-Content -Path $stubSource -Encoding ASCII -Value @'
#include <stdint.h>
__declspec(dllexport) int32_t Java_io_trixdb_nativeffi_Native_boltffi_1function_110trixdb_1ffi18trixdb_1abi_1version(void *env, void *cls) {
    (void)env; (void)cls;
    return 99;
}
'@
    $cl = Get-Command cl.exe -ErrorAction SilentlyContinue
    $stubDll = Join-Path $stubNative "trixdb_ffi_jni.dll"
    Push-Location $work
    try {
        if ($cl) {
            $compile = & cl.exe /nologo /LD /Fe"$stubDll" $stubSource 2>&1
            if ($LASTEXITCODE -ne 0) { throw "ABI stub compilation failed: $compile" }
        } else {
            $stubBat = Join-Path $work "stub.bat"
            Set-Content -Path $stubBat -Encoding ASCII -Value @"
@echo off
call "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\Common7\Tools\VsDevCmd.bat" -arch=amd64 >nul
cl.exe /nologo /LD /Fe"$stubDll" "$stubSource"
"@
            & cmd /c $stubBat
            if ($LASTEXITCODE -ne 0) { throw "ABI stub compilation failed" }
        }
    } finally {
        Pop-Location
    }
    # Remove compiler byproducts from the work root if cl ran there.
    Get-ChildItem $work -Filter "abi_stub.*" | Where-Object { $_.Extension -in ".obj",".lib",".exp" } | Remove-Item -Force -ErrorAction SilentlyContinue
    $mismatch = Invoke-Probe "$stubDir;$NativeJar;$work"
    Write-Host ("exit={0} {1}" -f $mismatch.ExitCode, $mismatch.Output)
    if ($mismatch.ExitCode -eq 0 -or $mismatch.Output -notmatch "ABI mismatch") {
        throw "ABI mismatch was not rejected with a clear diagnostic"
    }

    if ($JdbcJar) {
        if (-not (Test-Path $JdbcJar)) { throw "trixdb-jdbc jar not found: $JdbcJar" }
        Write-Host "== external JAR DriverManager consumer =="
        $consumerSource = Join-Path $work "JdbcConsumer.java"
        Set-Content -Path $consumerSource -Encoding ASCII -Value @'
import java.sql.*;
public final class JdbcConsumer {
    public static void main(String[] args) throws Exception {
        try (Connection c = DriverManager.getConnection("jdbc:trixdb:mem:external?dialect=mysql&keepAlive=true")) {
            try (Statement s = c.createStatement()) {
                s.execute("CREATE TABLE external_probe(id BIGINT PRIMARY KEY, label VARCHAR(32))");
                s.executeUpdate("INSERT INTO external_probe VALUES (1, 'ok')");
            }
            try (PreparedStatement ps = c.prepareStatement("SELECT label FROM external_probe WHERE id = ?")) {
                ps.setLong(1, 1);
                try (ResultSet rs = ps.executeQuery()) {
                    if (!rs.next() || !"ok".equals(rs.getString(1))) throw new IllegalStateException("bad result");
                }
            }
        }
        System.out.println("external-jdbc=ok");
    }
}
'@
        & $javac -cp "$NativeJar;$JdbcJar" -d $work $consumerSource
        if ($LASTEXITCODE -ne 0) { throw "consumer compilation failed" }
        $output = & $java -cp "$work;$NativeJar;$JdbcJar" JdbcConsumer 2>&1
        Write-Host ("exit={0} {1}" -f $LASTEXITCODE, ($output -join "`n"))
        if ($LASTEXITCODE -ne 0 -or ($output -join "`n") -notmatch "external-jdbc=ok") {
            throw "external JDBC jar consumer failed"
        }
    }
} finally {
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}

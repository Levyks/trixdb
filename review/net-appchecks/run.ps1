param([Parameter(Mandatory=$true)][string]$Fixture, [string]$Mode="full")
$ErrorActionPreference='Stop'
$root=$PSScriptRoot
$cp=(Join-Path $root 'target/classes')+';'+(Get-Content (Join-Path $root 'classpath.txt') -Raw).Trim()
$failed=0
foreach($dialect in @('mysql','oracle')){
    $start=[System.Diagnostics.ProcessStartInfo]::new($Fixture)
    $start.UseShellExecute=$false
    $start.RedirectStandardInput=$true
    $start.RedirectStandardOutput=$true
    $p=[System.Diagnostics.Process]::Start($start)
    try {
        $ports=@{}
        $line=$p.StandardOutput.ReadLine()
        foreach($m in [regex]::Matches($line,'(ORACLE|MYSQL)=(\d+)')) {
            $ports[$m.Groups[1].Value]=$m.Groups[2].Value
        }
        if($ports.Count -ne 2){throw "Unexpected fixture output: $line"}
        $port=$ports[$dialect.ToUpperInvariant()]
        $url=if($dialect -eq 'mysql'){"jdbc:mysql://127.0.0.1:${port}/SCOTT?useSSL=false&allowPublicKeyRetrieval=true"}else{"jdbc:oracle:thin:@//127.0.0.1:${port}/TRIXDB"}
        & "$env:JAVA_HOME/bin/java.exe" -cp $cp AppChecks $dialect $url $Mode
        if($LASTEXITCODE -ne 0){$failed++}
    } finally {
        $p.StandardInput.Close()
        if(-not $p.WaitForExit(5000)){$p.Kill()}
        $p.Dispose()
    }
}
if($failed){throw "$failed dialects failed"}

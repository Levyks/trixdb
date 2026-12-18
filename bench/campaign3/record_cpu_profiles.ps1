# Campaign 3: record CPU sampling profiles of the query-pattern suite with samply.
#
# samply records through ETW on Windows, which needs an elevated (administrator)
# PowerShell. Run from an admin prompt:
#
#   powershell -ExecutionPolicy Bypass -File bench\campaign3\record_cpu_profiles.ps1 -OutDir <evidence dir>\cpu
#
# Each profile runs one pattern in one dialect for -Seconds seconds after loading
# the dataset (the load is in the profile too; analyze.py drops
# samples under the `load` frame). The binary must be the symbolized build:
#
#   CARGO_PROFILE_RELEASE_DEBUG=true python -B review/roadmap/check.py bench 2400 build --release --bin query_patterns --target-dir target/prof

param(
    [Parameter(Mandatory = $true)][string]$OutDir,
    [int]$Seconds = 10,
    [int]$RateHz = 4000
)

$ErrorActionPreference = "Stop"
$root = Resolve-Path (Join-Path $PSScriptRoot "..\..")
$exe = Join-Path $root "bench\target\prof\release\query_patterns.exe"
if (-not (Test-Path $exe)) { throw "symbolized build missing: $exe" }
$samply = (Get-Command samply -ErrorAction Stop).Source
$principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw "run this script from an elevated (administrator) PowerShell"
}
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null

$patterns = @(
    "pk_point", "secondary_eq", "in_list_10", "pk_range_100", "scan_filter",
    "group_by_status", "join_group_region", "left_join_3", "top_n_sort",
    "exists_correlated", "scalar_subquery", "lob_read_100k",
    "insert_commit", "insert_100_commit", "upsert_commit", "lob_write_100k"
)
$runs = @()
foreach ($dialect in @("oracle", "mysql")) {
    foreach ($pattern in $patterns) {
        $runs += [pscustomobject]@{ Backend = "memory"; Dialect = $dialect; Pattern = $pattern }
    }
}
# Durable commits, where fsync and publication dominate.
$runs += [pscustomobject]@{ Backend = "file"; Dialect = "oracle"; Pattern = "insert_commit" }
$runs += [pscustomobject]@{ Backend = "file"; Dialect = "oracle"; Pattern = "insert_100_commit" }

$log = Join-Path $OutDir "record.log"
"samply $(& $samply --version) rate=${RateHz}Hz seconds=$Seconds exe=$exe" | Out-File -Encoding utf8 $log
# Windows PowerShell turns any stderr line of a native command into an error record; under
# "Stop" the progress lines samply and the benchmark print would abort the run. Failures are
# judged by $LASTEXITCODE instead.
$ErrorActionPreference = "Continue"
foreach ($run in $runs) {
    $name = "$($run.Backend)-$($run.Dialect)-$($run.Pattern)"
    $out = Join-Path $OutDir "$name.json.gz"
    if (Test-Path $out) { Write-Host "skip $name (exists)"; continue }
    Write-Host "recording $name"
    & $samply record --save-only --no-open --unstable-presymbolicate --rate $RateHz -o $out -- `
        $exe --backend $run.Backend --dialect $run.Dialect --mode prepared --filter $run.Pattern `
        --warmup 20 --iters 2000 --loop-forever-for-profiler $Seconds 2>&1 | ForEach-Object { "$_" } | Out-File -Encoding utf8 -Append $log
    "$name exit=$LASTEXITCODE" | Out-File -Encoding utf8 -Append $log
    if ($LASTEXITCODE -ne 0) { Write-Host "FAILED $name (exit $LASTEXITCODE), see record.log" }
}
Write-Host "done; profiles in $OutDir"

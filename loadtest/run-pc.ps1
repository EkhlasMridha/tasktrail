<#
    Runs the PLAN-33 load test scenarios one after another on this PC (overnight).
    Run from the repo folder after `cargo build --release --workspace`:

        powershell -ExecutionPolicy Bypass -File loadtest\run-pc.ps1
        powershell -ExecutionPolicy Bypass -File loadtest\run-pc.ps1 -WithStress

    Results go to loadtest\results-local\, with run-pc.log beside them.
#>
param(
    [switch]$WithStress
)

$ErrorActionPreference = 'Continue'
$repo = Split-Path -Parent $PSScriptRoot
$load = Join-Path $repo 'target\release\tasktrail-load.exe'
$results = Join-Path $repo 'loadtest\results-local'
$log = Join-Path $results 'run-pc.log'

if (-not (Test-Path $load)) {
    Write-Host "Build first: cargo build --release --workspace"
    exit 1
}
New-Item -ItemType Directory -Force -Path $results | Out-Null

function Run([string[]]$a) {
    $line = "=== $(Get-Date -Format s) start $($a -join ' ')"
    Write-Host $line
    Add-Content -Path $log -Value $line
    & $load run @a --results $results 2>&1 | Tee-Object -FilePath $log -Append
    Add-Content -Path $log -Value "=== $(Get-Date -Format s) end $($a[0]) (exit $LASTEXITCODE)"
}

Run @('s0')
Run @('s1', '--idle-secs', '120')
Run @('s1', '--sizes', '10000', '--repeat', '1')
Run @('s2', '--repeat', '1', '--fail-rate', '0.05')
# Pick 5: one pass with Commit & log on. Pick 4: one pass with node_modules (needs npm).
Run @('s2', '--repeat', '1', '--commit-log')
Run @('s2', '--repeat', '1', '--deps')
Run @('s5', '--repeat', '1')
Run @('s4', '--repeat', '1')
Run @('s3', '--repeat', '1')
if ($WithStress) {
    Run @('s6', '--repeat', '1')
}

Write-Host "Done. Zip $results and attach it in the tasktrail channel."
Add-Content -Path $log -Value "=== $(Get-Date -Format s) all done"

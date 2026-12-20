<#
    Runs the PLAN-33 load test scenarios one after another on this PC (overnight).
    Run from the repo folder after `cargo build --release --workspace`:

        powershell -ExecutionPolicy Bypass -File loadtest\run-pc.ps1
        powershell -ExecutionPolicy Bypass -File loadtest\run-pc.ps1 -WithStress

    Results go to loadtest\results-local\, with a run-pc-<date>.log beside them. Each step
    of each scenario shows in this window as it happens, and in the log.
#>
param(
    [switch]$WithStress
)

$ErrorActionPreference = 'Continue'
$repo = Split-Path -Parent $PSScriptRoot
$load = Join-Path $repo 'target\release\tasktrail-load.exe'
$results = Join-Path $repo 'loadtest\results-local'
# A new log for each start of the script, beside the results.
$log = Join-Path $results "run-pc-$(Get-Date -Format 'yyyyMMdd-HHmm').log"

if (-not (Test-Path $load)) {
    Write-Host "Build first: cargo build --release --workspace"
    exit 1
}
New-Item -ItemType Directory -Force -Path $results | Out-Null

# The kit writes UTF-8 (its reports use arrows and the like); Windows PowerShell reads a
# program's output in the console's code page unless told otherwise.
try { [Console]::OutputEncoding = [System.Text.Encoding]::UTF8 } catch { }

# One line on the screen and in the log, as it comes. Every line goes to the log in UTF-8:
# Tee-Object would write UTF-16 into the same file in Windows PowerShell.
function Log([string]$line) {
    Write-Host $line
    Add-Content -Path $log -Value $line -Encoding UTF8
}

function Run([string[]]$a) {
    Log "=== $(Get-Date -Format s) start $($a -join ' ')"
    # The kit says each step on stderr as it runs and prints the report paths on stdout.
    # 2>&1 brings both here; "$_" turns Windows PowerShell's error record for a stderr
    # line back into the plain line, so it isn't shown in red as an error.
    & $load run @a --results $results 2>&1 | ForEach-Object { Log "$_" }
    Log "=== $(Get-Date -Format s) end $($a[0]) (exit $LASTEXITCODE)"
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

Log "=== $(Get-Date -Format s) all done"
Write-Host "Done. Zip $results and attach it in the tasktrail channel."

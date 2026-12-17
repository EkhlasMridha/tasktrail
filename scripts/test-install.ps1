# Tests install.ps1's versioning (plan 29.1) in a scratch repo: a plain install counts
# commits since the last bump, `minor` commits and tags only the version, a dirty
# Cargo.toml stops a bump, and -From refuses one. Nothing is built or installed.
#   powershell -ExecutionPolicy Bypass -File scripts\test-install.ps1
$ErrorActionPreference = 'Stop'
$here = Split-Path -Parent $PSScriptRoot
$scratch = Join-Path ([IO.Path]::GetTempPath()) ("tt-install-" + [guid]::NewGuid())
$repo = Join-Path $scratch 'repo'
$script:fails = 0
function Check([string]$Name, $Got, $Want) {
    if ("$Got" -eq "$Want") { Write-Host "ok   $Name" } else { Write-Host "FAIL ${Name}: expected [$Want], got [$Got]"; $script:fails++ }
}
function Git { $old = $ErrorActionPreference; $ErrorActionPreference = 'Continue'; try { & git @args 2>&1 } finally { $ErrorActionPreference = $old } }
# Run the installer in its own process; keep its last line and its exit code.
function Run([string[]]$ArgList) {
    $old = $ErrorActionPreference; $ErrorActionPreference = 'Continue'
    try { $out = & powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $repo 'install.ps1') @ArgList 2>&1 | ForEach-Object { "$_" } }
    finally { $ErrorActionPreference = $old }
    $script:code = $LASTEXITCODE
    $script:out = $out -join "`n"
    $script:last = ($out | Where-Object { $_.Trim() } | Select-Object -Last 1)
}
try {
    New-Item -ItemType Directory -Force -Path (Join-Path $repo 'a\src'), (Join-Path $scratch 'prebuilt') | Out-Null
    Push-Location $repo
    Git init -q | Out-Null
    Git config user.email test@example.com; Git config user.name test
    Git config commit.gpgsign false; Git config tag.gpgsign false
    Set-Content Cargo.toml "[workspace]`nresolver = `"2`"`nmembers = [`"a`"]`n`n[workspace.package]`nversion = `"0.1.0`"`nedition = `"2021`"`n"
    Set-Content a\Cargo.toml "[package]`nname = `"a`"`nversion.workspace = true`nedition.workspace = true`n"
    Set-Content a\src\lib.rs ''
    cargo generate-lockfile --offline -q
    Copy-Item (Join-Path $here 'install.ps1') .
    Git add -A; Git commit -q -m init
    foreach ($i in 1..3) { Set-Content "f$i" $i; Git add "f$i"; Git commit -q -m "c$i" }

    Run @('-PrintVersion', '-InstallDir', (Join-Path $scratch 'tt'))
    Check 'no argument builds 0.1.<commits since the version line>' $last '0.1.3'
    Run @('patch', '-PrintVersion', '-InstallDir', (Join-Path $scratch 'tt'))
    Check 'patch is the same as no argument' $last '0.1.3'

    $before = (Git rev-parse HEAD)
    Add-Content f1 'change'
    Run @('minor', '-PrintVersion', '-InstallDir', (Join-Path $scratch 'tt'))
    Check 'minor builds 0.2.0' $last '0.2.0'
    Check 'minor makes one commit' (Git rev-list --count "$before..HEAD") '1'
    Check 'the commit holds only Cargo.toml and Cargo.lock' ((Git show --name-only --format= HEAD | Sort-Object) -join ' ') 'Cargo.lock Cargo.toml'
    Check 'the tag is made on the bump' (Git rev-parse 'v0.2.0^{commit}') (Git rev-parse HEAD)
    Check 'other changes stay uncommitted' ((Git status --porcelain) -join ' ') ' M f1'
    Check 'nothing is pushed (no remote)' ((Git remote) -join ' ') ''
    Git checkout -q f1

    Add-Content Cargo.toml '# local'
    Run @('minor', '-PrintVersion', '-InstallDir', (Join-Path $scratch 'tt'))
    Check 'a dirty Cargo.toml stops minor' ($code -ne 0) $true
    Check 'and says why' ($out -match 'uncommitted changes') $true
    Git checkout -q Cargo.toml

    Run @('major', '-From', (Join-Path $scratch 'prebuilt'), '-InstallDir', (Join-Path $scratch 'tt'))
    Check '-From refuses major' ($out -match 'the version is set when building from source') $true
    Pop-Location
} finally {
    Remove-Item -Recurse -Force $scratch -ErrorAction SilentlyContinue
}
if ($script:fails) { Write-Host "$script:fails install.ps1 check(s) failed"; exit 1 }
Write-Host 'all install.ps1 checks passed'

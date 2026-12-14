<#
.SYNOPSIS
    Installs TaskTrail (tasktrail.exe and its daemon tasktraild.exe) on Windows.

.DESCRIPTION
    Where the programs come from, first match wins:
      * -From <folder>: tasktrail.exe and tasktraild.exe in that folder;
      * prebuilt: both next to this script (e.g. from a shared zip);
      * from source: run inside the project folder (where Cargo.toml is); it is built with
        the stable GNU Rust toolchain.

    They go to %LOCALAPPDATA%\Programs\tasktrail. A running TaskTrail daemon from that
    folder is stopped first so the files can be replaced. TaskTrail's data (projects,
    cards, settings) lives in its data\ folder there and is kept on every update.

    The folder is added to your user PATH and tasktrail:// links are registered for your
    user. Open a new terminal afterwards.

.PARAMETER InstallDir
    Where the programs go. Default: %LOCALAPPDATA%\Programs\tasktrail

.PARAMETER From
    A folder with tasktrail.exe and tasktraild.exe to install.

.PARAMETER FromSource
    Build from source even if prebuilt programs sit next to the script.

.PARAMETER NoPath
    Don't change your user PATH.

.PARAMETER NoProtocol
    Don't register (or on uninstall, remove) tasktrail:// links.

.PARAMETER Uninstall
    Remove the programs, the PATH entry and the tasktrail:// registration. Asks before
    deleting data\ (your projects, cards and settings).

.PARAMETER DeleteData
    With -Uninstall: delete data\ without asking.

.PARAMETER Yes
    Never ask: data\ is kept unless -DeleteData is given.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\install.ps1
#>
[CmdletBinding()]
param(
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'Programs\tasktrail'),
    [string]$From,
    [switch]$FromSource,
    [switch]$NoPath,
    [switch]$NoProtocol,
    [switch]$Uninstall,
    [switch]$DeleteData,
    [switch]$Yes
)

$ErrorActionPreference = 'Stop'
$Toolchain = 'stable-x86_64-pc-windows-gnu'
$Programs = @('tasktrail.exe', 'tasktraild.exe')
$ProtocolKey = 'HKCU:\Software\Classes\tasktrail'

function Write-Step([string]$Text) { Write-Host "==> $Text" -ForegroundColor Cyan }
function Write-Ok([string]$Text) { Write-Host "    $Text" -ForegroundColor Green }
function Write-Note([string]$Text) { Write-Host "    $Text" -ForegroundColor DarkGray }
function Write-Warn([string]$Text) { Write-Host "    $Text" -ForegroundColor Yellow }

# Windows PowerShell 5.1 turns a native tool's stderr into a terminating error under
# ErrorActionPreference=Stop. Run tools with Continue and judge them by exit code instead.
function Invoke-Tool([scriptblock]$Block, [switch]$Quiet) {
    $old = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        if ($Quiet) { & $Block 2>&1 | Out-Null } else { & $Block }
    } finally {
        $ErrorActionPreference = $old
    }
}

function Test-Command([string]$Name) { return [bool](Get-Command $Name -ErrorAction SilentlyContinue) }

# The version number: Cargo.toml's major.minor, and the number of commits as the patch, so
# it goes up with every install of newer code (0.1.21, 0.1.22, ...). Empty without git.
function Get-VersionNumber([string]$Dir) {
    if (-not (Test-Command 'git')) { return '' }
    $count = Invoke-Tool { git -C $Dir rev-list --count HEAD 2>$null }
    if ($LASTEXITCODE -ne 0 -or -not $count) { return '' }
    $line = Select-String -Path (Join-Path $Dir 'Cargo.toml') -Pattern '^version\s*=\s*"(\d+)\.(\d+)\.' | Select-Object -First 1
    if (-not $line) { return '' }
    $m = $line.Matches[0]
    return "$($m.Groups[1].Value).$($m.Groups[2].Value).$count"
}

# Which build this is, for `tasktrail --version`: the git commit (with "+ local changes" when
# the working tree has uncommitted edits) and when it was built.
function Get-BuildStamp([string]$Dir) {
    $when = Get-Date -Format 'yyyy-MM-dd HH:mm'
    if (-not (Test-Command 'git')) { return "built $when" }
    $commit = Invoke-Tool { git -C $Dir rev-parse --short HEAD 2>$null }
    if ($LASTEXITCODE -ne 0 -or -not $commit) { return "built $when" }
    $changes = Invoke-Tool { git -C $Dir status --porcelain --untracked-files=no 2>$null }
    $local = if ($changes) { ' + local changes' } else { '' }
    return "build $commit$local, $when"
}

function Get-PathEntries {
    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    if (-not $userPath) { return @() }
    return @($userPath.Split(';') | Where-Object { $_ -ne '' })
}

function Add-ToUserPath([string]$Dir) {
    $entries = Get-PathEntries
    if ($entries | Where-Object { $_.TrimEnd('\') -ieq $Dir.TrimEnd('\') }) {
        Write-Note "$Dir is already on your PATH"
        return
    }
    [Environment]::SetEnvironmentVariable('Path', (($entries + $Dir) -join ';'), 'User')
    $env:Path = "$env:Path;$Dir"
    Write-Ok "added $Dir to your user PATH"
}

function Remove-FromUserPath([string]$Dir) {
    $entries = Get-PathEntries
    $kept = @($entries | Where-Object { $_.TrimEnd('\') -ine $Dir.TrimEnd('\') })
    if ($kept.Count -ne $entries.Count) {
        [Environment]::SetEnvironmentVariable('Path', ($kept -join ';'), 'User')
        Write-Ok "removed $Dir from your user PATH"
    }
}

# tasktrail://... runs `tasktrail open <link>` (notification clicks, links in other apps).
function Register-Protocol([string]$Exe) {
    New-Item -Path $ProtocolKey -Force | Out-Null
    Set-ItemProperty -Path $ProtocolKey -Name '(default)' -Value 'URL:TaskTrail link'
    Set-ItemProperty -Path $ProtocolKey -Name 'URL Protocol' -Value ''
    New-Item -Path "$ProtocolKey\shell\open\command" -Force | Out-Null
    Set-ItemProperty -Path "$ProtocolKey\shell\open\command" -Name '(default)' -Value "`"$Exe`" open `"%1`""
    Write-Ok 'tasktrail:// links open TaskTrail'
}

function Unregister-Protocol([string]$Exe) {
    $command = (Get-ItemProperty -Path "$ProtocolKey\shell\open\command" -ErrorAction SilentlyContinue).'(default)'
    # Only our own registration: another install may own it.
    if ($command -and $command -like "*$Exe*") {
        Remove-Item -Path $ProtocolKey -Recurse -Force
        Write-Ok 'removed the tasktrail:// registration'
    }
}

# The daemon from this folder holds tasktraild.exe open: stop it the polite way, then wait.
function Stop-InstalledDaemon {
    $exe = Join-Path $InstallDir 'tasktrail.exe'
    $daemon = Join-Path $InstallDir 'tasktraild.exe'
    if (-not (Test-Path $exe)) { return }
    $running = @(Get-Process tasktraild -ErrorAction SilentlyContinue | Where-Object { $_.Path -and $_.Path -ieq $daemon })
    if ($running.Count -eq 0) { return }
    Write-Note 'stopping the running TaskTrail daemon (agents stop; they resume later)...'
    Invoke-Tool { & $exe daemon stop } -Quiet
    $deadline = (Get-Date).AddSeconds(15)
    while ((Get-Date) -lt $deadline) {
        $left = @(Get-Process -Id ($running.Id) -ErrorAction SilentlyContinue)
        if ($left.Count -eq 0) { Write-Ok 'daemon stopped'; return }
        Start-Sleep -Milliseconds 200
    }
    throw "The TaskTrail daemon ($daemon) didn't stop. Run 'tasktrail daemon stop', then this script again."
}

function Confirm-Yes([string]$Question) {
    if ($Yes) { return $false }
    $answer = Read-Host "    $Question [y/N]"
    return $answer -match '^[Yy]'
}

# ---------------------------------------------------------------- uninstall
if ($Uninstall) {
    Write-Step "Uninstalling TaskTrail from $InstallDir"
    Stop-InstalledDaemon
    foreach ($p in $Programs) {
        $f = Join-Path $InstallDir $p
        if (Test-Path $f) { Remove-Item $f -Force; Write-Ok "deleted $p" }
    }
    if (-not $NoPath) { Remove-FromUserPath $InstallDir }
    if (-not $NoProtocol) { Unregister-Protocol (Join-Path $InstallDir 'tasktrail.exe') }
    $data = Join-Path $InstallDir 'data'
    if (Test-Path $data) {
        if ($DeleteData -or (Confirm-Yes "Delete $data (your projects, cards and settings)?")) {
            Remove-Item $data -Recurse -Force
            Write-Ok "deleted $data"
        } else {
            Write-Note "kept $data (delete it by hand when you want)"
        }
    }
    if ((Test-Path $InstallDir) -and -not (Get-ChildItem $InstallDir -Force)) { Remove-Item $InstallDir -Force }
    Write-Note 'Git worktrees, branches and port blocks TaskTrail made stay where they are.'
    return
}

Write-Host ''
Write-Host ' TaskTrail installer ' -ForegroundColor Black -BackgroundColor Cyan
Write-Host ''

# ---------------------------------------------------------------- tools it uses
Write-Step 'Checking the tools TaskTrail runs'
if (Test-Command 'git') { Write-Ok (git --version) } else { Write-Warn 'Git is not on PATH: TaskTrail needs it (winget install Git.Git).' }
if (Test-Command 'claude') { Write-Ok 'Claude Code found' } else { Write-Warn 'Claude Code (claude) is not on PATH: the agents need it.' }

# ---------------------------------------------------------------- get the programs
$prebuiltDir = $PSScriptRoot
$cargoToml = Join-Path $PSScriptRoot 'Cargo.toml'
$hasAll = { param($dir) -not ($Programs | Where-Object { -not (Test-Path (Join-Path $dir $_)) }) }

if ($From) {
    if (-not (& $hasAll $From)) { throw "$From must hold $($Programs -join ' and ')." }
    Write-Step "Using the programs in $From"
    $sourceDir = $From
} elseif ((& $hasAll $prebuiltDir) -and -not $FromSource) {
    Write-Step 'Using the prebuilt programs next to this script'
    $sourceDir = $prebuiltDir
} elseif (Test-Path $cargoToml) {
    Write-Step 'Building from source'
    if (-not (Test-Command 'cargo')) {
        throw 'Rust is not installed: install it (winget install Rustlang.Rustup), open a new terminal, and run this script again.'
    }
    Invoke-Tool { rustup toolchain install $Toolchain --profile minimal } -Quiet
    $stamp = Get-BuildStamp $PSScriptRoot
    $number = Get-VersionNumber $PSScriptRoot
    Write-Note "compiling $number, $stamp (the first build takes a few minutes)..."
    Push-Location $PSScriptRoot
    # The programs read these while they compile (tasktrail_core::version).
    $env:TASKTRAIL_BUILD = $stamp
    if ($number) { $env:TASKTRAIL_VERSION = $number }
    try {
        Invoke-Tool { cargo "+$Toolchain" build --release --locked -p tasktrail-tui -p tasktrail-daemon }
        if ($LASTEXITCODE -ne 0) { throw 'The build failed (see the errors above).' }
    } finally {
        Remove-Item Env:TASKTRAIL_BUILD, Env:TASKTRAIL_VERSION -ErrorAction SilentlyContinue
        Pop-Location
    }
    $sourceDir = Join-Path $PSScriptRoot 'target\release'
    if (-not (& $hasAll $sourceDir)) { throw "The build finished but $sourceDir lacks $($Programs -join ' or ')." }
    Write-Ok 'build finished'
} else {
    throw 'Nothing to install: use -From <folder>, put the programs next to this script, or run it in the TaskTrail source folder.'
}

# ---------------------------------------------------------------- install
Write-Step "Installing to $InstallDir"
New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
Stop-InstalledDaemon
foreach ($p in $Programs) {
    $target = Join-Path $InstallDir $p
    try {
        Copy-Item (Join-Path $sourceDir $p) $target -Force
    } catch {
        throw "Could not replace $target. Close TaskTrail and try again."
    }
    Write-Ok "copied $p"
}
$exe = Join-Path $InstallDir 'tasktrail.exe'
if (-not $NoPath) { Add-ToUserPath $InstallDir }
if (-not $NoProtocol) { Register-Protocol $exe }
$version = Invoke-Tool { & $exe --version }
Write-Ok "$version installed (data\ kept)"

Write-Host ''
Write-Host ' Done! ' -ForegroundColor Black -BackgroundColor Green
Write-Host '  1. Open a NEW terminal so PATH is refreshed.'
Write-Host '  2. cd into a git repo and run:  tasktrail init   (then just: tasktrail)'
Write-Host '  3. Press ? inside the app to see all keys.'
Write-Host ''

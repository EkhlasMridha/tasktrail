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

    The version: Cargo.toml holds major.minor; the patch is the number of commits since the
    commit that last changed that `version =` line. `install.ps1 minor` or `major` bumps
    Cargo.toml, commits only Cargo.toml and Cargo.lock, tags vX.Y.0 here (never pushed),
    then builds X.Y.0.

.PARAMETER Bump
    major, minor or patch (the first argument). patch, or none: build
    major.minor.<commits since the last version bump>. minor: x.1.y -> x.2.0; major:
    1.x.y -> 2.0.0. Both commit Cargo.toml and Cargo.lock and tag v<new> here; nothing is
    ever pushed. Only when building from source.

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
    Runs `tasktrail uninstall`: removes the programs, the PATH entry, the tasktrail://
    registration, TaskTrail's git hooks and its VS Code extension, then asks whether to
    delete all TaskTrail data too (and the task worktrees it made).

.PARAMETER DeleteData
    With -Uninstall: delete data\ without asking.

.PARAMETER Yes
    Never ask: data\ is kept unless -DeleteData is given.

.PARAMETER PrintVersion
    Work out the version (and bump it, with major or minor), print it, and stop before
    building.

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\install.ps1

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File .\install.ps1 minor
#>
[CmdletBinding()]
param(
    [Parameter(Position = 0)]
    [ValidateSet('major', 'minor', 'patch')]
    [string]$Bump,
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'Programs\tasktrail'),
    [string]$From,
    [switch]$FromSource,
    [switch]$NoPath,
    [switch]$NoProtocol,
    [switch]$Uninstall,
    [switch]$DeleteData,
    [switch]$Yes,
    [switch]$PrintVersion
)
if ($Bump -eq 'patch') { $Bump = '' }

$ErrorActionPreference = 'Stop'
$Toolchain = $null   # chosen at build time (MSVC if available, else GNU + MinGW)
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
# major.minor.patch from Cargo.toml's first `version =` line (the workspace's).
function Get-CargoVersion([string]$Dir) {
    $line = Select-String -Path (Join-Path $Dir 'Cargo.toml') -Pattern '^version\s*=\s*"(\d+)\.(\d+)\.(\d+)"' | Select-Object -First 1
    if (-not $line) { return $null }
    $m = $line.Matches[0]
    return @([int]$m.Groups[1].Value, [int]$m.Groups[2].Value, [int]$m.Groups[3].Value)
}

# major.minor from Cargo.toml, and the patch: commits since the commit that last changed
# that line (so a version bump starts again at 0).
function Get-VersionNumber([string]$Dir) {
    if (-not (Test-Command 'git')) { return '' }
    $v = Get-CargoVersion $Dir
    if (-not $v) { return '' }
    $base = Invoke-Tool { git -C $Dir log -1 --format=%H -G '^version *=' -- Cargo.toml 2>$null }
    if ($LASTEXITCODE -eq 0 -and $base) {
        $count = Invoke-Tool { git -C $Dir rev-list --count "$base..HEAD" 2>$null }
    } else {
        $count = Invoke-Tool { git -C $Dir rev-list --count HEAD 2>$null }
    }
    if ($LASTEXITCODE -ne 0 -or -not "$count") { return '' }
    return "$($v[0]).$($v[1]).$count"
}

function Test-Shallow([string]$Dir) {
    $s = Invoke-Tool { git -C $Dir rev-parse --is-shallow-repository 2>$null }
    return "$s".Trim() -eq 'true'
}

# major / minor: Cargo.toml and Cargo.lock get the new version, in one commit of their own,
# tagged here. Anything else uncommitted is left alone. Nothing is pushed.
function Invoke-VersionBump([string]$Dir, [string]$Kind) {
    if (-not (Test-Command 'git')) { throw 'the version is set from git: git is not on PATH' }
    Invoke-Tool { git -C $Dir rev-parse HEAD } -Quiet
    if ($LASTEXITCODE -ne 0) { throw "the version is set when building from source in a git checkout: $Dir isn't one" }
    if (Test-Shallow $Dir) { throw 'this is a shallow clone: run `git fetch --unshallow` first' }
    $gitDir = "$(Invoke-Tool { git -C $Dir rev-parse --absolute-git-dir })".Trim()
    foreach ($f in @('MERGE_HEAD', 'rebase-merge', 'rebase-apply', 'CHERRY_PICK_HEAD')) {
        if (Test-Path (Join-Path $gitDir $f)) { throw 'a merge or rebase is in progress: finish it first' }
    }
    $dirty = Invoke-Tool { git -C $Dir status --porcelain -- Cargo.toml Cargo.lock }
    if ($dirty) { throw 'Cargo.toml or Cargo.lock has uncommitted changes: commit or undo them first (the version bump commits only the version)' }
    $v = Get-CargoVersion $Dir
    if (-not $v) { throw "no version = `"x.y.z`" line in $(Join-Path $Dir 'Cargo.toml')" }
    $now = "$($v[0]).$($v[1]).$($v[2])"
    $new = if ($Kind -eq 'major') { "$($v[0] + 1).0.0" } else { "$($v[0]).$($v[1] + 1).0" }
    Invoke-Tool { git -C $Dir rev-parse -q --verify "refs/tags/v$new" } -Quiet
    if ($LASTEXITCODE -eq 0) { throw "tag v$new already exists: pick another bump or remove the tag" }
    Write-Step "Version $now -> $new"
    $toml = Join-Path $Dir 'Cargo.toml'
    $text = [IO.File]::ReadAllText($toml)
    # The first `version =` line only: the workspace's.
    $re = [regex]'(?m)^version\s*=\s*"[^"]*"'
    [IO.File]::WriteAllText($toml, $re.Replace($text, "version = `"$new`"", 1))
    $files = @('Cargo.toml')
    if (Test-Path (Join-Path $Dir 'Cargo.lock')) {
        Push-Location $Dir
        try { Invoke-Tool { cargo update -w --offline } -Quiet } finally { Pop-Location }
        if ($LASTEXITCODE -ne 0) {
            Invoke-Tool { git -C $Dir checkout -- Cargo.toml } -Quiet
            throw 'cargo update -w --offline failed: Cargo.lock is unchanged, and so is Cargo.toml'
        }
        $files += 'Cargo.lock'
    }
    Invoke-Tool { git -C $Dir commit -q -m "chore: version $new" -- @files }
    if ($LASTEXITCODE -ne 0) { throw 'the version commit failed' }
    Invoke-Tool { git -C $Dir tag -a "v$new" -m "version $new" }
    if ($LASTEXITCODE -ne 0) { throw "the commit is made but tagging v$new failed" }
    Write-Ok "Committed and tagged v$new here. Push it when you're ready."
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

# ---------------------------------------------------------------- build environment
# Everything below makes a bare machine able to compile TaskTrail without manual steps.
try { [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12 } catch {}
$ProgressPreference = 'SilentlyContinue'   # Invoke-WebRequest is very slow with the progress bar on 5.1

# Pick up PATH changes made by installers that ran during this script.
function Update-SessionPath {
    $machine = [Environment]::GetEnvironmentVariable('Path', 'Machine')
    $user = [Environment]::GetEnvironmentVariable('Path', 'User')
    $env:Path = (@($machine, $user, "$env:USERPROFILE\.cargo\bin") | Where-Object { $_ }) -join ';'
}

function Install-WithWinget([string]$Id) {
    if (-not (Test-Command 'winget')) { return $false }
    Invoke-Tool { winget install --id $Id -e --silent --accept-package-agreements --accept-source-agreements --disable-interactivity } -Quiet
    Update-SessionPath
    return $true
}

function Ensure-Rustup {
    Update-SessionPath
    if ((Test-Command 'cargo') -and (Test-Command 'rustup')) { return }
    Write-Note 'Rust is not installed: installing rustup...'
    $init = Join-Path ([IO.Path]::GetTempPath()) 'rustup-init.exe'
    Invoke-WebRequest -UseBasicParsing -Uri 'https://win.rustup.rs/x86_64' -OutFile $init
    Invoke-Tool { & $init -y --profile minimal --default-toolchain none --no-modify-path } -Quiet
    Remove-Item $init -Force -ErrorAction SilentlyContinue
    Update-SessionPath
    if (-not (Test-Command 'rustup')) { throw 'Installing Rust (rustup) failed. Check your internet connection and run this script again.' }
}

# The Visual Studio C++ build tools (MSVC linker), if present.
function Test-MsvcTools {
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    if (-not (Test-Path $vswhere)) { return $false }
    $found = & $vswhere -products '*' -latest -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath 2>$null
    return [bool]$found
}

# MinGW's gcc and dlltool (the Rust GNU toolchain needs both). Looks in PATH, then in the
# places winget, MSYS2 and this script put it.
function Find-MingwBin {
    $local = Join-Path $env:LOCALAPPDATA 'tasktrail-toolchain'
    $candidates = @(
        (Get-ChildItem "$env:LOCALAPPDATA\Microsoft\WinGet\Packages\BrechtSanders.WinLibs*" -Directory -ErrorAction SilentlyContinue | ForEach-Object { Join-Path $_.FullName 'mingw64\bin' }),
        (Join-Path $local 'mingw64\bin'),
        'C:\msys64\ucrt64\bin', 'C:\msys64\mingw64\bin'
    ) | Where-Object { $_ }
    foreach ($dir in $candidates) {
        if ((Test-Path (Join-Path $dir 'gcc.exe')) -and (Test-Path (Join-Path $dir 'dlltool.exe'))) { return $dir }
    }
    return $null
}

function Ensure-Mingw {
    if ((Test-Command 'gcc') -and (Test-Command 'dlltool')) { return }
    $bin = Find-MingwBin
    if (-not $bin) {
        Write-Note 'No C toolchain found: installing MinGW-w64 (WinLibs)...'
        if (Install-WithWinget 'BrechtSanders.WinLibs.POSIX.UCRT') { $bin = Find-MingwBin }
    }
    if (-not $bin) {
        Write-Note 'winget is unavailable or failed: downloading MinGW-w64 directly (about 250 MB)...'
        $release = Invoke-RestMethod -UseBasicParsing -Uri 'https://api.github.com/repos/brechtsanders/winlibs_mingw/releases/latest' -Headers @{ 'User-Agent' = 'tasktrail-installer' }
        $asset = $release.assets | Where-Object { $_.name -match '^winlibs-x86_64-posix-seh-gcc-[\d.]+-mingw-w64ucrt-[\w.-]+\.zip$' } | Select-Object -First 1
        if (-not $asset) { throw 'Could not find a MinGW-w64 download. Install MSYS2 or Visual Studio Build Tools and run this script again.' }
        $zip = Join-Path ([IO.Path]::GetTempPath()) $asset.name
        Invoke-WebRequest -UseBasicParsing -Uri $asset.browser_download_url -OutFile $zip
        $dest = Join-Path $env:LOCALAPPDATA 'tasktrail-toolchain'
        New-Item -ItemType Directory -Force -Path $dest | Out-Null
        Expand-Archive -Path $zip -DestinationPath $dest -Force
        Remove-Item $zip -Force -ErrorAction SilentlyContinue
        $bin = Find-MingwBin
    }
    if (-not $bin) { throw 'Installing MinGW-w64 failed. Install MSYS2 or Visual Studio Build Tools and run this script again.' }
    $env:Path = "$bin;$env:Path"   # this build only; the user's PATH is left alone
    Write-Ok "MinGW-w64 ready ($bin)"
}

# Returns the rustup toolchain to build with, after making sure its linker exists.
function Resolve-Toolchain {
    if (Test-MsvcTools) { Write-Ok 'Visual Studio C++ tools found: using the MSVC toolchain'; return 'stable-x86_64-pc-windows-msvc' }
    Write-Note 'No Visual Studio C++ tools: using the GNU toolchain with MinGW-w64'
    Ensure-Mingw
    return 'stable-x86_64-pc-windows-gnu'
}

function Confirm-Yes([string]$Question) {
    if ($Yes) { return $false }
    $answer = Read-Host "    $Question [y/N]"
    return $answer -match '^[Yy]'
}

# ---------------------------------------------------------------- uninstall
if ($Uninstall) {
    # `tasktrail uninstall` does it all: it also asks about the task worktrees, removes the git
    # hooks, the VS Code extension and the shared dependencies, and deletes tasktrail.exe once
    # it has ended. -NoPath / -NoProtocol keep this script's own way.
    $exe = Join-Path $InstallDir 'tasktrail.exe'
    $hasCommand = $false
    if ((Test-Path $exe) -and -not $NoPath -and -not $NoProtocol) {
        Invoke-Tool { & $exe uninstall --help } -Quiet
        $hasCommand = ($LASTEXITCODE -eq 0)
    }
    if ($hasCommand) {
        $commandArgs = @('uninstall')
        if ($Yes) { $commandArgs += '--yes' }
        if ($DeleteData) { $commandArgs += '--delete-data' }
        Invoke-Tool { & $exe @commandArgs }
        exit $LASTEXITCODE
    }
    # An older install, without that command.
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
if (Test-Command 'git') { Write-Ok (git --version) } else {
    Write-Note 'Git is not installed: installing it with winget...'
    if ((Install-WithWinget 'Git.Git') -and (Test-Command 'git')) { Write-Ok (git --version) } else { Write-Warn 'Git is not on PATH: TaskTrail needs it (https://git-scm.com/download/win).' }
}
if (Test-Command 'claude') { Write-Ok 'Claude Code found' } else { Write-Warn 'Claude Code (claude) is not on PATH: the agents need it.' }

# ---------------------------------------------------------------- get the programs
$prebuiltDir = $PSScriptRoot
$cargoToml = Join-Path $PSScriptRoot 'Cargo.toml'
$hasAll = { param($dir) -not ($Programs | Where-Object { -not (Test-Path (Join-Path $dir $_)) }) }

if ($Bump -and ($From -or ((& $hasAll $prebuiltDir) -and -not $FromSource) -or -not (Test-Path $cargoToml))) {
    throw "the version is set when building from source: $Bump needs the source folder (and -FromSource if prebuilt programs sit next to this script)"
}

if ($From) {
    if (-not (& $hasAll $From)) { throw "$From must hold $($Programs -join ' and ')." }
    Write-Step "Using the programs in $From"
    $sourceDir = $From
} elseif ((& $hasAll $prebuiltDir) -and -not $FromSource) {
    Write-Step 'Using the prebuilt programs next to this script'
    $sourceDir = $prebuiltDir
} elseif (Test-Path $cargoToml) {
    Write-Step 'Building from source'
    if ($Bump) { Invoke-VersionBump $PSScriptRoot $Bump }
    if ((Test-Command 'git') -and (Test-Shallow $PSScriptRoot)) {
        Write-Warn 'this is a shallow clone: the patch number may be low (git fetch --unshallow fixes it)'
    }
    if ($PrintVersion) {
        $n = Get-VersionNumber $PSScriptRoot
        if (-not $n) { $v = Get-CargoVersion $PSScriptRoot; if ($v) { $n = $v -join '.' } }
        Write-Output $n
        return
    }
    Ensure-Rustup
    $Toolchain = Resolve-Toolchain
    Invoke-Tool { rustup toolchain install $Toolchain --profile minimal --no-self-update }
    if ($LASTEXITCODE -ne 0) { throw "Could not install the Rust toolchain $Toolchain." }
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
    # The programs that VS Code windows run (tasktrail editor attach) end by themselves just
    # after the daemon stops: give them a moment to let go of the file.
    for ($try = 1; ; $try++) {
        try {
            Copy-Item (Join-Path $sourceDir $p) $target -Force
            break
        } catch {
            if ($try -ge 10) { throw "Could not replace $target. Close TaskTrail and try again." }
            Start-Sleep -Milliseconds 300
        }
    }
    Write-Ok "copied $p"
}
$exe = Join-Path $InstallDir 'tasktrail.exe'
if (-not $NoPath) { Add-ToUserPath $InstallDir }
if (-not $NoProtocol) { Register-Protocol $exe }
$version = Invoke-Tool { & $exe --version }
Write-Ok "$version installed (data\ kept)"

# TaskTrail for VS Code (PLAN-29, 29.7 C): built from editors\vscode when Node is here.
$vscodeDir = Join-Path $PSScriptRoot 'editors\vscode'
if (Test-Path (Join-Path $vscodeDir 'package.json')) {
    Write-Step 'TaskTrail for VS Code'
    if ((Get-Command node -ErrorAction SilentlyContinue) -and (Get-Command npm -ErrorAction SilentlyContinue)) {
        $vsix = Join-Path $InstallDir 'tasktrail-vscode.vsix'
        # npm writes warnings (deprecations, peer deps) to stderr: Invoke-Tool keeps them
        # from stopping the installer, the exit code says whether a step failed, and the
        # output goes to a log for when it did. This step is optional: whatever goes wrong
        # here, TaskTrail itself is installed already, so it only warns.
        $log = Join-Path ([IO.Path]::GetTempPath()) 'tasktrail-vscode-build.log'
        $built = $false
        Push-Location $vscodeDir
        try {
            Set-Content -Path $log -Value "TaskTrail for VS Code build, $(Get-Date)" -Encoding utf8
            $steps = @(
                @{ Name = 'npm ci'; Run = { npm ci --no-audit --no-fund } },
                @{ Name = 'npm run compile'; Run = { npm run -s compile } },
                @{ Name = 'vsce package'; Run = { npx --no-install vsce package --no-dependencies --skip-license --allow-missing-repository -o $vsix } }
            )
            $built = $true
            foreach ($step in $steps) {
                Add-Content -Path $log -Value "`n> $($step.Name)" -Encoding utf8
                Invoke-Tool { & $step.Run 2>&1 | ForEach-Object { "$_" } | Add-Content -Path $log -Encoding utf8 }
                if ($LASTEXITCODE -ne 0) {
                    Add-Content -Path $log -Value "$($step.Name) failed (exit $LASTEXITCODE)" -Encoding utf8
                    $built = $false
                    break
                }
            }
        } catch {
            Add-Content -Path $log -Value "$_" -Encoding utf8 -ErrorAction SilentlyContinue
            $built = $false
        } finally {
            Pop-Location
        }
        if ($built -and (Test-Path $vsix)) {
            Write-Ok "built $vsix"
            Invoke-Tool { & $exe editor install --vsix $vsix }
            if ($LASTEXITCODE -eq 0) { Write-Ok 'installed in your editor' }
            else { Write-Warn 'not installed in an editor: run "tasktrail editor install" once VS Code is set as the editor (Settings -> Editor).' }
        } else {
            Write-Warn "VS Code extension not built (TaskTrail itself is installed). What npm said: $log"
        }
    } else {
        Write-Warn "VS Code extension not built: Node and npm weren't found. Install Node, then run the installer again."
    }
}

Write-Host ''
Write-Host ' Done! ' -ForegroundColor Black -BackgroundColor Green
Write-Host '  1. Open a NEW terminal so PATH is refreshed.'
Write-Host '  2. cd into a git repo and run:  tasktrail init   (then just: tasktrail)'
Write-Host '  3. Press ? inside the app to see all keys.'
Write-Host ''

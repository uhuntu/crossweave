<#
.SYNOPSIS
Installs Crossweave's commands (cw, cx, plus compatibility aliases) as native
.cmd launchers on PATH -- no Git Bash/WSL/Cygwin required.

Run after cloning:
  .\install.ps1

Or as a one-liner, which clones the repo first:
  irm https://raw.githubusercontent.com/uhuntu/crossweave/master/install.ps1 | iex
#>

$ErrorActionPreference = "Stop"
# PS 7.3+ otherwise turns any stderr output from the python/git probes below
# into a terminating error even on exit code 0; harmless to set on older
# versions, where this preference variable doesn't exist yet.
$PSNativeCommandUseErrorActionPreference = $false

$RepoUrl = if ($env:CROSSWEAVE_REPO_URL) { $env:CROSSWEAVE_REPO_URL } else { "https://github.com/uhuntu/crossweave.git" }
# Prebuilt binaries come from GitHub Releases (see .github/workflows/release.yml).
# CROSSWEAVE_RELEASE_BASE overrides the download base URL (mirror or test
# server); CROSSWEAVE_NO_PREBUILT=1 skips this path entirely.
function Get-PrebuiltExe {
    if ($env:CROSSWEAVE_NO_PREBUILT) { return $null }
    $arch = $env:PROCESSOR_ARCHITECTURE
    # ARM64 Windows runs x64 binaries under emulation.
    if ($arch -ne "AMD64" -and $arch -ne "ARM64") { return $null }
    $base = if ($env:CROSSWEAVE_RELEASE_BASE) { $env:CROSSWEAVE_RELEASE_BASE.TrimEnd('/') } else { "https://github.com/uhuntu/crossweave/releases/latest/download" }
    $asset = "cw-x86_64-pc-windows-msvc.exe"
    $destDir = Join-Path $HOME ".local\share\crossweave-bin"
    $dest = Join-Path $destDir "cw.exe"
    $tmp = Join-Path ([IO.Path]::GetTempPath()) ("cw-" + [Guid]::NewGuid().ToString("N") + ".exe")
    $oldProgress = $ProgressPreference
    $ProgressPreference = "SilentlyContinue"  # progress bar makes Windows PowerShell 5.1 downloads very slow
    try {
        try { [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12 } catch {}
        Write-Host "Downloading prebuilt cw binary..."
        $expected = $null
        for ($i = 1; $i -le 3; $i++) {
            try {
                $raw = (Invoke-WebRequest -UseBasicParsing -Uri "$base/$asset.sha256").Content
                # served as application/octet-stream, so Content is byte[] rather than string
                if ($raw -is [byte[]]) { $raw = [Text.Encoding]::UTF8.GetString($raw) }
                $expected = ([string]$raw).Trim().Split()[0].ToLower()
                Invoke-WebRequest -UseBasicParsing -Uri "$base/$asset" -OutFile $tmp
                break
            } catch {
                $expected = $null
                if ($i -lt 3) { Start-Sleep -Seconds (2 * $i) }  # connections to GitHub get reset now and then
            }
        }
        if (-not $expected -or -not (Test-Path $tmp)) {
            Write-Warning "crossweave: could not download a prebuilt binary; falling back to building from source."
            return $null
        }
        $actual = (Get-FileHash -Algorithm SHA256 -Path $tmp).Hash.ToLower()
        if ($actual -ne $expected) {
            Write-Warning "crossweave: checksum mismatch for the downloaded binary; ignoring it."
            return $null
        }
        New-Item -ItemType Directory -Force -Path $destDir | Out-Null
        Move-Item -Force -Path $tmp -Destination $dest
        return $dest
    } catch {
        Write-Warning "crossweave: prebuilt install failed: $_"
        return $null
    } finally {
        $ProgressPreference = $oldProgress
        Remove-Item -Force -ErrorAction SilentlyContinue $tmp
    }
}
$BinDir = if ($env:CROSSWEAVE_BIN_DIR) { $env:CROSSWEAVE_BIN_DIR } elseif ($env:CLISWEAVE_BIN_DIR) { $env:CLISWEAVE_BIN_DIR } elseif ($env:AIMUX_BIN_DIR) { $env:AIMUX_BIN_DIR } else { Join-Path $HOME ".local\bin" }

# When run via `irm | iex` there's no script file on disk, so $PSCommandPath
# is empty -- guard the lookup instead of assuming a local clone, same idea
# as install.sh's BASH_SOURCE[0] check. The fetched clone is re-entered
# through iex as well, NOT as a file: & file.ps1 obeys the machine's
# execution policy, and Restricted -- the factory default on Windows
# client -- forbids every .ps1, which killed this one-liner right after
# the clone on exactly the machines it exists for (seen live 2026-10-11).
# An iex'd string carries no policy; CROSSWEAVE_INSTALL_FROM hands the
# re-entered pass its script directory, since $PSCommandPath is empty
# there too.
#
# Both passes run in the caller's own session when pasted into a live
# PowerShell, so this script may never call `exit`: it would close the
# window that ran it -- the "installer flashed away" report, which was
# the SUCCESS path flashing (seen live 2026-10-11). Failures throw (a
# loud red error; the session survives; -File still exits 1) and the
# re-entry returns. The env var is consumed on entry rather than cleaned
# up on exit, so a throw cannot leave it behind and a second run in the
# same window re-derives it -- otherwise the leftover var would silently
# skip the pull and relink stale code.
if ($PSCommandPath -and (Test-Path (Join-Path (Split-Path $PSCommandPath -Parent) "bin\cw"))) {
    $ScriptDir = Split-Path $PSCommandPath -Parent
} elseif ($env:CROSSWEAVE_INSTALL_FROM -and (Test-Path (Join-Path $env:CROSSWEAVE_INSTALL_FROM "bin\cw"))) {
    $ScriptDir = $env:CROSSWEAVE_INSTALL_FROM
    Remove-Item Env:\CROSSWEAVE_INSTALL_FROM -ErrorAction SilentlyContinue
} else {
    # No clone yet. Prefer a prebuilt release binary: it needs no git, no
    # Python and no Rust toolchain. Only when it cannot be fetched do we fall
    # back to cloning (and then to cargo or Python).
    $Prebuilt = Get-PrebuiltExe
    if ($Prebuilt) {
        $ScriptDir = $null
    } else {
    if (-not (Get-Command git -ErrorAction SilentlyContinue)) {
        throw "crossweave: could not download a prebuilt binary and git is not installed to fetch the repo. Install Git for Windows and re-run."
    }
    $RepoDir = if ($env:CROSSWEAVE_REPO_DIR) { $env:CROSSWEAVE_REPO_DIR } elseif ($env:CLISWEAVE_REPO_DIR) { $env:CLISWEAVE_REPO_DIR } elseif ($env:AIMUX_REPO_DIR) { $env:AIMUX_REPO_DIR } else { Join-Path $HOME ".local\share\crossweave" }
    if (Test-Path (Join-Path $RepoDir ".git")) {
        git -C $RepoDir pull --ff-only
        if ($LASTEXITCODE -ne 0) {
            # install.sh aborts here under set -e; silently installing
            # whatever the clone already had is the one outcome worse than
            # stopping, since the whole point of re-running is the update.
            throw "crossweave: could not fast-forward the clone at $RepoDir. Resolve the git error above (or point CROSSWEAVE_REPO_DIR somewhere fresh) and re-run."
        }
    } else {
        git clone --depth 1 $RepoUrl $RepoDir
    }
    $env:CROSSWEAVE_INSTALL_FROM = $RepoDir
    Invoke-Expression (Get-Content -Raw (Join-Path $RepoDir "install.ps1"))
    return
    }
}

New-Item -ItemType Directory -Force -Path $BinDir | Out-Null

# Windows ships `python.exe`/`py.exe`, not `python3.exe` -- and the Microsoft
# Store's `python3` PATH alias is a no-op stub that exits without doing
# anything even when a real interpreter is installed under a different name.
# Probe by actually running each candidate rather than trusting PATH presence.
function Get-WorkingPython {
    foreach ($cmd in @("python", "python3")) {
        $exe = Get-Command $cmd -ErrorAction SilentlyContinue
        if ($exe) {
            & $exe.Source -c "pass" 2>$null | Out-Null
            if ($LASTEXITCODE -eq 0) { return @{ Path = $exe.Source; Args = @() } }
        }
    }
    $py = Get-Command py -ErrorAction SilentlyContinue
    if ($py) {
        & $py.Source -3 -c "pass" 2>$null | Out-Null
        if ($LASTEXITCODE -eq 0) { return @{ Path = $py.Source; Args = @("-3") } }
    }
    return $null
}

$RustExe = $null
if ($Prebuilt) { $RustExe = $Prebuilt }
$RustManifest = if ($ScriptDir) { Join-Path $ScriptDir "rust\Cargo.toml" } else { $null }
if (-not $RustExe -and -not $env:CROSSWEAVE_NO_RUST -and $RustManifest -and (Test-Path $RustManifest)) {
    $CargoCmd = Get-Command cargo -ErrorAction SilentlyContinue
    if ($CargoCmd) {
        Write-Host "Building native Rust binary (release)..."
        & $CargoCmd.Source build --manifest-path $RustManifest --release --locked
        $CandidateExe = Join-Path $ScriptDir "rust\target\release\cw.exe"
        if ($LASTEXITCODE -eq 0 -and (Test-Path $CandidateExe)) {
            $RustExe = $CandidateExe
        }
    }
}

# Running from a clone without a usable cargo build: a prebuilt binary still
# beats requiring Python.
if (-not $RustExe -and -not $env:CROSSWEAVE_NO_RUST) {
    $RustExe = Get-PrebuiltExe
}
$Python = $null
$PyArgsStr = ""
if (-not $RustExe) {
    $Python = Get-WorkingPython
    if (-not $Python) {
        throw "crossweave: no working Python 3 interpreter found (tried python, python3, py -3). Install Python from https://python.org and re-run."
    }
    $PyArgsStr = ($Python.Args -join " ")
}

# cw are plain Python scripts with a `#!/usr/bin/env python3`
# shebang, which only Git Bash/WSL/msys know how to run. A .cmd launcher
# runs natively from both cmd.exe and PowerShell (PATHEXT covers .cmd), and
# always invokes the *current* file at $Target -- nothing is copied, so a
# later `git pull` in the clone is picked up automatically, same promise
# install.sh makes with its symlinks.
function Write-Launcher($Name, $Target) {
    $cmdPath = Join-Path $BinDir "$Name.cmd"
    if ($RustExe -and $Target -eq $RustExe) {
        $lines = @(
            "@echo off"
            "`"$Target`" %*"
        )
    } else {
        $pyPart = if ($PyArgsStr) { "`"$($Python.Path)`" $PyArgsStr" } else { "`"$($Python.Path)`"" }
        $lines = @(
            "@echo off"
            "$pyPart `"$Target`" %*"
        )
    }
    Set-Content -Path $cmdPath -Value $lines -Encoding oem
    Write-Host "linked $cmdPath -> $Target"
}

$CwTarget = if ($RustExe) { $RustExe } else { Join-Path $ScriptDir "bin\cw" }
$CxTarget = if ($RustExe) { $RustExe } else { Join-Path $ScriptDir "bin\cx" }

# Older installers wrote identical cw/crossweave wrappers (and used bin\cx
# for the Python cx wrapper). Only replace a short command if it matches
# that generated format and the previous self-named launcher. A command
# installed by another tool, a custom wrapper, or a link is left alone.
function Get-PlainLauncherLines($Path) {
    $item = Get-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
    if ($item -and -not $item.PSIsContainer -and
        -not ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        Get-Content -LiteralPath $Path -Encoding oem -ErrorAction SilentlyContinue
    }
}

$Previous = @(Get-PlainLauncherLines (Join-Path $BinDir "crossweave.cmd"))
function Install-ShortLauncher($Name, $Target) {
    $path = Join-Path $BinDir "$Name.cmd"
    if (-not (Get-Item -LiteralPath $path -Force -ErrorAction SilentlyContinue)) {
        Write-Launcher $Name $Target
        return
    }

    $existing = @(Get-PlainLauncherLines $path)
    if ($Previous.Count -eq 2 -and $existing.Count -eq 2 -and
        $Previous[0] -ceq '@echo off' -and $existing[0] -ceq $Previous[0]) {
        $expected = $Previous[1]
        if ($expected -match '^"[^"]+"(?: -3)? "[^"]+\\bin\\cw" %\*$') {
            if ($Name -eq "cx") { $expected = $expected -replace '\\bin\\cw" %\*$', '\bin\cx" %*' }
        } elseif ($expected -notmatch '^"[^"]+\\(?:crossweave-bin|target\\release)\\cw\.exe" %\*$') {
            $expected = $null
        }
        if ($expected -and $existing[1] -ceq $expected) {
            Write-Launcher $Name $Target
            return
        }
    }
    Write-Warning "$path already exists; leaving it unchanged"
}

Install-ShortLauncher "cw" $CwTarget
Install-ShortLauncher "cx" $CxTarget
# crossweave is the self-named command; clisweave/aim/aimux are compatibility
# aliases from the earlier names. ai-sessions is deliberately NOT installed
# anymore: an active PyPI package of the same name owns that word, and
# `cw sessions` / `cw resume` is the same surface.
Write-Launcher "crossweave" $CwTarget
Write-Launcher "clisweave" $CwTarget
Write-Launcher "aim" $CwTarget
Write-Launcher "aimux" $CwTarget

# Make commands available immediately, including when invoked through irm | iex.
if (($env:Path -split ';') -notcontains $BinDir) {
    $env:Path = "$BinDir;$env:Path"
}

# Persist only the user PATH, without copying machine PATH entries into it.
try {
    $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    if (($userPath -split ';') -notcontains $BinDir) {
        $newUserPath = if ($userPath) { "$BinDir;$userPath" } else { $BinDir }
        [Environment]::SetEnvironmentVariable('Path', $newUserPath, 'User')
        Write-Host "Added $BinDir to user PATH."
    }
} catch {
    Write-Warning "Could not save user PATH: $_. Commands are available in this session; add $BinDir to user PATH for future terminals."
}

Write-Host "Done. Try: cw --help"

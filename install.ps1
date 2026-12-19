<#
.SYNOPSIS
Installs crossweave's native cw.exe and .cmd launchers on PATH for its
commands: cw, cx and crossweave, plus the legacy names clisweave, aim, aimux,
ai and ai-sessions (which acts like `cw sessions`). No Git Bash/WSL/Cygwin
required.

One-liner (prebuilt binary for x64 and ARM64; clones and builds with cargo
only when no prebuilt binary can be downloaded):
  irm https://raw.githubusercontent.com/uhuntu/crossweave/master/install.ps1 | iex

From a clone (builds with cargo; without cargo it downloads the prebuilt
binary instead):
  .\install.ps1
#>

$ErrorActionPreference = "Stop"
# PS 7.3+ otherwise turns any stderr output from the git/cargo calls below
# into a terminating error even on exit code 0; harmless to set on older
# versions, where this preference variable doesn't exist yet.
$PSNativeCommandUseErrorActionPreference = $false

$RepoUrl = if ($env:CROSSWEAVE_REPO_URL) { $env:CROSSWEAVE_REPO_URL } else { "https://github.com/uhuntu/crossweave.git" }
$ReleasesUrl = "https://github.com/uhuntu/crossweave/releases"
# Prebuilt binaries come from GitHub Releases (see .github/workflows/release.yml).
# CROSSWEAVE_RELEASE_BASE overrides the download base URL (mirror or test
# server); CROSSWEAVE_NO_PREBUILT=1 skips this path entirely.
function Get-PrebuiltExe {
    if ($env:CROSSWEAVE_NO_PREBUILT) { return $null }
    $arch = $env:PROCESSOR_ARCHITECTURE
    # ARM64 gets its native build; releases before 0.5.0 only had x64, which
    # ARM64 Windows runs under emulation, so that is the fallback.
    $assets = @(switch ($arch) {
        "AMD64" { "cw-x86_64-pc-windows-msvc.exe" }
        "ARM64" { "cw-aarch64-pc-windows-msvc.exe", "cw-x86_64-pc-windows-msvc.exe" }
    })
    if ($assets.Count -eq 0) { return $null }
    $base = if ($env:CROSSWEAVE_RELEASE_BASE) { $env:CROSSWEAVE_RELEASE_BASE.TrimEnd('/') } else { "$ReleasesUrl/latest/download" }
    $destDir = Join-Path $HOME ".local\share\crossweave-bin"
    $dest = Join-Path $destDir "cw.exe"
    $tmp = Join-Path ([IO.Path]::GetTempPath()) ("cw-" + [Guid]::NewGuid().ToString("N") + ".exe")
    $oldProgress = $ProgressPreference
    $ProgressPreference = "SilentlyContinue"  # progress bar makes Windows PowerShell 5.1 downloads very slow
    try {
        try { [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12 } catch {}
        Write-Host "Downloading prebuilt cw binary..."
        $expected = $null
        foreach ($asset in $assets) {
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
            if ($expected -and (Test-Path $tmp)) { break }
        }
        if (-not $expected -or -not (Test-Path $tmp)) {
            Write-Warning "crossweave: could not download a prebuilt binary."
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

function Get-Cargo {
    $cargo = Get-Command cargo -ErrorAction SilentlyContinue
    if ($cargo) { return $cargo.Source }
    $userCargo = Join-Path $HOME ".cargo\bin\cargo.exe"
    if (Test-Path $userCargo) { return $userCargo }
    return $null
}

$NoInstall = "crossweave: could not install cw: no prebuilt binary could be downloaded and cargo is not installed to build it. Install Rust from https://rustup.rs and run .\install.ps1 in a clone of $RepoUrl, or download cw.exe from $ReleasesUrl."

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
$ScriptDir = $null
$RustExe = $null
if ($PSCommandPath -and (Test-Path (Join-Path (Split-Path $PSCommandPath -Parent) "rust\Cargo.toml"))) {
    $ScriptDir = Split-Path $PSCommandPath -Parent
} elseif ($env:CROSSWEAVE_INSTALL_FROM -and (Test-Path (Join-Path $env:CROSSWEAVE_INSTALL_FROM "rust\Cargo.toml"))) {
    $ScriptDir = $env:CROSSWEAVE_INSTALL_FROM
    Remove-Item Env:\CROSSWEAVE_INSTALL_FROM -ErrorAction SilentlyContinue
} else {
    # No clone yet. Prefer a prebuilt release binary: it needs no git and no
    # Rust toolchain. Only when it cannot be fetched do we clone and build.
    $RustExe = Get-PrebuiltExe
    if (-not $RustExe) {
        if (-not (Get-Cargo)) { throw $NoInstall }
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
            if ($LASTEXITCODE -ne 0) { throw "crossweave: git clone of $RepoUrl failed." }
        }
        $env:CROSSWEAVE_INSTALL_FROM = $RepoDir
        Invoke-Expression (Get-Content -Raw (Join-Path $RepoDir "install.ps1"))
        return
    }
}

if ($ScriptDir) {
    # Running from a clone: build it.
    $Cargo = Get-Cargo
    if ($Cargo) {
        Write-Host "Building cw (release)..."
        & $Cargo build --manifest-path (Join-Path $ScriptDir "rust\Cargo.toml") --release --locked
        if ($LASTEXITCODE -ne 0) { throw "crossweave: cargo build failed." }
        $TargetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $ScriptDir "rust\target" }
        $RustExe = Join-Path $TargetDir "release\cw.exe"
        if (-not (Test-Path $RustExe)) { throw "crossweave: cargo built no cw.exe in $TargetDir\release" }
    } else {
        Write-Warning "crossweave: cargo not found; downloading the prebuilt cw binary instead."
        $RustExe = Get-PrebuiltExe
        if (-not $RustExe) { throw $NoInstall }
    }
}

New-Item -ItemType Directory -Force -Path $BinDir | Out-Null

# A .cmd launcher runs natively from both cmd.exe and PowerShell (PATHEXT
# covers .cmd) and always starts the current cw.exe, so `cw update` (or a
# rebuild in the clone) is picked up without reinstalling. ai-sessions acts
# like `cw sessions`; its launcher names the command in CW_PROG, which cw
# reads in place of argv[0].
function Get-LauncherLines($Name, $Target) {
    if ($Name -eq "ai-sessions") {
        return @("@echo off", "setlocal", "set `"CW_PROG=$Name`"", "`"$Target`" %*")
    }
    return @("@echo off", "`"$Target`" %*")
}

function Write-Launcher($Name, $Target) {
    $cmdPath = Join-Path $BinDir "$Name.cmd"
    Set-Content -Path $cmdPath -Value (Get-LauncherLines $Name $Target) -Encoding oem
    Write-Host "linked $cmdPath -> $Target"
}

function Get-PlainLauncherLines($Path) {
    $item = Get-Item -LiteralPath $Path -Force -ErrorAction SilentlyContinue
    if ($item -and -not $item.PSIsContainer -and
        -not ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        Get-Content -LiteralPath $Path -Encoding oem -ErrorAction SilentlyContinue
    }
}

# The program line of a launcher an earlier crossweave installer wrote, or
# $null for anything else. Python-era launchers ran `"<python>" "<clone>\bin\<name>" %*`;
# those are reduced to the bin\cw form so cw, cx and the aliases compare equal.
function Get-OwnTargetLine($Lines) {
    $Lines = @($Lines)
    if ($Lines.Count -lt 2 -or $Lines[0] -cne '@echo off') { return $null }
    if ($Lines.Count -eq 4) {
        if ($Lines[1] -cne 'setlocal' -or $Lines[2] -cnotmatch '^set "CW_PROG=[^"]+"$') { return $null }
    } elseif ($Lines.Count -ne 2) {
        return $null
    }
    $line = $Lines[$Lines.Count - 1]
    if ($line -match '^("[^"]+"(?: -3)? "[^"]+\\bin\\)[^"\\]+(" %\*)$') {
        return $Matches[1] + 'cw' + $Matches[2]
    }
    if ($line -match '^"[^"]+\\cw\.exe" %\*$') { return $line }
    return $null
}

# cw, cx, ai and ai-sessions are short or generic enough that another tool may
# own them (ai-sessions is also a PyPI package). Only replace one that matches
# the launcher format and target of the previous self-named crossweave.cmd; a
# command installed by another tool, a custom wrapper, or a link is left alone.
$Previous = Get-OwnTargetLine (Get-PlainLauncherLines (Join-Path $BinDir "crossweave.cmd"))
function Install-ShortLauncher($Name, $Target) {
    $path = Join-Path $BinDir "$Name.cmd"
    if (-not (Get-Item -LiteralPath $path -Force -ErrorAction SilentlyContinue)) {
        Write-Launcher $Name $Target
        return
    }
    $existing = Get-OwnTargetLine (Get-PlainLauncherLines $path)
    if ($Previous -and $existing -and $existing -ceq $Previous) {
        Write-Launcher $Name $Target
        return
    }
    Write-Warning "$path already exists; leaving it unchanged"
}

foreach ($name in @("cw", "cx", "ai", "ai-sessions")) {
    Install-ShortLauncher $name $RustExe
}
# crossweave is the self-named command; clisweave, aim and aimux are the
# earlier names, kept for compatibility.
foreach ($name in @("crossweave", "clisweave", "aim", "aimux")) {
    Write-Launcher $name $RustExe
}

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

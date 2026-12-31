param([Parameter(Mandatory)] [string] $Binary)

# Checks install.ps1 on Windows: a source install built with cargo, a clean
# prebuilt install, upgrades from source and from the old Python-era
# launchers, and that unrelated commands are left alone. $Binary must be a
# release build of this commit in rust\target\release, so the source install
# can reuse its build directory.

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$Binary = (Resolve-Path $Binary).Path
$temp = Join-Path ([IO.Path]::GetTempPath()) ("cw-installer " + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $temp | Out-Null
$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
$server = $null
$shortNames = @('cw', 'cx')
$aliasNames = @('crossweave')

function Assert-That($Condition, $Message) {
    if (-not $Condition) { throw $Message }
}

function Set-InstallPaths($Case) {
    $env:CW_SMOKE_HOME = Join-Path $temp "$Case home"
    $env:CROSSWEAVE_REPO_DIR = Join-Path $temp "$Case clone"
    $env:CROSSWEAVE_BIN_DIR = Join-Path $temp "$Case bin"
    New-Item -ItemType Directory -Force -Path $env:CW_SMOKE_HOME, $env:CROSSWEAVE_BIN_DIR | Out-Null
}

function Invoke-Installer {
    # A fresh, Restricted process tests the pasted-command path, not -File.
    $command = @'
$ErrorActionPreference = 'Stop'
if ((Get-ExecutionPolicy) -ne 'Restricted') { throw 'Expected Restricted execution policy' }
Set-Variable -Name HOME -Value $env:CW_SMOKE_HOME -Force
Invoke-Expression (Get-Content -LiteralPath $env:CW_SMOKE_INSTALLER -Raw)
'@
    & (Join-Path $PSHOME 'pwsh.exe') -NoProfile -NonInteractive -ExecutionPolicy Restricted -Command $command
    Assert-That ($LASTEXITCODE -eq 0) 'PowerShell installer failed'
}

function Assert-Launcher($Name, $Target, $Version) {
    $path = Join-Path $env:CROSSWEAVE_BIN_DIR "$Name.cmd"
    $lines = @(Get-Content -LiteralPath $path -Encoding oem)
    $suffix = '"' + $Target + '" %*'
    Assert-That ($lines.Count -eq 2 -and $lines[-1].EndsWith($suffix, [StringComparison]::OrdinalIgnoreCase)) "${Name}: expected target $Target, got $($lines -join ' | ')"
    $actual = (& $path --version | Out-String).Trim()
    Assert-That ($LASTEXITCODE -eq 0 -and $actual -ceq $Version) "${Name}: expected $Version, got $actual"
}

function Assert-AllLaunchers($Target, $Version) {
    foreach ($name in $shortNames + $aliasNames) { Assert-Launcher $name $Target $Version }
}

function Assert-NoLegacyLaunchers {
    foreach ($name in @('clisweave', 'aim', 'aimux', 'ai', 'ai-sessions')) {
        $path = Join-Path $env:CROSSWEAVE_BIN_DIR "$name.cmd"
        Assert-That (-not (Test-Path -LiteralPath $path)) "unexpected legacy launcher $path"
    }
}

try {
    $env:CW_SMOKE_INSTALLER = Join-Path $root 'install.ps1'
    Remove-Item Env:\CROSSWEAVE_INSTALL_FROM -ErrorAction SilentlyContinue
    $env:CROSSWEAVE_REPO_URL = [Uri]::new($root).AbsoluteUri
    $env:CROSSWEAVE_RELEASE_BASE = 'http://127.0.0.1:1'
    $env:CROSSWEAVE_NO_PREBUILT = '1'
    # Reuse the release build of $Binary; only the cloned workspace crates rebuild.
    $env:CARGO_TARGET_DIR = Split-Path (Split-Path $Binary -Parent) -Parent

    Write-Host 'Source install: clone the current checkout and build it with cargo.'
    Set-InstallPaths 'source'
    Invoke-Installer
    $sourceHead = git -C $root rev-parse HEAD
    $clonedHead = git -C $env:CROSSWEAVE_REPO_DIR rev-parse HEAD
    Assert-That ($LASTEXITCODE -eq 0 -and $sourceHead -ceq $clonedHead) 'The installer did not clone the tested commit'
    $sourceTarget = Join-Path $env:CARGO_TARGET_DIR 'release\cw.exe'
    $sourceVersion = (& $sourceTarget --version | Out-String).Trim()
    Assert-That ($LASTEXITCODE -eq 0 -and $sourceVersion -match '^crossweave \d') 'Source build version probe failed'
    Assert-AllLaunchers $sourceTarget $sourceVersion
    Assert-NoLegacyLaunchers
    Remove-Item Env:\CARGO_TARGET_DIR

    $fixture = Join-Path $temp 'assets'
    New-Item -ItemType Directory -Path $fixture | Out-Null
    $asset = Join-Path $fixture 'cw-x86_64-pc-windows-msvc.exe'
    Copy-Item -LiteralPath $Binary -Destination $asset
    $assetHash = (Get-FileHash -LiteralPath $asset -Algorithm SHA256).Hash
    Set-Content -LiteralPath "$asset.sha256" -Value $assetHash.ToLowerInvariant() -Encoding ascii
    $version = (& $asset --version | Out-String).Trim()
    Assert-That ($LASTEXITCODE -eq 0 -and $version -match '^crossweave \d') 'Fixture binary version probe failed'

    $stdout = Join-Path $temp 'http.out'
    $stderr = Join-Path $temp 'http.err'
    $server = Start-Process -FilePath (Get-Command python).Source -ArgumentList '-u', '-m', 'http.server', '0', '--bind', '127.0.0.1' `
        -WorkingDirectory $fixture -RedirectStandardOutput $stdout -RedirectStandardError $stderr -PassThru
    $port = $null
    for ($i = 0; $i -lt 100; $i++) {
        $line = Get-Content -LiteralPath $stdout -Raw -ErrorAction SilentlyContinue
        if ($line -match 'port (\d+)') { $port = $Matches[1]; break }
        if ($server.HasExited) { break }
        Start-Sleep -Milliseconds 100
    }
    Assert-That $port "Fixture HTTP server failed to start: $(Get-Content -LiteralPath $stderr -Raw)"
    $env:CROSSWEAVE_RELEASE_BASE = "http://127.0.0.1:$port"
    Remove-Item Env:\CROSSWEAVE_NO_PREBUILT
    # Failure to use the fixture must fail the test, not clone from elsewhere.
    $env:CROSSWEAVE_REPO_URL = [Uri]::new((Join-Path $temp 'no fallback repo')).AbsoluteUri

    Write-Host 'Clean prebuilt install: verify the installed checksum and every command name.'
    $sourcePaths = @($env:CW_SMOKE_HOME, $env:CROSSWEAVE_REPO_DIR, $env:CROSSWEAVE_BIN_DIR)
    Set-InstallPaths 'prebuilt'
    Invoke-Installer
    $target = Join-Path $env:CW_SMOKE_HOME '.local\share\crossweave-bin\cw.exe'
    Assert-That (-not (Test-Path -LiteralPath $env:CROSSWEAVE_REPO_DIR)) 'Prebuilt installation cloned a repository'
    Assert-That ((Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash -ceq $assetHash) 'Installed binary does not match the fixture'
    Assert-AllLaunchers $target $version
    Assert-NoLegacyLaunchers

    Write-Host 'Upgrade: replace the launchers of the cargo-built source install.'
    $env:CW_SMOKE_HOME, $env:CROSSWEAVE_REPO_DIR, $env:CROSSWEAVE_BIN_DIR = $sourcePaths
    # Run outside the clone, as irm | iex does, so the prebuilt binary is used.
    Invoke-Installer
    $target = Join-Path $env:CW_SMOKE_HOME '.local\share\crossweave-bin\cw.exe'
    Assert-AllLaunchers $target $version
    Assert-NoLegacyLaunchers

    Write-Host 'Upgrade: replace the launchers an old Python-era install wrote.'
    Set-InstallPaths 'python-era'
    $oldClone = Join-Path $env:CW_SMOKE_HOME '.local\share\crossweave'
    foreach ($name in @('cw', 'cx', 'crossweave', 'clisweave', 'aim', 'aimux', 'ai')) {
        $shim = if ($name -eq 'cx') { 'cx' } else { 'cw' }
        $old = "@echo off`r`n`"C:\hostedtoolcache\Python\python.exe`" `"$oldClone\bin\$shim`" %*"
        Set-Content -LiteralPath (Join-Path $env:CROSSWEAVE_BIN_DIR "$name.cmd") -Value $old -Encoding oem
    }
    # A PyPI package of the same name owns this one.
    $foreign = Join-Path $env:CROSSWEAVE_BIN_DIR 'ai-sessions.cmd'
    Set-Content -LiteralPath $foreign -Value "@echo off`r`necho not-Crossweave-ai-sessions" -Encoding oem
    Invoke-Installer
    $target = Join-Path $env:CW_SMOKE_HOME '.local\share\crossweave-bin\cw.exe'
    foreach ($name in $shortNames + $aliasNames) { Assert-Launcher $name $target $version }
    foreach ($name in @('clisweave', 'aim', 'aimux', 'ai')) {
        Assert-That (-not (Test-Path -LiteralPath (Join-Path $env:CROSSWEAVE_BIN_DIR "$name.cmd"))) "legacy $name.cmd was not removed"
    }
    $actual = (& $foreign | Out-String).Trim()
    Assert-That ($actual -ceq 'not-Crossweave-ai-sessions') 'An unrelated ai-sessions.cmd was replaced'

    Write-Host 'Reinstall: leave unrelated short commands untouched.'
    $env:CW_SMOKE_HOME, $env:CROSSWEAVE_REPO_DIR, $env:CROSSWEAVE_BIN_DIR = $sourcePaths
    foreach ($name in 'cw', 'cx', 'ai') {
        Set-Content -LiteralPath (Join-Path $env:CROSSWEAVE_BIN_DIR "$name.cmd") -Value "@echo off`r`necho not-Crossweave-$name" -Encoding oem
    }
    Invoke-Installer
    $target = Join-Path $env:CW_SMOKE_HOME '.local\share\crossweave-bin\cw.exe'
    foreach ($name in 'cw', 'cx', 'ai') {
        $actual = (& (Join-Path $env:CROSSWEAVE_BIN_DIR "$name.cmd") | Out-String).Trim()
        Assert-That ($actual -ceq "not-Crossweave-$name") "Unrelated $name.cmd was replaced"
    }
    Assert-Launcher 'crossweave' $target $version
    Assert-That (-not (Test-Path -LiteralPath (Join-Path $env:CROSSWEAVE_BIN_DIR 'ai-sessions.cmd'))) 'ai-sessions.cmd was installed'
} finally {
    if ($server -and -not $server.HasExited) { Stop-Process -Id $server.Id; $server.WaitForExit() }
    [Environment]::SetEnvironmentVariable('Path', $userPath, 'User')
    Remove-Item -LiteralPath $temp -Recurse -Force
}

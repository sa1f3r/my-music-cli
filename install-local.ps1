# Builds this fork and installs it as the `music` command (Windows).
# The first run keeps the previously installed binary as music.original.exe.
# Usage (from the repo folder): .\install-local.ps1

$env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"

# cargo prints progress to stderr; Windows PowerShell would treat that as an error under "Stop".
cargo build --release --locked
if ($LASTEXITCODE -ne 0) { throw "cargo build failed" }
$ErrorActionPreference = "Stop"

$BinDir = Join-Path $env:LOCALAPPDATA "music-cli"
$ExePath = Join-Path $BinDir "music.exe"
New-Item -ItemType Directory -Force -Path $BinDir | Out-Null

if (Test-Path $ExePath) {
    $backup = Join-Path $BinDir "music.original.exe"
    if (-not (Test-Path $backup)) {
        Rename-Item $ExePath "music.original.exe"
    } else {
        # A running player keeps music.exe locked, but a running exe can still be renamed.
        $old = Join-Path $BinDir "music.old.exe"
        Remove-Item $old -Force -ErrorAction SilentlyContinue
        Rename-Item $ExePath "music.old.exe"
    }
}
Copy-Item (Join-Path $PSScriptRoot "target\release\term-player.exe") $ExePath

$UserPath = [Environment]::GetEnvironmentVariable("Path", "User")
if ($UserPath -notlike "*$BinDir*") {
    [Environment]::SetEnvironmentVariable("Path", "$UserPath;$BinDir", "User")
}
Write-Host "Installed: $ExePath (open a new terminal and type: music)" -ForegroundColor Green

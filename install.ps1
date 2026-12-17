# Baut Alldock und installiert es nach %LOCALAPPDATA%\Programs\Alldock.
# Beim ersten Mal wird der Autostart eingerichtet; Startmenü-Eintrag und Platz in der Taskleiste legt Alldock selbst an.
param([switch]$NoBuild)
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot

if (-not $NoBuild) {
    $env:PATH = "$env:USERPROFILE\.cargo\bin;$env:PATH"
    cargo build --release
    if ($LASTEXITCODE -ne 0) { throw "Build fehlgeschlagen" }
}

$dest = Join-Path $env:LOCALAPPDATA 'Programs\Alldock'
$exe = Join-Path $dest 'Alldock.exe'
$first = -not (Test-Path $exe)
New-Item -ItemType Directory -Force $dest | Out-Null

# Laufende Fassung beenden, damit die Datei ersetzt werden kann.
Get-Process alldock -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $exe } | Stop-Process -Force
Start-Sleep -Milliseconds 400
Copy-Item (Join-Path $PSScriptRoot 'target\release\alldock.exe') $exe -Force

if ($first) { Start-Process $exe -ArgumentList "--setup" } else { Start-Process $exe }
Write-Host "Alldock installiert: $exe"

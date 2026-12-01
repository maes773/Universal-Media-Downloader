# Genera la carpeta portable dist\UMD\ (ejecutar en Windows con Rust instalado).
# Uso:  powershell -ExecutionPolicy Bypass -File scripts\package-windows.ps1
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

cargo build --release -p umd-app
if ($LASTEXITCODE -ne 0) { throw "La compilación falló" }

$dist = Join-Path $root "dist\UMD"
if (Test-Path $dist) { Remove-Item -Recurse -Force $dist }
New-Item -ItemType Directory -Force -Path (Join-Path $dist "tools") | Out-Null
Copy-Item "target\release\umd.exe" $dist
Copy-Item "README.md" $dist
Copy-Item "tools\LEEME.txt" (Join-Path $dist "tools")

Write-Host ""
Write-Host "Listo: $dist"
Write-Host "Copia yt-dlp.exe, ffmpeg.exe y ffprobe.exe en $dist\tools\ y ejecuta umd.exe"

# tools/build_web.ps1 - Compila OrbytOS Web (crates/orbyt-web, WebAssembly) y lo copia a OreoCloud,
# donde se ejecuta como "equipo en la nube".
#
#   powershell -File tools\build_web.ps1                  # release, copia a ..\GitHub\OreoCloud
#   powershell -File tools\build_web.ps1 -Dest C:\ruta    # otra carpeta de OreoCloud
param(
    [string]$Dest = (Join-Path $env:USERPROFILE 'Documents\GitHub\OreoCloud')
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
Push-Location (Join-Path $root 'crates\orbyt-web')
try {
    cargo build --release
    if ($LASTEXITCODE -ne 0) { throw "cargo build falló ($LASTEXITCODE)" }
} finally {
    Pop-Location
}
$wasm = 'C:\Users\erikr\AppData\Local\OrbytOS_wasm\wasm32-unknown-unknown\release\orbyt_web.wasm'
$out = Join-Path $Dest 'assets\pc'
New-Item -ItemType Directory -Force $out | Out-Null
Copy-Item $wasm (Join-Path $out 'orbytos.wasm') -Force
$size = [math]::Round((Get-Item (Join-Path $out 'orbytos.wasm')).Length / 1MB, 1)
Write-Host "OrbytOS Web listo: $out\orbytos.wasm ($size MB)"

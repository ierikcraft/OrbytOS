# Compila Craft y su instalador, y deja CraftSetup.exe en esta carpeta.
#   powershell -ExecutionPolicy Bypass -File build.ps1
$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

cargo build --release
if ($LASTEXITCODE -ne 0) { throw "Falló la compilación de Craft" }

Push-Location installer
cargo build --release
$code = $LASTEXITCODE
Pop-Location
if ($code -ne 0) { throw "Falló la compilación del instalador" }

$target = (cargo metadata --format-version 1 --no-deps | ConvertFrom-Json).target_directory
Copy-Item (Join-Path $target "x86_64-pc-windows-gnu\release\CraftSetup.exe") (Join-Path $PSScriptRoot "CraftSetup.exe") -Force
Write-Host "Listo: $(Join-Path $PSScriptRoot 'CraftSetup.exe')"

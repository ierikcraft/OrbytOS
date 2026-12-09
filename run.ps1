param(
    [switch]$NoBuild,
    [switch]$UseRawImage
)

$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $MyInvocation.MyCommand.Path

if (-not $NoBuild) {
    Push-Location $Root
    cargo build --release
    if ($LASTEXITCODE -ne 0) { Pop-Location; exit $LASTEXITCODE }
    python tools\make_disk_image.py
    if ($LASTEXITCODE -ne 0) { Pop-Location; exit $LASTEXITCODE }
    Pop-Location
}

$Qemu = (Get-Command qemu-system-x86_64 -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source)
if (-not $Qemu -and (Test-Path "C:\Program Files\qemu\qemu-system-x86_64.exe")) {
    $Qemu = "C:\Program Files\qemu\qemu-system-x86_64.exe"
}
if (-not $Qemu) {
    Write-Error "QEMU no encontrado. Instala QEMU o usa .\run-vbox.ps1 con VirtualBox."
}

$OvmfCandidates = @(
    "C:\Program Files\qemu\share\edk2-x86_64-code.fd",
    "C:\Program Files\qemu\share\OVMF.fd"
)
$Ovmf = $OvmfCandidates | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $Ovmf) {
    Write-Error "Firmware OVMF UEFI no encontrado en C:\Program Files\qemu\share."
}

$DriveArg = if ($UseRawImage) {
    "format=raw,file=$(Join-Path $Root 'build\orbytos.img')"
} else {
    "format=raw,file=fat:rw:$(Join-Path $Root 'build\esp')"
}

$bridgeUp = $false
try {
    $pingResp = Invoke-WebRequest -Uri "http://127.0.0.1:8088/ping" -TimeoutSec 1 -UseBasicParsing -ErrorAction Stop
    if ($pingResp.StatusCode -eq 200) { $bridgeUp = $true }
} catch {}

if (-not $bridgeUp) {
    $bridgeScript = Join-Path $Root "tools\web_bridge.py"
    if (Test-Path $bridgeScript) {
        Start-Process -FilePath "python" -ArgumentList "`"$bridgeScript`"" -WindowStyle Hidden
        Start-Sleep -Milliseconds 500
    }
}

$mediaUp = $false
try {
    $mResp = Invoke-WebRequest -Uri "http://127.0.0.1:18442/ping" -TimeoutSec 1 -UseBasicParsing -ErrorAction Stop
    if ($mResp.StatusCode -eq 200) { $mediaUp = $true }
} catch {}
if (-not $mediaUp) {
    $mediaScript = Join-Path $Root "tools\orbyt_media_bridge.py"
    if (Test-Path $mediaScript) {
        Start-Process -FilePath "python" -ArgumentList "`"$mediaScript`"" -WorkingDirectory (Join-Path $Root "tools") -WindowStyle Hidden
        Start-Sleep -Milliseconds 600
    }
}

& $Qemu `
    -machine pc `
    -m 3072M `
    -vga std `
    -rtc base=localtime `
    -netdev user,id=net0 `
    -device e1000,netdev=net0 `
    -drive "if=pflash,format=raw,readonly=on,file=$Ovmf" `
    -drive $DriveArg `
    -serial stdio

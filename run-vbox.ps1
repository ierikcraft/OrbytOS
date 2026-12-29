param(
    [switch]$Headless,
    [switch]$NoBuild,
    [switch]$Nat,
    [switch]$NoWebcam,
    # Attach a small NVMe test disk (build\nvme-test.vdi) to try the NVMe driver.
    [switch]$Nvme,
    [string]$BridgeAdapter = ""
)

$ErrorActionPreference = "Stop"
$Root = Split-Path -Parent $MyInvocation.MyCommand.Path
$VBox = "C:\Program Files\Oracle\VirtualBox\VBoxManage.exe"
$VmName = "OrbytOS"
$VdiPath = Join-Path $Root "build\orbytos.vdi"
$SerialLog = Join-Path $Root "build\serial.log"

if (-not (Test-Path $VBox)) {
    Write-Error "VirtualBox no encontrado en $VBox"
}

function Invoke-VBox {
    param([Parameter(ValueFromRemainingArguments = $true)][object[]]$VBoxArgs)
    $flat = @()
    foreach ($item in $VBoxArgs) {
        if ($item -is [System.Array]) { $flat += $item } else { $flat += $item }
    }
    $prev = $ErrorActionPreference
    $ErrorActionPreference = "Continue"
    $out = & $VBox @flat 2>&1
    $rc = $LASTEXITCODE
    $ErrorActionPreference = $prev
    if ($rc -ne 0) {
        $msg = ($out | Out-String).Trim()
        throw "VBoxManage $($flat -join ' ') falló (código $rc): $msg"
    }
    return $out
}

function Resolve-VBoxBridgeAdapter {
    param([string]$PreferredName)

    if (-not [string]::IsNullOrWhiteSpace($PreferredName)) {
        return $PreferredName.Trim()
    }

    $raw = & $VBox list bridgedifs 2>$null
    if ($LASTEXITCODE -ne 0 -or -not $raw) {
        return $null
    }

    $ifs = @()
    $cur = $null
    foreach ($line in $raw) {
        if ($line -match '^Name:\s*(.+)$') {
            if ($cur) { $ifs += [PSCustomObject]$cur }
            $cur = @{ Name = $Matches[1].Trim(); IPAddress = ""; Status = "" }
        } elseif ($cur -and $line -match '^IPAddress:\s*(.*)$') {
            $cur.IPAddress = $Matches[1].Trim()
        } elseif ($cur -and $line -match '^Status:\s*(.*)$') {
            $cur.Status = $Matches[1].Trim()
        }
    }
    if ($cur) { $ifs += [PSCustomObject]$cur }

    $defaultIp = $null
    try {
        $rt = Get-NetRoute -DestinationPrefix "0.0.0.0/0" -AddressFamily IPv4 -ErrorAction Stop |
            Sort-Object { $_.RouteMetric + $_.InterfaceMetric } |
            Select-Object -First 1
        if ($rt) {
            $addr = Get-NetIPAddress -InterfaceIndex $rt.InterfaceIndex -AddressFamily IPv4 -ErrorAction Stop |
                Where-Object { $_.IPAddress -notlike "169.254.*" -and $_.IPAddress -ne "127.0.0.1" } |
                Select-Object -First 1
            if ($addr) { $defaultIp = $addr.IPAddress }
        }
    } catch {}

    if ($defaultIp) {
        $matchByRoute = $ifs | Where-Object { $_.Status -eq "Up" -and $_.IPAddress -eq $defaultIp } | Select-Object -First 1
        if ($matchByRoute) {
            return $matchByRoute.Name
        }
    }

    $fallback = $ifs | Where-Object {
        $_.Status -eq "Up" -and
        -not [string]::IsNullOrWhiteSpace($_.IPAddress) -and
        $_.IPAddress -ne "0.0.0.0" -and
        $_.IPAddress -notlike "169.254.*" -and
        $_.Name -notmatch "Hyper-V|WSL|VirtualBox|VMware|Loopback|TAP|Tailscale|ZeroTier|vEthernet"
    } | Select-Object -First 1

    if ($fallback) {
        return $fallback.Name
    }
    return $null
}

$running = & $VBox list runningvms | Select-String "`"$VmName`""
if ($running) {
    Write-Host "Apagando instancia previa de $VmName..." -ForegroundColor Yellow
    Invoke-VBox controlvm $VmName poweroff | Out-Null
    Start-Sleep -Milliseconds 800
}

$exists = & $VBox list vms | Select-String "`"$VmName`""
if ($exists) {
    $vmState = (& $VBox showvminfo $VmName --machinereadable | Select-String '^VMState=' | Out-String)
    if ($vmState -match 'saved') {
        Write-Host "Descartando estado guardado previo de $VmName..." -ForegroundColor Yellow
        Invoke-VBox discardstate $VmName | Out-Null
    }
}

if (-not $NoBuild) {
    Write-Host "Compilando OrbytOS (x86_64-unknown-uefi)..." -ForegroundColor Cyan
    Push-Location $Root
    cargo build --release
    if ($LASTEXITCODE -ne 0) { Pop-Location; exit $LASTEXITCODE }
    python tools\make_disk_image.py
    if ($LASTEXITCODE -ne 0) { Pop-Location; exit $LASTEXITCODE }
    Pop-Location
}

$exists = & $VBox list vms | Select-String "`"$VmName`""
if (-not $exists) {
    Write-Host "Creando máquina virtual $VmName..." -ForegroundColor Cyan
    Invoke-VBox createvm --name $VmName --ostype Ubuntu_64 --register | Out-Null
    Invoke-VBox storagectl $VmName --name "SATA" --add sata --controller IntelAhci --portcount 1 | Out-Null
}

New-Item -ItemType Directory -Force (Split-Path $SerialLog) | Out-Null
if (Test-Path $SerialLog) { Remove-Item $SerialLog -Force }

$SelectedBridge = $null
if (-not $Nat) {
    $SelectedBridge = Resolve-VBoxBridgeAdapter -PreferredName $BridgeAdapter
}

$baseVmArgs = @(
    "modifyvm", $VmName,
    "--ostype", "Ubuntu_64",
    "--firmware", "efi",
    "--chipset", "piix3",
    "--pae", "off",
    "--x2apic", "on",
    # Like real PCs: an HPET in the ACPI tables (OrbytOS falls back to it if the PIT is dead).
    "--hpet", "on",
    "--paravirtprovider", "default",
    "--memory", "8192",
    "--cpus", "4",
    "--vram", "32",
    "--graphicscontroller", "vmsvga",
    "--mouse", "ps2",
    "--keyboard", "ps2",
    "--usbxhci", "on",
    # Intel HD Audio: OrbytOS drives it with its own HDA driver (speakers + microphone).
    "--audio-driver", "default",
    "--audio-controller", "hda",
    "--audio-enabled", "on",
    "--audio-out", "on",
    "--audio-in", "on",
    "--rtcuseutc", "off",
    "--uart1", "0x3F8", "4",
    "--uartmode1", "file", "$SerialLog"
)

if (-not $Nat -and $SelectedBridge) {
    Write-Host "Modo red: Bridged directo ($SelectedBridge) — OrbytOS obtendrá IP real por DHCP (sin puente)" -ForegroundColor Cyan
    $nicArgs = @(
        "--nic1", "bridged",
        "--bridgeadapter1", "$SelectedBridge",
        "--nictype1", "82540EM",
        "--nicpromisc1", "allow-all",
        "--cableconnected1", "on"
    )
} else {
    if (-not $Nat) {
        Write-Host "No se encontró adaptador Bridged activo; usando NAT como respaldo." -ForegroundColor Yellow
    } else {
        Write-Host "Modo red: NAT (solicitado con -Nat)" -ForegroundColor Cyan
    }
    $nicArgs = @(
        "--nic1", "nat",
        "--nictype1", "82540EM",
        "--cableconnected1", "on"
    )
}

Invoke-VBox ($baseVmArgs + $nicArgs) | Out-Null
Invoke-VBox setextradata $VmName "VBoxInternal2/EfiGraphicsResolution" "1280x800" | Out-Null
Invoke-VBox setextradata $VmName "VBoxInternal/Devices/e1000/0/Config/LinkUpDelay" "200" | Out-Null
Invoke-VBox storageattach $VmName --storagectl "SATA" --port 0 --device 0 --type hdd --medium "$VdiPath" | Out-Null

if ($Nvme) {
    $NvmePath = Join-Path $Root "build\nvme-test.vdi"
    if (-not (Test-Path $NvmePath)) {
        Write-Host "Creando disco NVMe de prueba (64 MB)..." -ForegroundColor Cyan
        Invoke-VBox createmedium disk --filename "$NvmePath" --size 64 --format VDI | Out-Null
    }
    $hasNvme = (& $VBox showvminfo $VmName --machinereadable | Select-String '^storagecontrollername\d+="NVMe"')
    if (-not $hasNvme) {
        Invoke-VBox storagectl $VmName --name "NVMe" --add pcie --controller NVMe --portcount 1 | Out-Null
    }
    Invoke-VBox storageattach $VmName --storagectl "NVMe" --port 0 --device 0 --type hdd --medium "$NvmePath" | Out-Null
    Write-Host "Disco NVMe de prueba conectado" -ForegroundColor Cyan
}

# Orbit no longer uses a host web bridge: it fetches and decodes pages and images itself.
# The media bridge (audio/microphone/video) is still launched in NAT mode until OrbytOS
# has its own drivers and codecs for those.
if ($Nat -or -not $SelectedBridge) {
    $mediaUp = $false
    try {
        $mResp = Invoke-WebRequest -Uri "http://127.0.0.1:18442/ping" -TimeoutSec 1 -UseBasicParsing -ErrorAction Stop
        if ($mResp.StatusCode -eq 200) { $mediaUp = $true }
    } catch {}
    if (-not $mediaUp) {
        $mediaScript = Join-Path $Root "tools\orbyt_media_bridge.py"
        if (Test-Path $mediaScript) {
            Write-Host "Iniciando OrbytOS Media Bridge (127.0.0.1:18442 -> 10.0.2.2:18442)..." -ForegroundColor Cyan
            Start-Process -FilePath "python" -ArgumentList "`"$mediaScript`"" -WorkingDirectory (Join-Path $Root "tools") -WindowStyle Hidden
            Start-Sleep -Milliseconds 600
        }
    }
}

$mode = if ($Headless) { "headless" } else { "gui" }
Write-Host "Iniciando $VmName en VirtualBox ($mode)..." -ForegroundColor Green
Invoke-VBox startvm $VmName --type $mode

# Webcam del host como dispositivo USB (UVC) en el controlador xHCI: OrbytOS la lee
# con su propio driver USB, igual que en un ordenador real.
if (-not $NoWebcam) {
    $cams = & $VBox list webcams 2>$null
    if ($LASTEXITCODE -eq 0 -and ($cams | Select-String '^\.1 ')) {
        Start-Sleep -Milliseconds 1500
        $prev = $ErrorActionPreference
        $ErrorActionPreference = "Continue"
        $out = & $VBox controlvm $VmName webcam attach .1 2>&1
        $rc = $LASTEXITCODE
        $ErrorActionPreference = $prev
        if ($rc -eq 0) {
            Write-Host "Webcam del host conectada a $VmName (USB)" -ForegroundColor Cyan
        } else {
            Write-Host "No se pudo conectar la webcam: $(($out | Out-String).Trim())" -ForegroundColor Yellow
        }
    }
}

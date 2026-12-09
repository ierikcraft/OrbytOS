# Arranca el puente multimedia local (camara y microfono reales) y abre la VM OrbytOS en VirtualBox.
$ErrorActionPreference = "Stop"

$RepoRoot = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
$BridgeScript = Join-Path $RepoRoot "tools\orbyt_media_bridge.py"
$VBox = "C:\Program Files\Oracle\VirtualBox\VBoxManage.exe"
$BridgePort = 18442

$bridgeUp = $false
try {
    $resp = Invoke-WebRequest -Uri "http://127.0.0.1:$BridgePort/ping" -TimeoutSec 1 -UseBasicParsing
    if ($resp.StatusCode -eq 200) { $bridgeUp = $true }
} catch {}

if (-not $bridgeUp) {
    Write-Host "[OrbytOS] Iniciando puente de camara y microfono en http://127.0.0.1:$BridgePort ..."
    $pyw = Get-Command pythonw -ErrorAction SilentlyContinue
    if ($pyw) {
        Start-Process -FilePath $pyw.Source -ArgumentList "`"$BridgeScript`"" | Out-Null
    } else {
        $pyExe = (Get-Command python).Source
        Start-Process -FilePath $pyExe -ArgumentList "`"$BridgeScript`"" -WindowStyle Minimized | Out-Null
    }
    Start-Sleep -Milliseconds 700
} else {
    Write-Host "[OrbytOS] El puente multimedia ya esta activo en http://127.0.0.1:$BridgePort."
}

if (Test-Path $VBox) {
    $vmState = (& $VBox showvminfo "OrbytOS" --machinereadable | Select-String '^VMState=' | ForEach-Object { $_ -replace '^VMState="?(.*?)"?$', '$1' })
    if ($vmState -ne "running") {
        Write-Host "[OrbytOS] Iniciando VirtualBox VM 'OrbytOS'..."
        & $VBox startvm "OrbytOS" --type gui
    } else {
        Write-Host "[OrbytOS] La VM 'OrbytOS' ya esta ejecutandose."
    }
} else {
    Write-Warning "No se encontro VBoxManage.exe en $VBox"
}

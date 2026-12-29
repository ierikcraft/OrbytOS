# tools/make_usb.ps1 - Graba OrbytOS en una memoria USB para arrancar un PC real.
#
#   powershell -ExecutionPolicy Bypass -File tools\make_usb.ps1              # OrbytOS en la memoria USB
#   powershell -ExecutionPolicy Bypass -File tools\make_usb.ps1 -Installer   # la que lo instala en el PC
#
# Hay que ejecutarlo como administrador. Solo ofrece discos conectados por USB, y BORRA el que
# se elija (pide confirmarlo escribiendo su número y la palabra BORRAR).
param(
    # La imagen que instala OrbytOS en el disco del PC, en vez de la que se queda en la memoria.
    [switch]$Installer,
    [string]$Image,
    # Para pruebas: graba en este archivo (ya creado, del tamaño de la imagen) en vez de en un disco.
    [string]$ToFile
)
$ErrorActionPreference = 'Stop'

Add-Type -TypeDefinition @"
using System; using System.IO;
public static class OrbytUsb {
    // Copia la imagen. Los bloques vacios se saltan, salvo donde los restos de un uso anterior podrian
    // confundir al sistema: los primeros 64 MiB (particiones y arranque), los 64 MiB del principio de
    // los datos guardados (en 513 MiB), los 16 MiB de cada lado de "alsoFrom" (final de los datos e
    // indice de las copias de seguridad) y los ultimos 16 MiB.
    // El primer bloque se graba el ultimo: hasta entonces Windows no ve particiones que abrir.
    public static long Copy(string image, Stream dst, long alsoFrom, bool verify) {
        const int N = 1 << 20;
        byte[] a = new byte[N], b = new byte[N], zero = new byte[N];
        long done = 0, moved = 0; byte[] first = null; int firstN = 0;
        using (var src = new FileStream(image, FileMode.Open, FileAccess.Read, FileShare.Read, N)) {
            long size = src.Length; int shown = -1;
            while (done < size) {
                int n = 0, r;
                while (n < N && (r = src.Read(a, n, N - n)) > 0) n += r;
                if (n == 0) throw new IOException("La imagen se corta en " + done);
                bool force = done < 64L * N || (done >= 513L * N && done < 577L * N) || done + 16L * N >= size
                    || (done + n > alsoFrom - 16L * N && done < alsoFrom + 16L * N);
                if (force || !Same(a, zero, n)) {
                    dst.Seek(done, SeekOrigin.Begin);
                    if (verify) {
                        int m = 0;
                        while (m < n && (r = dst.Read(b, m, n - m)) > 0) m += r;
                        if (m != n || !Same(a, b, n)) throw new IOException("Lo grabado no coincide en el byte " + done + ": la memoria puede estar defectuosa");
                    } else if (done == 0) { first = (byte[])a.Clone(); firstN = n; }
                    else dst.Write(a, 0, n);
                    moved += n;
                }
                done += n;
                int p = (int)(done * 100 / size);
                if (p / 5 != shown / 5 || shown < 0) { shown = p; Console.Write("\r  " + (verify ? "Comprobando " : "Grabando ") + p + " %   "); }
            }
        }
        if (first != null) { dst.Seek(0, SeekOrigin.Begin); dst.Write(first, 0, firstN); }
        dst.Flush(); Console.WriteLine();
        return moved;
    }
    static bool Same(byte[] x, byte[] y, int n) {
        for (int i = 0; i < n; i++) if (x[i] != y[i]) return false;
        return true;
    }
}
"@

if (-not $Image) {
    $name = if ($Installer) { 'OrbytOS-Instalador.img' } else { 'OrbytOS-USB.img' }
    $Image = Join-Path (Split-Path -Parent $PSScriptRoot) "build\$name"
}
if (-not (Test-Path -LiteralPath $Image)) {
    throw "No existe $Image. Créala con: python tools\make_usb_image.py$(if ($Installer) { ' --installer' })"
}
$Image = (Resolve-Path -LiteralPath $Image).Path
$size = (Get-Item -LiteralPath $Image).Length
# La partición de copias de seguridad: 1 GiB al final del disco.
$backup = $size - 34 * 512 - 1GB

function Write-Image([string]$path) {
    foreach ($verify in $false, $true) {
        $mode = if ($verify) { 'Read' } else { 'ReadWrite' }
        $fs = New-Object IO.FileStream($path, [IO.FileMode]::Open, [IO.FileAccess]$mode, [IO.FileShare]::ReadWrite, 1MB, [IO.FileOptions]::WriteThrough)
        try { $moved = [OrbytUsb]::Copy($Image, $fs, $backup, $verify) } finally { $fs.Dispose() }
    }
    Write-Host ("Grabados y comprobados {0:N0} MiB." -f ($moved / 1MB))
}

if ($ToFile) { Write-Image (Resolve-Path -LiteralPath $ToFile).Path; return }

$me = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
if (-not $me.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw 'Abre PowerShell como administrador y vuelve a ejecutarlo.'
}
$disks = @(Get-Disk | Where-Object { $_.BusType -eq 'USB' -and -not $_.IsBoot -and -not $_.IsSystem -and $_.Size -ge $size })
if (-not $disks) { throw ("No hay ninguna memoria USB de al menos {0:N0} GB conectada." -f ($size / 1e9)) }

Write-Host 'Discos USB:'
foreach ($d in $disks) {
    $vols = @($d | Get-Partition -ErrorAction SilentlyContinue | Get-Volume -ErrorAction SilentlyContinue |
        ForEach-Object { "$($_.DriveLetter): $($_.FileSystemLabel)".Trim() }) -join ', '
    Write-Host ("  [{0}] {1}  {2:N1} GB  {3}" -f $d.Number, $d.FriendlyName, ($d.Size / 1e9), $vols)
}
$n = Read-Host 'Número del disco donde grabar OrbytOS'
$disk = $disks | Where-Object { "$($_.Number)" -eq $n.Trim() }
if (-not $disk) { throw 'Ese número no está en la lista. No se ha tocado nada.' }
Write-Host "Se BORRARÁ TODO lo que hay en [$($disk.Number)] $($disk.FriendlyName)." -ForegroundColor Yellow
if ((Read-Host 'Escribe BORRAR para continuar').Trim() -cne 'BORRAR') { Write-Host 'Cancelado. No se ha tocado nada.'; return }

# Por si se ha cambiado una memoria por otra mientras tanto.
$now = Get-Disk -Number $disk.Number
if ($now.UniqueId -ne $disk.UniqueId -or $now.Size -ne $disk.Size -or $now.BusType -ne 'USB') { throw 'El disco ha cambiado. No se ha tocado nada.' }
if ($now.IsReadOnly) { throw 'La memoria está protegida contra escritura.' }
if ($now.PartitionStyle -ne 'RAW') { Clear-Disk -Number $disk.Number -RemoveData -RemoveOEM -Confirm:$false }
Write-Image "\\.\PhysicalDrive$($disk.Number)"
Update-Disk -Number $disk.Number -ErrorAction SilentlyContinue

Write-Host ''
Write-Host 'Lista. Si Windows pregunta si quieres formatearla, di que no.' -ForegroundColor Green
Write-Host 'En el PC: desactiva Secure Boot (los PC antiguos sin UEFI no lo tienen) y elige la memoria USB en el menú de arranque.'

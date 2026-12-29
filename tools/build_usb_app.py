#!/usr/bin/env python3
"""Builds "build/OrbytOS USB.exe": a Windows program that writes OrbytOS to a USB stick, with both
images inside (tools/usb-app/OrbytUSB.cs).

    python tools/make_usb_image.py
    python tools/make_usb_image.py --installer
    python tools/build_usb_app.py

It needs nothing else: the C# compiler comes with Windows. --test PATH builds the one for tests
instead: without asking for administrator, and driven by its arguments."""

import argparse
import gzip
import struct
import subprocess
import tempfile
from pathlib import Path

from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parent.parent
HERE = ROOT / "tools" / "usb-app"
CSC = Path(r"C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe")
M = 1 << 20


def forced(i: int, blocks: int, backup: int) -> bool:
    """Empty blocks that are written too: there, what an earlier use left could confuse the system.
    The same ones as in make_usb.ps1."""
    return i < 64 or 513 <= i < 577 or i + 16 >= blocks or backup - 16 <= i <= backup + 16


def pack(image: Path, out: Path) -> None:
    size = image.stat().st_size
    if size % M:
        raise SystemExit(f"{image}: su tamaño no es de MiB enteros")
    blocks, backup = size // M, (size - 34 * 512 - (1 << 30)) // M
    chosen = []
    with image.open("rb") as f:
        for i in range(blocks):
            b = f.read(M)
            if forced(i, blocks, backup) or b.count(0) != M:
                chosen.append((i, b))
    assert chosen[0][0] == 0
    with gzip.open(out, "wb", 9) as z:
        z.write(b"ORBUSB01" + struct.pack("<qi", size, len(chosen)))
        for i, b in chosen:
            z.write(struct.pack("<i", i) + b)
    print(f"{image.name}: {len(chosen)} de {blocks} MiB, {out.stat().st_size / 1e6:.1f} MB comprimida")


def logo(n: int) -> Image.Image:
    """The logo of the system, white on blue."""
    big = 512
    a = Image.frombytes("L", (144, 144), (ROOT / "crates/orbyt-gfx/assets/orbyt_logo_144.alpha").read_bytes())
    sky = Image.new("RGBA", (1, big))
    for y in range(big):
        t = y / big
        sky.putpixel((0, y), (int(90 - 60 * t), int(170 - 60 * t), int(255 - 20 * t), 255))
    sky = sky.resize((big, big))
    shape = Image.new("L", (big, big), 0)
    ImageDraw.Draw(shape).rounded_rectangle((16, 16, big - 17, big - 17), 112, fill=255)
    o = Image.new("RGBA", (big, big), (0, 0, 0, 0))
    o.paste(sky, (0, 0), shape)
    mark = a.resize((380, 380), Image.LANCZOS)
    o.paste((255, 255, 255, 255), ((big - 380) // 2, (big - 380) // 2), mark)
    return o.resize((n, n), Image.LANCZOS)


MANIFEST = """<?xml version="1.0" encoding="utf-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity version="1.0.0.0" name="OrbytOS.USB" type="win32"/>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3"><security><requestedPrivileges>
    <requestedExecutionLevel level="%s" uiAccess="false"/>
  </requestedPrivileges></security></trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1"><application>
    <supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/>
  </application></compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3"><windowsSettings>
    <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true</dpiAware>
  </windowsSettings></application>
  <dependency><dependentAssembly><assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls"
    version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/></dependentAssembly></dependency>
</assembly>
"""


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--test", type=Path, metavar="PATH", help="builds the one for tests, there")
    a = ap.parse_args()
    out = a.test or ROOT / "build" / "OrbytOS USB.exe"
    with tempfile.TemporaryDirectory() as t:
        t = Path(t)
        pack(ROOT / "build" / "OrbytOS-USB.img", t / "usb.gz")
        pack(ROOT / "build" / "OrbytOS-Instalador.img", t / "instalador.gz")
        logo(256).save(t / "logo.png")
        logo(256).save(t / "app.ico", sizes=[(s, s) for s in (16, 24, 32, 48, 64, 128, 256)])
        (t / "app.manifest").write_text(MANIFEST % ("asInvoker" if a.test else "requireAdministrator"), encoding="utf8")
        subprocess.run([
            str(CSC), "/nologo", "/codepage:65001", "/target:winexe", "/platform:anycpu", "/optimize+", "/warn:4",
            *(["/define:PRUEBA"] if a.test else []),
            f"/out:{t / 'app.exe'}", f"/win32icon:{t / 'app.ico'}", f"/win32manifest:{t / 'app.manifest'}",
            f"/resource:{t / 'usb.gz'},usb", f"/resource:{t / 'instalador.gz'},instalador", f"/resource:{t / 'logo.png'},logo",
            "/r:System.dll", "/r:System.Core.dll", "/r:System.Drawing.dll", "/r:System.Windows.Forms.dll", "/r:System.Management.dll",
            str(HERE / "OrbytUSB.cs"),
        ], check=True)
        out.write_bytes((t / "app.exe").read_bytes())
    print(f"{out}: {out.stat().st_size / 1e6:.1f} MB")


main()

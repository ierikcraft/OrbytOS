#!/usr/bin/env python3
"""Builds the two images to write to a USB stick:

    python tools/make_usb_image.py               # build/OrbytOS-USB.img: OrbytOS lives on the stick
    python tools/make_usb_image.py --installer   # build/OrbytOS-Instalador.img: installs it on the PC

OrbytOS-USB: starts and keeps everything on the stick; the PC's own disks are never touched. 7 GiB,
fits any "8 GB" stick; --gb 29 leaves more room for files on a 32 GB one.

OrbytOS-Instalador: starts an installer that ERASES the PC's disk the user chooses and puts
OrbytOS on it; the stick is not needed afterwards. Fits any stick from 1 GB.

Neither reads or touches the VirtualBox disk. Write them with tools/make_usb.ps1 (add -Installer
for the second), or with Rufus (DD mode) or balenaEtcher."""

import argparse

import make_disk_image as m

ap = argparse.ArgumentParser()
ap.add_argument("--installer", action="store_true", help="the image that installs OrbytOS on the PC")
ap.add_argument("--gb", type=int, default=7, help="size in GiB (from 4); not for the installer")
ap.add_argument("--out", help="where to write it")
ap.add_argument("--efi", type=m.Path, help="system to use (the last release build if not given)")
a = ap.parse_args()
if not 4 <= a.gb <= 1024:
    raise SystemExit("--gb: from 4 to 1024")
efi = a.efi or m.find_efi_binary()
sectors = m.DATA_PART_FIRST_LBA + (257 << 11) if a.installer else a.gb << 21
m.set_disk_sectors(sectors)
out = m.Path(a.out or m.BUILD_DIR / ("OrbytOS-Instalador.img" if a.installer else "OrbytOS-USB.img"))
m.build_gpt_disk(efi.read_bytes(), installer=a.installer, own_guids=True).write(out)
print(f"{out}: {sectors // 2048} MiB, con {efi}")

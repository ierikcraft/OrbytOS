#!/usr/bin/env python3
"""Build ESP directory, bootable 256 MiB GPT+FAT32 disk image, and VirtualBox VDI.

The user's saved state (data partition) is carried over from the previous VDI, so
rebuilding the OS no longer wipes files, settings or the setup."""

import os
import shutil
import struct
import subprocess
import time
import uuid
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BUILD_DIR = ROOT / "build"
ESP_BOOT_EFI = BUILD_DIR / "esp" / "EFI" / "BOOT" / "BOOTX64.EFI"
IMG_PATH = BUILD_DIR / "orbytos.img"
VDI_PATH = BUILD_DIR / "orbytos.vdi"
VBOXMANAGE = Path(r"C:\Program Files\Oracle\VirtualBox\VBoxManage.exe")

SECTOR_SIZE = 512
TOTAL_SECTORS = 524_288  # 256 MiB
PART_FIRST_LBA = 2048
ESP_LAST_LBA = 114_687
PART_SECTORS = ESP_LAST_LBA - PART_FIRST_LBA + 1  # 112640 (>= 65525 clusters -> valid FAT32)
DATA_PART_FIRST_LBA = 114_688
DATA_PART_LAST_LBA = TOTAL_SECTORS - 34  # 524254 (~200 MiB persistence partition)

RESERVED_SECTORS = 32
NUM_FATS = 2
FAT_SIZE_SECTORS = 1008
DATA_START_REL = RESERVED_SECTORS + NUM_FATS * FAT_SIZE_SECTORS  # 2048


def find_efi_binary() -> Path:
    candidates = [
        Path(os.environ.get("LOCALAPPDATA", "")) / "OrbytOS_target" / "x86_64-unknown-uefi" / "release" / "orbyt-boot.efi",
        ROOT / "target" / "x86_64-unknown-uefi" / "release" / "orbyt-boot.efi",
    ]
    for c in candidates:
        if c.exists():
            return c
    raise FileNotFoundError(f"Could not find orbyt-boot.efi in {candidates}. Run 'cargo build --release' first.")


def make_dir_entry(name83: bytes, attr: int, cluster: int, size: int) -> bytes:
    assert len(name83) == 11
    hi = (cluster >> 16) & 0xFFFF
    lo = cluster & 0xFFFF
    return struct.pack(
        "<11sBBBHHHHHHHI",
        name83,
        attr,
        0,          # NTRes
        0,          # CrtTimeTenth
        0x5280,     # CrtTime
        0x5B85,     # CrtDate
        0x5B85,     # LstAccDate
        hi,         # FstClusHI
        0x5280,     # WrtTime
        0x5B85,     # WrtDate
        lo,         # FstClusLO
        size,
    )


def build_fat32_partition(efi_bytes: bytes) -> bytearray:
    part = bytearray(PART_SECTORS * SECTOR_SIZE)
    file_clusters = max(1, (len(efi_bytes) + SECTOR_SIZE - 1) // SECTOR_SIZE)
    # Cluster allocation: 2 = /, 3 = /EFI, 4 = /EFI/BOOT, 5..5+file_clusters-1 = BOOTX64.EFI
    first_file_cluster = 5
    next_free_cluster = first_file_cluster + file_clusters
    data_clusters = PART_SECTORS - DATA_START_REL
    free_clusters = data_clusters - (next_free_cluster - 2)

    # 1. Boot sector (rel LBA 0) & backup (rel LBA 6)
    boot = bytearray(512)
    boot[0:3] = b"\xEB\x58\x90"
    boot[3:11] = b"ORBYTOS "
    struct.pack_into(
        "<HBHBHHBHHHII",
        boot,
        11,
        SECTOR_SIZE,       # BytsPerSec
        1,                 # SecPerClus
        RESERVED_SECTORS,  # RsvdSecCnt
        NUM_FATS,          # NumFATs
        0,                 # RootEntCnt
        0,                 # TotSec16
        0xF8,              # Media
        0,                 # FATSz16
        63,                # SecPerTrk
        255,               # NumHeads
        PART_FIRST_LBA,    # HiddSec
        PART_SECTORS,      # TotSec32
    )
    struct.pack_into(
        "<IHHIHH12sBBBI11s8s",
        boot,
        36,
        FAT_SIZE_SECTORS,  # FATSz32
        0,                 # ExtFlags
        0,                 # FSVer
        2,                 # RootClus
        1,                 # FSInfo
        6,                 # BkBootSec
        b"\x00" * 12,
        0x80,              # DrvNum
        0,                 # Reserved1
        0x29,              # BootSig
        0x4F524259,        # VolID ("ORBY")
        b"ORBYTOS    ",
        b"FAT32   ",
    )
    boot[510:512] = b"\x55\xAA"
    part[0:512] = boot
    part[6 * 512 : 7 * 512] = boot

    # 2. FSInfo (rel LBA 1) & backup (rel LBA 7)
    fsinfo = bytearray(512)
    struct.pack_into("<I", fsinfo, 0, 0x41615252)
    struct.pack_into("<III", fsinfo, 484, 0x61417272, free_clusters, next_free_cluster)
    struct.pack_into("<I", fsinfo, 508, 0xAA550000)
    part[512:1024] = fsinfo
    part[7 * 512 : 8 * 512] = fsinfo

    # 3. FAT tables
    fat = bytearray(FAT_SIZE_SECTORS * SECTOR_SIZE)
    struct.pack_into("<IIIII", fat, 0, 0x0FFFFFF8, 0x0FFFFFFF, 0x0FFFFFFF, 0x0FFFFFFF, 0x0FFFFFFF)
    for i in range(file_clusters):
        c = first_file_cluster + i
        val = 0x0FFFFFFF if i + 1 == file_clusters else (c + 1)
        struct.pack_into("<I", fat, c * 4, val)

    fat1_off = RESERVED_SECTORS * SECTOR_SIZE
    fat2_off = (RESERVED_SECTORS + FAT_SIZE_SECTORS) * SECTOR_SIZE
    part[fat1_off : fat1_off + len(fat)] = fat
    part[fat2_off : fat2_off + len(fat)] = fat

    def write_cluster(cluster: int, data: bytes) -> None:
        rel_lba = DATA_START_REL + (cluster - 2)
        off = rel_lba * SECTOR_SIZE
        part[off : off + len(data)] = data

    # Cluster 2: Root directory -> EFI
    write_cluster(2, make_dir_entry(b"EFI        ", 0x10, 3, 0))

    # Cluster 3: /EFI -> ., .., BOOT
    efi_dir = (
        make_dir_entry(b".          ", 0x10, 3, 0)
        + make_dir_entry(b"..         ", 0x10, 0, 0)
        + make_dir_entry(b"BOOT       ", 0x10, 4, 0)
    )
    write_cluster(3, efi_dir)

    # Cluster 4: /EFI/BOOT -> ., .., BOOTX64.EFI
    boot_dir = (
        make_dir_entry(b".          ", 0x10, 4, 0)
        + make_dir_entry(b"..         ", 0x10, 3, 0)
        + make_dir_entry(b"BOOTX64 EFI", 0x20, first_file_cluster, len(efi_bytes))
    )
    write_cluster(4, boot_dir)

    # Clusters 5..: BOOTX64.EFI payload
    file_off = (DATA_START_REL + (first_file_cluster - 2)) * SECTOR_SIZE
    part[file_off : file_off + len(efi_bytes)] = efi_bytes

    return part


def build_gpt_disk(efi_bytes: bytes) -> bytearray:
    disk = bytearray(TOTAL_SECTORS * SECTOR_SIZE)

    # LBA 0: Protective MBR
    mbr = bytearray(512)
    mbr[446 : 446 + 16] = struct.pack(
        "<B3sB3sII",
        0x00,
        b"\x00\x02\x00",
        0xEE,
        b"\xFF\xFF\xFF",
        1,
        TOTAL_SECTORS - 1,
    )
    mbr[510:512] = b"\x55\xAA"
    disk[0:512] = mbr

    # GPT Partition Entries (128 * 128 = 16384 bytes)
    entries = bytearray(128 * 128)
    esp_type_guid = uuid.UUID("C12A7328-F81F-11D2-BA4B-00A0C93EC93B").bytes_le
    part_guid = uuid.UUID("7A91E4D2-3C10-4D62-9A55-20260A1B0C0D").bytes_le
    data_type_guid = uuid.UUID("EBD0A0A2-B9E5-4433-87C0-68B6B72699C7").bytes_le
    data_part_guid = uuid.UUID("7A91E4D2-3C10-4D62-9A55-20260A1B0C0E").bytes_le
    disk_guid = uuid.UUID("3F2504E0-4F89-41D3-9A0C-0305E82C3301").bytes_le
    name_utf16 = "ORBYTOS ESP".encode("utf-16le").ljust(72, b"\x00")
    data_name_utf16 = "ORBYTOS DATA".encode("utf-16le").ljust(72, b"\x00")

    struct.pack_into(
        "<16s16sQQQ72s",
        entries,
        0,
        esp_type_guid,
        part_guid,
        PART_FIRST_LBA,
        ESP_LAST_LBA,
        0,
        name_utf16,
    )
    struct.pack_into(
        "<16s16sQQQ72s",
        entries,
        128,
        data_type_guid,
        data_part_guid,
        DATA_PART_FIRST_LBA,
        DATA_PART_LAST_LBA,
        0,
        data_name_utf16,
    )
    entries_crc = zlib.crc32(entries) & 0xFFFFFFFF

    def make_gpt_header(my_lba: int, alt_lba: int, entry_lba: int) -> bytes:
        hdr = bytearray(512)
        struct.pack_into(
            "<8sIIIIQQQQ16sQIII",
            hdr,
            0,
            b"EFI PART",
            0x00010000,
            92,
            0,
            0,
            my_lba,
            alt_lba,
            34,
            DATA_PART_LAST_LBA,
            disk_guid,
            entry_lba,
            128,
            128,
            entries_crc,
        )
        hdr_crc = zlib.crc32(hdr[:92]) & 0xFFFFFFFF
        struct.pack_into("<I", hdr, 16, hdr_crc)
        return bytes(hdr)

    # Primary GPT Header (LBA 1) & Entries (LBA 2..33)
    disk[512:1024] = make_gpt_header(1, TOTAL_SECTORS - 1, 2)
    disk[1024 : 1024 + len(entries)] = entries

    # Partition data (LBA 2048..)
    fat32_part = build_fat32_partition(efi_bytes)
    part_off = PART_FIRST_LBA * SECTOR_SIZE
    disk[part_off : part_off + len(fat32_part)] = fat32_part

    # Backup GPT Entries & Header
    backup_entries_lba = TOTAL_SECTORS - 33
    backup_off = backup_entries_lba * SECTOR_SIZE
    disk[backup_off : backup_off + len(entries)] = entries
    disk[(TOTAL_SECTORS - 1) * SECTOR_SIZE : TOTAL_SECTORS * SECTOR_SIZE] = make_gpt_header(
        TOTAL_SECTORS - 1, 1, backup_entries_lba
    )

    return disk


def read_saved_state() -> bytes:
    """Returns the ORBYTDB1 header+payload stored in the current VDI (b"" if none)."""
    if not (VBOXMANAGE.exists() and VDI_PATH.exists()):
        return b""
    # The VDI is locked while the VM runs: power it off first so it can be cloned.
    running = subprocess.run([str(VBOXMANAGE), "list", "runningvms"], capture_output=True, text=True)
    if '"OrbytOS"' in running.stdout:
        print("Powering off running OrbytOS VM to read its saved state...")
        subprocess.run([str(VBOXMANAGE), "controlvm", "OrbytOS", "poweroff"], capture_output=True, text=True)
        for _ in range(40):
            time.sleep(0.25)
            st = subprocess.run([str(VBOXMANAGE), "showvminfo", "OrbytOS", "--machinereadable"], capture_output=True, text=True)
            if 'VMState="running"' not in st.stdout and 'VMState="stopping"' not in st.stdout:
                break
        time.sleep(0.8)
    raw = BUILD_DIR / "_old_disk.raw"
    try:
        if raw.exists():
            raw.unlink()
        res = subprocess.run(
            [str(VBOXMANAGE), "clonemedium", "disk", str(VDI_PATH), str(raw), "--format", "RAW"],
            capture_output=True, text=True,
        )
        if res.returncode != 0 or not raw.exists():
            print("Could not read previous VDI; state will not be carried over.")
            return b""
        with open(raw, "rb") as fh:
            fh.seek(DATA_PART_FIRST_LBA * SECTOR_SIZE)
            hdr = fh.read(24)
            if len(hdr) < 24 or hdr[0:8] != b"ORBYTDB1":
                return b""
            plen = struct.unpack_from("<I", hdr, 16)[0]
            fh.seek(DATA_PART_FIRST_LBA * SECTOR_SIZE)
            blob = fh.read(24 + plen)
            if len(blob) != 24 + plen or zlib.crc32(blob[24:]) & 0xFFFFFFFF != struct.unpack_from("<I", hdr, 20)[0]:
                print("Previous saved state is corrupt; not carried over.")
                return b""
            return blob
    finally:
        # VBoxManage registers the clone; unregister it and delete the temp file.
        subprocess.run([str(VBOXMANAGE), "closemedium", "disk", str(raw)], capture_output=True, text=True)
        try:
            raw.unlink()
        except OSError:
            pass


def convert_to_vdi() -> None:
    if not VBOXMANAGE.exists():
        print("VBoxManage not found; skipping VDI conversion.")
        return

    running = subprocess.run([str(VBOXMANAGE), "list", "runningvms"], capture_output=True, text=True)
    if '"OrbytOS"' in running.stdout:
        print("Powering off running OrbytOS VM before updating VDI...")
        subprocess.run([str(VBOXMANAGE), "controlvm", "OrbytOS", "poweroff"], capture_output=True, text=True)
        time.sleep(0.8)

    info = subprocess.run([str(VBOXMANAGE), "showvminfo", "OrbytOS", "--machinereadable"], capture_output=True, text=True)
    if 'VMState="saved"' in info.stdout:
        print("Discarding saved VM state before updating VDI...")
        subprocess.run([str(VBOXMANAGE), "discardstate", "OrbytOS"], capture_output=True, text=True)

    # Ensure OrbytOS VM (if present) isn't holding a lock/registration on old VDI
    subprocess.run(
        [str(VBOXMANAGE), "storageattach", "OrbytOS", "--storagectl", "SATA", "--port", "0", "--device", "0", "--medium", "none"],
        capture_output=True,
        text=True,
    )
    subprocess.run(
        [str(VBOXMANAGE), "closemedium", "disk", str(VDI_PATH), "--delete"],
        capture_output=True,
        text=True,
    )
    if VDI_PATH.exists():
        for _ in range(10):
            try:
                VDI_PATH.unlink()
                break
            except PermissionError:
                time.sleep(0.25)

    res = subprocess.run(
        [str(VBOXMANAGE), "convertfromraw", str(IMG_PATH), str(VDI_PATH), "--format", "VDI"],
        capture_output=True,
        text=True,
    )
    if res.returncode != 0:
        raise RuntimeError(f"VBoxManage convertfromraw failed:\n{res.stderr}\n{res.stdout}")
    print(f"Wrote VirtualBox VDI: {VDI_PATH} ({VDI_PATH.stat().st_size} bytes)")

    if info.returncode == 0:
        attach = subprocess.run(
            [str(VBOXMANAGE), "storageattach", "OrbytOS", "--storagectl", "SATA", "--port", "0", "--device", "0", "--type", "hdd", "--medium", str(VDI_PATH)],
            capture_output=True,
            text=True,
        )
        if attach.returncode != 0:
            raise RuntimeError(f"VBoxManage storageattach failed:\n{attach.stderr}\n{attach.stdout}")
        print("Attached VDI to VirtualBox VM 'OrbytOS' (SATA-0-0).")


def main() -> None:
    efi_src = find_efi_binary()
    efi_bytes = efi_src.read_bytes()

    ESP_BOOT_EFI.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(efi_src, ESP_BOOT_EFI)
    print(f"Staged UEFI binary: {ESP_BOOT_EFI} ({len(efi_bytes)} bytes)")

    disk = build_gpt_disk(efi_bytes)
    saved = read_saved_state()
    max_bytes = (DATA_PART_LAST_LBA - DATA_PART_FIRST_LBA + 1) * SECTOR_SIZE
    if saved and len(saved) <= max_bytes:
        off = DATA_PART_FIRST_LBA * SECTOR_SIZE
        disk[off : off + len(saved)] = saved
        print(f"Carried over saved OrbytOS state ({len(saved)} bytes): files, settings and setup are kept.")
    IMG_PATH.write_bytes(disk)
    print(f"Wrote GPT+FAT32 disk image: {IMG_PATH} ({len(disk)} bytes)")

    convert_to_vdi()


if __name__ == "__main__":
    main()

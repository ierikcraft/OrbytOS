#!/usr/bin/env python3
"""Build ESP directory, bootable 15 GiB GPT+FAT32 disk image, and VirtualBox VDI.

The user's saved state (data partition) is carried over from the previous VDI, so
rebuilding the OS no longer wipes files, settings or the setup.

The image is written as a sparse file and the old VDI is read directly (only the sectors
that hold the saved state), so a 15 GiB disk costs neither 4 GiB of RAM nor of temp files.

--disk-gb N makes a bigger disk (48 is enough for the Kryon AI model); later runs keep the
size. A disk never shrinks."""

import hashlib
import os
import shutil
import struct
import subprocess
import sys
import time
import uuid
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BUILD_DIR = ROOT / "build"
ESP_BOOT_EFI = BUILD_DIR / "esp" / "EFI" / "BOOT" / "BOOTX64.EFI"
IMG_PATH = BUILD_DIR / "orbytos.img"
VDI_PATH = BUILD_DIR / "orbytos.vdi"
BIOS_LOADER = ROOT / "tools" / "bios" / "bios.bin"
FIRMWARE = ROOT / "firmware"
IA32_LOADER = ROOT / "tools" / "bios" / "bootia32.efi"
VBOXMANAGE = Path(r"C:\Program Files\Oracle\VirtualBox\VBoxManage.exe")

SECTOR_SIZE = 512
TOTAL_SECTORS = 31_457_280  # 15 GiB
PART_FIRST_LBA = 2048
# 512 MiB: room for two systems (updates keep the previous one) and the firmware. The kernel reads
# where the partitions are; disks made before December 2026 have a 55 MiB one.
PART_SECTORS = 1_048_576
ESP_LAST_LBA = PART_FIRST_LBA + PART_SECTORS - 1
DATA_PART_FIRST_LBA = ESP_LAST_LBA + 1
LAST_USABLE_LBA = TOTAL_SECTORS - 34
# OrbytBackup: a partition of its own at the end of the disk (1 GiB). Formatting OrbytOS
# never touches it and rebuilding the image carries it over, so backups outlive the system.
BACKUP_PART_SECTORS = 2_097_152
BACKUP_PART_LAST_LBA = LAST_USABLE_LBA
BACKUP_PART_FIRST_LBA = BACKUP_PART_LAST_LBA - BACKUP_PART_SECTORS + 1
BACKUP_DIR_SECTORS = 16
DATA_PART_LAST_LBA = BACKUP_PART_FIRST_LBA - 1  # ~13.9 GiB persistence partition
# Original 256 MiB layout: records without a slot size use its slots.
LEGACY_DATA_SECTORS = 409_567
RECORD_SECTORS = 2
LEGACY_SLOT_SECTORS = (LEGACY_DATA_SECTORS - RECORD_SECTORS) // 2


def set_disk_sectors(total: int) -> None:
    """Lays the partitions out for a disk of `total` sectors: the data partition takes the room."""
    global TOTAL_SECTORS, LAST_USABLE_LBA, BACKUP_PART_LAST_LBA, BACKUP_PART_FIRST_LBA, DATA_PART_LAST_LBA
    TOTAL_SECTORS = total
    LAST_USABLE_LBA = total - 34
    BACKUP_PART_LAST_LBA = LAST_USABLE_LBA
    BACKUP_PART_FIRST_LBA = BACKUP_PART_LAST_LBA - BACKUP_PART_SECTORS + 1
    DATA_PART_LAST_LBA = BACKUP_PART_FIRST_LBA - 1


def choose_disk_size() -> None:
    """The size asked for with --disk-gb, or the current disk's if it is bigger."""
    want = TOTAL_SECTORS
    if "--disk-gb" in sys.argv:
        gb = int(sys.argv[sys.argv.index("--disk-gb") + 1])
        if not 15 <= gb <= 1024:
            raise SystemExit("--disk-gb: from 15 to 1024")
        want = max(want, gb << 21)
    if VDI_PATH.exists():
        rd = VdiReader(VDI_PATH)  # if it cannot be read, better to stop than to shrink it
        want = max(want, rd.size // SECTOR_SIZE)
        rd.close()
    set_disk_sectors(want)


class SparseDisk:
    """A disk image held as the few regions that are not zero."""

    def __init__(self, size: int) -> None:
        self.size = size
        self.chunks: list[tuple[int, bytes]] = []
        # Big regions read while the image is written: (offset, length, read(off, n)).
        self.copies: list[tuple[int, int, object]] = []

    def __len__(self) -> int:
        return self.size

    def put(self, off: int, data: bytes) -> None:
        if off < 0 or off + len(data) > self.size:
            raise ValueError("write outside the disk")
        self.chunks.append((off, bytes(data)))

    def write(self, path: Path) -> None:
        if path.exists():
            path.unlink()
        path.write_bytes(b"")
        if os.name == "nt":
            # Unwritten ranges take no space on NTFS.
            subprocess.run(["fsutil", "sparse", "setflag", str(path)], capture_output=True, text=True)
        with open(path, "r+b") as fh:
            # Not truncate(): on Windows it writes every zero.
            fh.seek(self.size - 1)
            fh.write(b"\0")
            for off, data in self.chunks:
                fh.seek(off)
                fh.write(data)
            for off, n, read in self.copies:
                fh.seek(off)
                for at in range(0, n, 8 << 20):
                    fh.write(read(at, min(8 << 20, n - at)))

CLUSTER_SECTORS = 8
CLUSTER = CLUSTER_SECTORS * SECTOR_SIZE
RESERVED_SECTORS = 32
NUM_FATS = 2
FAT_SIZE_SECTORS = 1024
DATA_START_REL = RESERVED_SECTORS + NUM_FATS * FAT_SIZE_SECTORS
DATA_CLUSTERS = (PART_SECTORS - DATA_START_REL) // CLUSTER_SECTORS  # >= 65525 -> valid FAT32
BOOTLOG_BYTES = 128 << 10
BOOTLOG_MAGIC = "ORBYTOS-BOOTLOG v1"
# An empty file that makes the system start as the installer (crates/orbyt-kernel/src/install.rs).
INSTALLER_MARK = b"INSTALARORB"
# Starts that did not finish (crates/orbyt-kernel/src/guard.rs): none yet.
STARTS = (b"ORBYTARR" + bytes([0, 0xFF])).ljust(512, b"\0")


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


def firmware_pack() -> bytes:
    files = sorted(p for p in FIRMWARE.rglob("*") if p.is_file())
    at, index, body = 12 + 84 * len(files), b"", b""
    for p in files:
        data = p.read_bytes()
        c = zlib.compressobj(9, zlib.DEFLATED, -15)
        packed = c.compress(data) + c.flush()
        assert len(p.name) < 40
        index += struct.pack("<40sIII", p.name.encode(), at + len(body), len(packed), len(data)) + hashlib.sha256(data).digest()
        body += packed
    return b"ORBYTFW1" + struct.pack("<I", len(files)) + index + body


def build_fat32_partition(efi_bytes: bytes, installer: bool = False) -> bytes:
    """The boot partition, up to its last cluster in use (the rest is zeros)."""
    # Clusters: 2 = /, 3 = /EFI, 4 = /EFI/BOOT, and then each file in one piece.
    # BOOTLOG.TXT: OrbytOS writes its boot log and hardware diagnostics into these sectors (never
    # anywhere else), so the log of a real PC can be read from Windows by plugging the stick back in.
    log = (BOOTLOG_MAGIC + "\r\nOrbytOS aun no ha escrito aqui su registro de arranque.\r\n").encode("ascii")
    files = {
        b"BOOTX64 EFI": efi_bytes,
        # Starts BOOTX64.EFI on PCs whose UEFI is a 32-bit one.
        b"BOOTIA32EFI": IA32_LOADER.read_bytes(),
        b"BOOTLOG TXT": log.ljust(BOOTLOG_BYTES, b" "),
        b"ARRANQUESTA": STARTS,
        # What Wi-Fi and Bluetooth chips need to start (crates/orbyt-kernel/src/firmware.rs).
        b"FIRMWAREPAK": firmware_pack(),
    }
    fat = bytearray(FAT_SIZE_SECTORS * SECTOR_SIZE)
    struct.pack_into("<IIIII", fat, 0, 0x0FFFFFF8, 0x0FFFFFFF, 0x0FFFFFFF, 0x0FFFFFFF, 0x0FFFFFFF)
    first, next_free_cluster = {}, 5
    for name, data in files.items():
        first[name] = next_free_cluster
        n = -(-len(data) // CLUSTER)
        for c in range(next_free_cluster, next_free_cluster + n):
            struct.pack_into("<I", fat, c * 4, c + 1 if c + 1 < next_free_cluster + n else 0x0FFFFFFF)
        next_free_cluster += n
    free_clusters = DATA_CLUSTERS - (next_free_cluster - 2)
    # An update needs room for one more system.
    if free_clusters * CLUSTER < 2 * len(efi_bytes):
        raise SystemExit("The boot partition is too small for the system, its firmware and an update")
    part = bytearray((DATA_START_REL + (next_free_cluster - 2) * CLUSTER_SECTORS) * SECTOR_SIZE)

    # 1. Boot sector (rel LBA 0) & backup (rel LBA 6)
    boot = bytearray(512)
    boot[0:3] = b"\xEB\x58\x90"
    boot[3:11] = b"ORBYTOS "
    struct.pack_into(
        "<HBHBHHBHHHII",
        boot,
        11,
        SECTOR_SIZE,       # BytsPerSec
        CLUSTER_SECTORS,   # SecPerClus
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
    fat1_off = RESERVED_SECTORS * SECTOR_SIZE
    fat2_off = (RESERVED_SECTORS + FAT_SIZE_SECTORS) * SECTOR_SIZE
    part[fat1_off : fat1_off + len(fat)] = fat
    part[fat2_off : fat2_off + len(fat)] = fat

    def write_cluster(cluster: int, data: bytes) -> None:
        rel_lba = DATA_START_REL + (cluster - 2) * CLUSTER_SECTORS
        off = rel_lba * SECTOR_SIZE
        part[off : off + len(data)] = data

    def entry(name: bytes) -> bytes:
        return make_dir_entry(name, 0x20, first[name], len(files[name]))

    def dots(own: int, parent: int) -> bytes:
        return make_dir_entry(b".          ", 0x10, own, 0) + make_dir_entry(b"..         ", 0x10, parent, 0)

    mark = make_dir_entry(INSTALLER_MARK, 0x20, 0, 0) if installer else b""
    write_cluster(2, make_dir_entry(b"EFI        ", 0x10, 3, 0) + entry(b"BOOTLOG TXT") + entry(b"FIRMWAREPAK") + entry(b"ARRANQUESTA") + mark)
    write_cluster(3, dots(3, 0) + make_dir_entry(b"BOOT       ", 0x10, 4, 0))
    write_cluster(4, dots(4, 3) + entry(b"BOOTX64 EFI") + entry(b"BOOTIA32EFI"))
    for name, data in files.items():
        write_cluster(first[name], data)
    return bytes(part)


def build_gpt_disk(efi_bytes: bytes, installer: bool = False, own_guids: bool = False) -> SparseDisk:
    """A whole OrbytOS disk. `installer`: the stick that installs it on a PC (without backups).
    `own_guids`: tells this image's boot partition apart from any other's (see persist.rs)."""
    disk = SparseDisk(TOTAL_SECTORS * SECTOR_SIZE)

    # LBA 0: Protective MBR
    mbr = bytearray(512)
    # Start-up code for PCs without UEFI (tools/bios), with its loader after the partition
    # table. Some BIOSes only start disks with an "active" partition, and some UEFI ones turn
    # down the whole disk if the mark is on the GPT entry: an empty entry carries it.
    bios = BIOS_LOADER.read_bytes()
    mbr[:440] = bios[:440]
    assert len(bios) - 440 <= (PART_FIRST_LBA - 34) * SECTOR_SIZE
    disk.put(34 * SECTOR_SIZE, bios[440:])
    mbr[446 : 446 + 16] = struct.pack(
        "<B3sB3sII",
        0,
        b"\x00\x02\x00",
        0xEE,
        b"\xFF\xFF\xFF",
        1,
        TOTAL_SECTORS - 1,
    )
    mbr[462 : 462 + 16] = struct.pack("<B3sB3sII", 0x80, b"\x00\x01\x00", 0, b"\x00\x01\x00", 0, 1)
    mbr[510:512] = b"\x55\xAA"
    disk.put(0, mbr)

    # GPT Partition Entries (128 * 128 = 16384 bytes)
    entries = bytearray(128 * 128)
    esp_type_guid = uuid.UUID("C12A7328-F81F-11D2-BA4B-00A0C93EC93B").bytes_le
    part_guid = (uuid.uuid4() if own_guids else uuid.UUID("7A91E4D2-3C10-4D62-9A55-20260A1B0C0D")).bytes_le
    data_type_guid = uuid.UUID("EBD0A0A2-B9E5-4433-87C0-68B6B72699C7").bytes_le
    data_part_guid = uuid.UUID("7A91E4D2-3C10-4D62-9A55-20260A1B0C0E").bytes_le
    backup_part_guid = uuid.UUID(BACKUP_PART_GUID).bytes_le
    disk_guid = (uuid.uuid4() if own_guids else uuid.UUID("3F2504E0-4F89-41D3-9A0C-0305E82C3301")).bytes_le
    name_utf16 = "ORBYTOS ESP".encode("utf-16le").ljust(72, b"\x00")
    data_name_utf16 = "ORBYTOS DATA".encode("utf-16le").ljust(72, b"\x00")
    backup_name_utf16 = "ORBYTOS BACKUP".encode("utf-16le").ljust(72, b"\x00")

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
        LAST_USABLE_LBA if installer else DATA_PART_LAST_LBA,
        0,
        data_name_utf16,
    )
    if not installer:
        struct.pack_into(
            "<16s16sQQQ72s",
            entries,
            256,
            data_type_guid,
            backup_part_guid,
            BACKUP_PART_FIRST_LBA,
            BACKUP_PART_LAST_LBA,
            0,
            backup_name_utf16,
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
            LAST_USABLE_LBA,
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
    disk.put(512, make_gpt_header(1, TOTAL_SECTORS - 1, 2))
    disk.put(1024, entries)

    # Partition data (LBA 2048..)
    fat32_part = build_fat32_partition(efi_bytes, installer)
    part_off = PART_FIRST_LBA * SECTOR_SIZE
    disk.put(part_off, fat32_part)

    # Backup GPT Entries & Header
    backup_entries_lba = TOTAL_SECTORS - 33
    backup_off = backup_entries_lba * SECTOR_SIZE
    disk.put(backup_off, entries)
    disk.put((TOTAL_SECTORS - 1) * SECTOR_SIZE, make_gpt_header(TOTAL_SECTORS - 1, 1, backup_entries_lba))

    return disk


class VdiReader:
    """Reads sectors of a dynamic or fixed VirtualBox VDI without converting it."""

    def __init__(self, path: Path) -> None:
        self.fh = open(path, "rb")
        h = self.fh.read(0x200)
        sig, ver = struct.unpack_from("<II", h, 0x40)
        if sig != 0xBEDA107F or ver >> 16 != 1:
            raise ValueError("not a VDI 1.x")
        self.off_blocks, self.off_data = struct.unpack_from("<II", h, 0x154)
        self.size = struct.unpack_from("<Q", h, 0x170)[0]
        self.block, self.extra, nblocks = struct.unpack_from("<III", h, 0x178)
        self.fh.seek(self.off_blocks)
        self.map = struct.unpack(f"<{nblocks}I", self.fh.read(4 * nblocks))

    def read(self, off: int, n: int) -> bytes:
        out = bytearray()
        while n > 0:
            b, within = divmod(off, self.block)
            take = min(n, self.block - within)
            idx = self.map[b] if b < len(self.map) else 0xFFFFFFFF
            if idx >= 0xFFFFFFFE:
                out += bytes(take)
            else:
                self.fh.seek(self.off_data + idx * (self.block + self.extra) + self.extra + within)
                out += self.fh.read(take).ljust(take, b"\0")
            off += take
            n -= take
        return bytes(out)

    def close(self) -> None:
        self.fh.close()


def saved_regions(read) -> list[tuple[int, bytes]]:
    """The parts of the old data partition that hold saved state, as (byte offset in the
    partition, data): both commit records and each record's slot, or the old ORBYTDB1 blob.
    `read(off, n)` reads bytes of the old partition."""
    recs = read(0, 2 * SECTOR_SIZE)
    if recs[0:8] == b"ORBYTJ02" or recs[SECTOR_SIZE:SECTOR_SIZE + 8] == b"ORBYTJ02":
        out = [(0, recs)]
        for i in range(2):
            r = recs[i * SECTOR_SIZE:(i + 1) * SECTOR_SIZE]
            if r[0:8] != b"ORBYTJ02":
                continue
            slot, length = r[20], struct.unpack_from("<I", r, 24)[0]
            geom = struct.unpack_from("<I", r, 32)[0] if r[23] == 1 else LEGACY_SLOT_SECTORS
            if slot > 1 or length == 0 or geom == 0:
                continue
            start = (RECORD_SECTORS + slot * geom) * SECTOR_SIZE
            if struct.unpack_from("<I", r, 8)[0] in (4, 5):
                # Only what changed: its full copy is described in the last two sectors of the slot.
                at = struct.unpack_from("<I", r, 36)[0] * SECTOR_SIZE
                tail = (min(geom, 0xF0000000 // SECTOR_SIZE) - 2) * SECTOR_SIZE
                if start + tail + 2 * SECTOR_SIZE > (DATA_PART_LAST_LBA - DATA_PART_FIRST_LBA + 1) * SECTOR_SIZE:
                    raise SystemExit("A saved copy does not fit the new partition: use a bigger --disk-gb.")
                kept = read(start + tail, 2 * SECTOR_SIZE)
                out.append((start + tail, kept))
                out.append((start + at, read(start + at, -(-length // SECTOR_SIZE) * SECTOR_SIZE)))
                length = max(struct.unpack_from("<I", kept, o + 24)[0] if kept[o:o + 8] == b"ORBYTJ02" else 0 for o in (0, SECTOR_SIZE))
            n = -(-length // SECTOR_SIZE) * SECTOR_SIZE
            if start + n > (DATA_PART_LAST_LBA - DATA_PART_FIRST_LBA + 1) * SECTOR_SIZE:
                raise SystemExit("A saved copy does not fit the new partition: use a bigger --disk-gb.")
            out.append((start, read(start, n)))
        return out
    hdr = read(0, 24)
    if len(hdr) < 24 or hdr[0:8] != b"ORBYTDB1":
        return []
    plen = struct.unpack_from("<I", hdr, 16)[0]
    blob = read(0, 24 + plen)
    if len(blob) != 24 + plen or zlib.crc32(blob[24:]) & 0xFFFFFFFF != struct.unpack_from("<I", hdr, 20)[0]:
        print("Previous saved state is corrupt; not carried over.")
        return []
    return [(0, blob)]


DATA_PART_GUID = "7A91E4D2-3C10-4D62-9A55-20260A1B0C0E"
BACKUP_PART_GUID = "7A91E4D2-3C10-4D62-9A55-20260A1B0C0F"


def find_partition(read_disk, guid: str) -> tuple[int, int] | None:
    """(first LBA, sector count) of the partition with unique GUID `guid` in a disk's GPT."""
    hdr = read_disk(SECTOR_SIZE, SECTOR_SIZE)
    if hdr[0:8] != b"EFI PART":
        return None
    entries_lba, count, esize = struct.unpack_from("<QII", hdr, 72)
    count = min(count, 256)
    if not 128 <= esize <= 512:
        return None
    ents = read_disk(entries_lba * SECTOR_SIZE, count * esize)
    want = uuid.UUID(guid).bytes_le
    for i in range(count):
        e = ents[i * esize:(i + 1) * esize]
        if e[16:32] == want:
            first, last = struct.unpack_from("<QQ", e, 32)
            if last > first:
                return first, last - first + 1
    return None


def backup_regions(read_part) -> list[tuple[int, bytes]]:
    """The used parts of an OrbytBackup partition: its directory and every backup extent,
    as (byte offset in the partition, data). `read_part(off, n)` reads the old partition."""
    d = read_part(0, BACKUP_DIR_SECTORS * SECTOR_SIZE)
    if d[0:8] != b"ORBYTBK1":
        return []
    if zlib.crc32(d[32:]) & 0xFFFFFFFF != struct.unpack_from("<I", d, 16)[0]:
        print("The backup index of the previous disk is damaged; backups not carried over.")
        return []
    count = struct.unpack_from("<I", d, 12)[0]
    out = [(0, d)]
    for i in range(min(count, (len(d) - 32) // 96)):
        o = 32 + i * 96
        start, length = struct.unpack_from("<QQ", d, o + 16)
        if length == 0:
            continue
        n = -(-length // SECTOR_SIZE) * SECTOR_SIZE
        if (start * SECTOR_SIZE) + n > BACKUP_PART_SECTORS * SECTOR_SIZE:
            print("A backup does not fit the new backup partition; skipped.")
            continue
        out.append((start * SECTOR_SIZE, read_part(start * SECTOR_SIZE, n)))
    return out


def read_saved_backups(vdi: Path = VDI_PATH) -> list[tuple[int, bytes]]:
    """OrbytBackup data of the current VDI ([] if none), as regions of its backup partition."""
    if not vdi.exists():
        return []
    try:
        rd = VdiReader(vdi)
    except (OSError, ValueError, struct.error):
        return []
    try:
        part = find_partition(rd.read, BACKUP_PART_GUID)
        if part is None:
            return []
        base = part[0] * SECTOR_SIZE
        return backup_regions(lambda off, n: rd.read(base + off, n))
    finally:
        rd.close()


# The local AI's models: the end of the data partition (crates/orbyt-kernel/src/modelvol.rs),
# Aero last and Kryon right before it.
MODEL_HEADER_SECTORS = 8
MODEL_PIECE = 4 << 20
MODEL_SIZES = (2_497_280_384, 15_698_534_496)


def model_regions(read_disk, end_lba: int | None = None) -> list[tuple[int, int]]:
    """(byte offset in the disk, length) of the AI models on a disk whose data partition ends
    before `end_lba`: their headers and the pieces already downloaded. [] if there is none."""
    end = DATA_PART_LAST_LBA + 1 if end_lba is None else end_lba
    out = []
    for size in MODEL_SIZES:
        head = end - MODEL_HEADER_SECTORS
        first = (head - -(-size // SECTOR_SIZE)) & ~2047
        if first < DATA_PART_FIRST_LBA:
            break
        h = read_disk(head * SECTOR_SIZE, MODEL_HEADER_SECTORS * SECTOR_SIZE)
        if (
            h[0:8] == b"ORBYTAI1"
            and zlib.crc32(h[:-4]) & 0xFFFFFFFF == struct.unpack_from("<I", h, len(h) - 4)[0]
            and struct.unpack_from("<Q", h, 8)[0] == size
        ):
            out.append((head * SECTOR_SIZE, len(h)))
            for i in range(-(-size // MODEL_PIECE)):
                if h[512 + i // 8] >> (i % 8) & 1:
                    n = min(MODEL_PIECE, size - i * MODEL_PIECE)
                    out.append((first * SECTOR_SIZE + i * MODEL_PIECE, -(-n // SECTOR_SIZE) * SECTOR_SIZE))
        end = first
    return out


def read_saved_state(vdi: Path = VDI_PATH) -> list[tuple[int, bytes]]:
    """Returns the saved OrbytOS state in the current VDI ([] if none), as regions of its
    data partition."""
    if not vdi.exists():
        return []
    # The VDI is locked while the VM runs: power it off first so its data is complete.
    if VBOXMANAGE.exists() and vdi == VDI_PATH:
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
    try:
        rd = VdiReader(vdi)
    except (OSError, ValueError, struct.error) as e:
        print(f"Could not read previous VDI ({e}); state will not be carried over.")
        return []
    try:
        # The boot partition was smaller before: the data may start somewhere else.
        part = find_partition(rd.read, DATA_PART_GUID)
        if part is None:
            raise SystemExit(f"{vdi} has no OrbytOS data partition; use --fresh to start from scratch.")
        base = part[0] * SECTOR_SIZE
        return saved_regions(lambda off, n: rd.read(base + off, n))
    finally:
        rd.close()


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

    choose_disk_size()
    disk = build_gpt_disk(efi_bytes)
    fresh = "--fresh" in sys.argv or "--wipe" in sys.argv
    if fresh:
        print("Fresh format requested: wiped OrbytOS saved state.")
    else:
        saved = read_saved_state()
        if saved:
            base = DATA_PART_FIRST_LBA * SECTOR_SIZE
            for off, data in saved:
                disk.put(base + off, data)
            total = sum(len(d) for _, d in saved)
            print(f"Carried over saved OrbytOS state ({total} bytes): files, settings and setup are kept.")
    # Backups live apart from the system: they are kept even with --fresh.
    backups = read_saved_backups()
    if backups:
        base = BACKUP_PART_FIRST_LBA * SECTOR_SIZE
        for off, data in backups:
            disk.put(base + off, data)
        print(f"Carried over {len(backups) - 1} OrbytBackup backup(s) ({sum(len(d) for _, d in backups)} bytes).")
    # So is the AI model: it is a download, not personal data. It is copied straight from the
    # old disk to the new image, without going through memory.
    old = None
    if VDI_PATH.exists():
        try:
            old = VdiReader(VDI_PATH)
            # They count from the end: in a bigger disk they go further on, still 1 MiB aligned.
            part = find_partition(old.read, DATA_PART_GUID)
            end = part[0] + part[1] if part else 0
            shift = DATA_PART_LAST_LBA + 1 - end
            regions = model_regions(old.read, end) if part and shift % 2048 == 0 else []
            for off, n in regions:
                disk.copies.append((off + shift * SECTOR_SIZE, n, lambda at, k, base=off: old.read(base + at, k)))
            if regions:
                print(f"Carrying over the local AI model ({sum(n for _, n in regions)} bytes).")
        except (OSError, ValueError, struct.error) as e:
            print(f"AI model not carried over ({e}).")
    disk.write(IMG_PATH)
    if old is not None:
        old.close()
    print(f"Wrote GPT+FAT32 disk image: {IMG_PATH} ({len(disk)} bytes, sparse)")

    convert_to_vdi()


if __name__ == "__main__":
    main()

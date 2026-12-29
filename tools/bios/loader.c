// Loads OrbytOS on PCs without UEFI: reads /EFI/BOOT/BOOTX64.EFI from the boot partition (the
// same file UEFI starts), places it in memory as UEFI would, sets a screen mode and calls it
// with a magic number and a `struct info` (see `bios_start` in orbyt-boot/src/main.rs).
//
// Memory: 0x7000 stack of BIOS calls (down), 0x8000 this program, 0x10000 its data, 0x18000
// buffers of the BIOS, 0x1F000 stack (down), 0x20000 disk buffer.

#include "common.h"

struct regs { u32 eax, ebx, ecx, edx, esi, edi, ebp, ds, es, flags; };
void bios(int number, struct regs *r);
void enter64(u32 pml4, u32 entry, u32 info, u32 magic);
extern u8 boot_drive;

#define VBE_INFO 0x18000u
#define VBE_MODE 0x18400u
#define SECTORS 0x20000u
#define CHUNK 64u

static struct { u64 at, len; u32 type, ext; } ram[128];
static int rams;
static struct region map[160];
static int maps;
static struct info info;
static u32 part, data, spc, *fat, fat_len;

static inline void outb(u16 p, u8 v) { __asm__ volatile("outb %0,%1" : : "a"(v), "Nd"(p)); }
static inline u8 inb(u16 p) { u8 v; __asm__ volatile("inb %1,%0" : "=a"(v) : "Nd"(p)); return v; }

static void put(char c) {
    struct regs r = { .eax = 0x0E00 | (u8)c, .ebx = 7 };
    bios(0x10, &r);
    for (int i = 0; i < 10000 && !(inb(0x3FD) & 0x20); i++);
    outb(0x3F8, c);
}
static void print(const char *s) {
    for (; *s; s++) {
        if (*s == '\n') put('\r');
        put(*s);
    }
}
void die(const char *s) {
    print("\nOrbytOS no puede arrancar: ");
    print(s);
    print("\n");
    for (;;) __asm__ volatile("hlt");
}

static void read(u32 lba, u32 n, void *to) {
    struct { u8 size, zero; u16 count, off, seg; u64 lba; } packet;
    u8 *out = to;
    while (n) {
        u32 k = n < CHUNK ? n : CHUNK;
        int tries = 0;
        for (;;) {
            packet.size = 16;
            packet.zero = 0;
            packet.count = k;
            packet.off = 0;
            packet.seg = SECTORS >> 4;
            packet.lba = lba;
            struct regs r = { .eax = 0x4200, .edx = boot_drive, .ds = (u32)&packet >> 4, .esi = (u32)&packet & 15 };
            bios(0x13, &r);
            if (!(r.flags & 1)) break;
            if (++tries == 5) die("error al leer el disco");
            struct regs z = { .edx = boot_drive };
            bios(0x13, &z);
        }
        memcpy(out, (void *)SECTORS, k * 512);
        out += k * 512;
        lba += k;
        n -= k;
    }
}

// One sector; if it fails, it stays as it was.
static void write(u32 lba, const void *from) {
    struct { u8 size, zero; u16 count, off, seg; u64 lba; } packet = { 16, 0, 1, 0, SECTORS >> 4, lba };
    memcpy((void *)SECTORS, from, 512);
    struct regs r = { .eax = 0x4300, .edx = boot_drive, .ds = (u32)&packet >> 4, .esi = (u32)&packet & 15 };
    bios(0x13, &r);
}

static void find_partition(u8 *tmp) {
    static const u8 esp[16] = { 0x28, 0x73, 0x2A, 0xC1, 0x1F, 0xF8, 0xD2, 0x11, 0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9, 0x3B };
    read(1, 33, tmp);
    if (!same(tmp, "EFI PART", 8)) die("el disco no tiene particiones GPT");
    for (u8 *e = tmp + 512; e < tmp + 512 + 128 * 128; e += 128)
        if (same(e, esp, 16)) {
            part = *(u32 *)(e + 32);
            memcpy(info.part, e + 16, 16);
            return;
        }
    die("no hay particion de arranque");
}

// Reads a chain of clusters; returns how many bytes.
static u32 chain(u32 c, u8 *to, u32 max) {
    u32 got = 0;
    while (c >= 2 && c < 0x0FFFFFF8) {
        u32 first = c, n = 0;
        do {
            if (c >= fat_len) die("sistema de archivos danado");
            n++;
            c = fat[c] & 0x0FFFFFFF;
        } while (c == first + n && n * spc < 2048);
        if (got + n * spc * 512 > max) die("archivo demasiado grande");
        read(data + (first - 2) * spc, n * spc, to + got);
        got += n * spc * 512;
        if (max > MIB) put('.');
    }
    return got;
}

static u32 find(u32 dir, const char *name, u8 *tmp) {
    u32 n = chain(dir, tmp, 256 * 1024);
    for (u8 *e = tmp; e < tmp + n && *e; e += 32)
        if (e[11] != 0x0F && *e != 0xE5 && same(e, name, 11)) return *(u16 *)(e + 20) << 16 | *(u16 *)(e + 26);
    return 0;
}

static u32 lookup(u32 dir, const char *name, u8 *tmp) {
    u32 c = find(dir, name, tmp);
    if (!c) die("falta el archivo de OrbytOS");
    return c;
}

static void load_file(u8 *to, u8 *tmp) {
    read(part, 1, tmp);
    if (!same(tmp + 82, "FAT32", 5) || *(u16 *)(tmp + 11) != 512) die("la particion de arranque no es FAT32");
    u32 reserved = *(u16 *)(tmp + 14), size = *(u32 *)(tmp + 36), root = *(u32 *)(tmp + 44), copies = tmp[16];
    spc = tmp[13];
    if (size > 16 * 2048) die("particion de arranque demasiado grande");
    data = part + reserved + copies * size;
    fat_len = size * 128;
    fat = (u32 *)tmp;
    read(part + reserved, size, fat);
    tmp += size * 512;
    u32 d = lookup(root, "EFI        ", tmp);
    d = lookup(d, "BOOT       ", tmp);
    u32 state = find(d, "UPDATE  STA", tmp), before = find(d, "BOOTPREVEFI", tmp);
    d = lookup(d, "BOOTX64 EFI", tmp);
    if (state) {
        u32 lba = data + (state - 2) * spc;
        read(lba, 1, tmp);
        int t = trial(tmp);
        if (t & TRIAL_SAVE) write(lba, tmp);
        if ((t & TRIAL_BACK) && before) d = before;
    }
    chain(d, to, 32 * MIB);
}

// ---- memory ----

static void read_ram(void) {
    u32 next = 0;
    do {
        struct regs r = { .eax = 0xE820, .ebx = next, .ecx = 24, .edx = 0x534D4150, .edi = (u32)&ram[rams] & 15, .es = (u32)&ram[rams] >> 4 };
        ram[rams].ext = 1;
        bios(0x15, &r);
        if ((r.flags & 1) || r.eax != 0x534D4150) break;
        next = r.ebx;
        if (ram[rams].len && (r.ecx < 24 || (ram[rams].ext & 1))) rams++;
    } while (next && rams < 127);
    if (!rams) die("la BIOS no dice cuanta memoria hay");
}

static void add(u64 from, u64 to) {
    from = (from + 4095) & ~4095ull;
    to &= ~4095ull;
    if (from < to && maps < 160) {
        map[maps].type = 7;
        map[maps].start = from;
        map[maps++].pages = (to - from) >> 12;
    }
}

// Adds free memory, minus whatever another entry calls reserved.
static void add_free(u64 from, u64 to) {
    for (int i = 0; i < rams; i++) {
        u64 a = ram[i].at, b = a + ram[i].len;
        if (ram[i].type != 1 && a < to && b > from) {
            if (a > from) add_free(from, a);
            if (b < to) add_free(b, to);
            return;
        }
    }
    add(from, to);
}

static u64 find_rsdp(void) {
    u32 ebda = *(volatile u16 *)0x40E << 4;
    for (int k = 0; k < 2; k++) {
        u32 a = k ? 0xE0000 : ebda, end = k ? 0x100000 : ebda + 1024;
        if (a < 0x400) continue;
        for (; a < end; a += 16) {
            u8 sum = 0;
            for (int i = 0; i < 20; i++) sum += ((u8 *)a)[i];
            if (!sum && same((void *)a, "RSD PTR ", 8)) return a;
        }
    }
    return 0;
}

// ---- screen ----

static u16 modes[256];

// Fits `mode` in `info`; its area, or 0 if it is of no use.
static u32 mode_info(u16 mode) {
    struct regs r = { .eax = 0x4F01, .ecx = mode, .es = VBE_MODE >> 4 };
    memset((void *)VBE_MODE, 0, 256);
    bios(0x10, &r);
    u8 *m = (u8 *)VBE_MODE;
    // Supported, colour, graphics, linear; 32 bits per pixel in direct colour.
    if ((r.eax & 0xFFFF) != 0x4F || (*(u16 *)m & 0x99) != 0x99 || m[25] != 32 || (m[27] != 6 && m[27] != 4)) return 0;
    info.width = *(u16 *)(m + 18);
    info.height = *(u16 *)(m + 20);
    info.stride = *(u16 *)(m + 16) / 4;
    if (*(u16 *)VBE_INFO >= 0x300 && *(u16 *)(m + 50)) info.stride = *(u16 *)(m + 50) / 4;
    info.rgb = m[27] == 6 && m[32] == 0;
    info.fb = *(u32 *)(m + 40);
    return info.fb ? info.width * info.height : 0;
}

static void set_screen(void) {
    u32 max_w = 1024, max_h = 768;
    u8 *edid = (u8 *)VBE_MODE;
    memset(edid, 0, 128);
    struct regs e = { .eax = 0x4F15, .ebx = 1, .es = VBE_MODE >> 4 };
    bios(0x10, &e);
    if ((e.eax & 0xFFFF) == 0x4F && edid[1] == 0xFF && edid[54]) {
        // The screen's own resolution.
        max_w = edid[56] | (edid[58] & 0xF0) << 4;
        max_h = edid[59] | (edid[61] & 0xF0) << 4;
        if (max_w > 2560) max_w = 1920, max_h = 1200;
    }
    struct regs r = { .eax = 0x4F00, .es = VBE_INFO >> 4 };
    memcpy((void *)VBE_INFO, "VBE2", 4);
    bios(0x10, &r);
    if ((r.eax & 0xFFFF) != 0x4F) die("la grafica no admite VBE");
    // The version stays where mode_info looks for it.
    u16 *list = (u16 *)((*(u16 *)(VBE_INFO + 16) << 4) + *(u16 *)(VBE_INFO + 14));
    int n = 0;
    while (n < 255 && list[n] != 0xFFFF) modes[n] = list[n], n++;
    *(u16 *)VBE_INFO = *(u16 *)(VBE_INFO + 4);
    u32 best = 0, any = ~0u;
    u16 pick = 0, small = 0;
    for (int i = 0; i < n; i++) {
        u32 a = mode_info(modes[i]);
        if (!a || info.width < 640 || info.height < 480) continue;
        if (info.width <= max_w && info.height <= max_h && a > best) best = a, pick = modes[i];
        if (a < any) any = a, small = modes[i];
    }
    if (!best) pick = small;
    if (!pick) die("la grafica no tiene un modo de 32 bits de color");
    struct regs s = { .eax = 0x4F02, .ebx = pick | 0x4000 };
    bios(0x10, &s);
    if ((s.eax & 0xFFFF) != 0x4F) die("no se pudo cambiar el modo de pantalla");
    mode_info(pick);
}

// ---- the system ----

void loader(void) {
    struct regs text = { .eax = 3 };
    bios(0x10, &text);
    print("OrbytOS");
    if (!is_64bit()) die("hace falta un procesador de 64 bits");
    read_ram();
    // The largest piece of memory below 4 GiB: the system goes at its start.
    u64 from = 0, len = 0, top = 1ull << 32;
    for (int i = 0; i < rams; i++) {
        if (ram[i].type != 1) continue;
        u64 a = ram[i].at, b = a + ram[i].len;
        if (b > top) top = b;
        if (a < MIB) a = MIB;
        if (b > 1ull << 32) b = 1ull << 32;
        if (b > a && b - a > len) from = a, len = b - a;
    }
    from = (from + 0xFFF) & ~0xFFFull;
    if (len < 256 * MIB) die("hacen falta al menos 512 MB de memoria");
    if (top > 256ull << 30) top = 256ull << 30;
    u8 *base = (u8 *)(u32)from, *file = base + 96 * MIB, *tmp = base + 160 * MIB;
    find_partition(tmp);
    load_file(file, tmp);
    u32 entry, size = (place(file, base, 90 * MIB, &entry) + 4095) & ~4095u;

    // Page tables: every address is itself, in pages of 2 MiB.
    u64 *t = (u64 *)(base + size);
    u32 gibs = (u32)((top + (1u << 30) - 1) >> 30);
    memset(t, 0, 8192);
    t[0] = (u32)(t + 512) | 3;
    for (u32 g = 0; g < gibs; g++) {
        u64 *pd = t + 1024 + 512 * g;
        t[512 + g] = (u32)pd | 3;
        for (u32 i = 0; i < 512; i++) pd[i] = ((u64)g << 30) + ((u64)i << 21) | 0x83;
    }
    u64 used = from + size + 8192 + gibs * 4096;

    for (int i = 0; i < rams; i++) {
        if (ram[i].type != 1) continue;
        u64 a = ram[i].at, b = a + ram[i].len;
        if (b > 256ull << 30) b = 256ull << 30;
        // The BIOS keeps its data in the first page.
        if (a < 4096) a = 4096;
        if (a < used && b > from) {
            if (a < from) add_free(a, from);
            a = used;
        }
        if (a < b) add_free(a, b);
    }
    info.rsdp = find_rsdp();
    info.map = (u32)map;
    info.map_bytes = maps * sizeof map[0];
    info.region_bytes = sizeof map[0];
    set_screen();
    enter64((u32)t, entry, (u32)&info, MAGIC);
}

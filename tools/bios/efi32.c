// Starts OrbytOS on PCs with a 64-bit processor but a 32-bit UEFI (many small tablets and
// laptops of 2013-2016, the first Intel Macs). Goes in the boot partition as BOOTIA32.EFI: loads
// BOOTX64.EFI, which is next to it, and calls it as loader.c does.

#include "common.h"

typedef u32 status;
#define CALL(table, index) (*(void **)((u8 *)(table) + (index)))
#define BOOT(i) CALL(bs, 24 + 4 * (i))

static u8 *st, *bs;
static struct info info;
static u8 map[65536];

void die(const char *s) {
    static u16 line[128];
    void *out = CALL(st, 44);
    status (*print)(void *, u16 *) = CALL(out, 4);
    print(out, (u16[]){ 13, 10, 'O', 'r', 'b', 'y', 't', 'O', 'S', ':', ' ', 0 });
    int i = 0;
    for (; s[i] && i < 127; i++) line[i] = s[i];
    line[i] = 0;
    print(out, line);
    for (;;) __asm__ volatile("hlt");
}

static u8 *alloc(u32 bytes) {
    status (*pages)(u32, u32, u32, u64 *) = BOOT(2);
    u64 at = 0xFFFFFFFF;
    if (pages(1, 2, (bytes + 4095) >> 12, &at)) die("no hay memoria suficiente");
    return (u8 *)(u32)at;
}

static void release(u8 *at, u32 bytes) {
    status (*pages)(u64, u32) = BOOT(3);
    pages((u32)at, (bytes + 4095) >> 12);
}

static const u8 LOADED_IMAGE[16] = { 0xA1, 0x31, 0x1B, 0x5B, 0x62, 0x95, 0xD2, 0x11, 0x8E, 0x3F, 0x00, 0xA0, 0xC9, 0x69, 0x72, 0x3B };
static const u8 FILE_SYSTEM[16] = { 0x22, 0x5B, 0x4E, 0x96, 0x59, 0x64, 0xD2, 0x11, 0x8E, 0x39, 0x00, 0xA0, 0xC9, 0x69, 0x72, 0x3B };
static const u8 GRAPHICS[16] = { 0xDE, 0xA9, 0x42, 0x90, 0xDC, 0x23, 0x38, 0x4A, 0x96, 0xFB, 0x7A, 0xDE, 0xD0, 0x80, 0x51, 0x6A };
static const u8 ACPI2[16] = { 0x71, 0xE8, 0x68, 0x88, 0xF1, 0xE4, 0xD3, 0x11, 0xBC, 0x22, 0x00, 0x80, 0xC7, 0x3C, 0x88, 0x81 };
static const u8 ACPI1[16] = { 0x30, 0x2D, 0x9D, 0xEB, 0x88, 0x2D, 0xD3, 0x11, 0x9A, 0x16, 0x00, 0x90, 0x27, 0x3F, 0xC1, 0x4D };

static const u8 DEVICE_PATH[16] = { 0x91, 0x6E, 0x57, 0x09, 0x3F, 0x6D, 0xD2, 0x11, 0x8E, 0x39, 0x00, 0xA0, 0xC9, 0x69, 0x72, 0x3B };

static void *protocol(void *handle, const u8 *id) {
    status (*get)(void *, const u8 *, void **) = BOOT(16);
    void *p = 0;
    if (get(handle, id, &p) || !p) die("falta un servicio del firmware");
    return p;
}

#define FILE_MAX (64 * MIB)

static u16 *wide(const char *s) {
    static u16 name[64];
    int i = 0;
    do name[i] = s[i]; while (s[i++]);
    return name;
}

// Whether the system before the last update must start.
static int go_back(void *root) {
    static u8 s[512];
    void *file;
    status (*open)(void *, void **, u16 *, u64, u64) = CALL(root, 8);
    if (open(root, &file, wide("\\EFI\\BOOT\\UPDATE.STA"), 3, 0)) return 0;
    status (*read)(void *, u32 *, void *) = CALL(file, 20);
    status (*write)(void *, u32 *, void *) = CALL(file, 24);
    status (*seek)(void *, u64) = CALL(file, 32);
    status (*close)(void *) = CALL(file, 12);
    u32 n = 512;
    int t = read(file, &n, s) || n != 512 ? 0 : trial(s);
    if ((t & TRIAL_SAVE) && !seek(file, 0)) write(file, &n, s);
    close(file);
    return t & TRIAL_BACK;
}

static void load_file(void *image, u8 *to) {
    void *device = CALL(protocol(image, LOADED_IMAGE), 12);
    // The partition's node: 4, 1; its GUID, if it has one (signature type 2).
    for (u8 *p = protocol(device, DEVICE_PATH); *p != 0x7F && *(u16 *)(p + 2) >= 4; p += *(u16 *)(p + 2))
        if (p[0] == 4 && p[1] == 1 && p[41] == 2) memcpy(info.part, p + 24, 16);
    void *fs = protocol(device, FILE_SYSTEM), *root, *file;
    status (*volume)(void *, void **) = CALL(fs, 8);
    if (volume(fs, &root)) die("no se puede leer el disco");
    status (*open)(void *, void **, u16 *, u64, u64) = CALL(root, 8);
    if (!(go_back(root) && !open(root, &file, wide("\\EFI\\BOOT\\BOOTPREV.EFI"), 1, 0)) &&
        open(root, &file, wide("\\EFI\\BOOT\\BOOTX64.EFI"), 1, 0)) die("falta el archivo de OrbytOS");
    status (*read)(void *, u32 *, void *) = CALL(file, 20);
    for (u32 got = 0;;) {
        u32 n = MIB;
        if (got + n > FILE_MAX || read(file, &n, to + got)) die("error al leer el disco");
        if (!n) break;
        got += n;
    }
}

static void set_screen(void) {
    status (*locate)(const u8 *, void *, void **) = BOOT(37);
    void *gop = 0;
    if (locate(GRAPHICS, 0, &gop) || !gop) die("no hay pantalla");
    status (*query)(void *, u32, u32 *, u32 **) = CALL(gop, 0);
    status (*set)(void *, u32) = CALL(gop, 4);
    u32 *mode = CALL(gop, 12), *now = (u32 *)mode[2];
    if (now[1] < 1024 || now[3] > 2) {
        // The firmware stayed in a small mode: the largest there is.
        u32 best = 0, pick = 0;
        for (u32 i = 0; i < mode[0]; i++) {
            u32 size, *m;
            if (!query(gop, i, &size, &m) && m[3] <= 2 && m[1] <= 2560 && m[1] * m[2] > best) best = m[1] * m[2], pick = i;
        }
        if (best) set(gop, pick);
        now = (u32 *)mode[2];
    }
    info.fb = *(u64 *)(mode + 4);
    info.width = now[1];
    info.height = now[2];
    info.stride = now[8];
    info.rgb = now[3] == 0 || (now[3] == 2 && now[4] == 0xFF);
    if (!info.fb || now[3] > 2) die("la pantalla no se puede usar");
}

static u32 read_map(u32 *key) {
    status (*get)(u32 *, void *, u32 *, u32 *, u32 *) = BOOT(4);
    u32 size = sizeof map, version;
    if (get(&size, map, key, &info.region_bytes, &version)) die("no se puede leer el mapa de memoria");
    info.map_bytes = size;
    return size;
}

void enter64(u32 pml4, u32 entry, u32 info, u32 magic);
static const u64 gdt[] = { 0, 0x00CF9A000000FFFF, 0x00CF92000000FFFF, 0x00AF9A000000FFFF };
struct __attribute__((packed)) { u16 limit; u32 at; } gdtr;

__asm__(
    ".globl _enter64\n"
    "_enter64:\n"
    "cli\n"
    "movl 4(%esp), %ebp\n"
    "movl 8(%esp), %esi\n"
    "movl 12(%esp), %edi\n"
    "movl 16(%esp), %ebx\n"
    "lgdt _gdtr\n"
    // Out of whatever paging the firmware uses (addresses are the same without it).
    "movl %cr0, %eax\n"
    "andl $0x7FFFFFFF, %eax\n"
    "movl %eax, %cr0\n"
    "movl %ebp, %cr3\n"
    "movl %cr4, %eax\n"
    "andl $~0x80, %eax\n"
    "orl $0x620, %eax\n"
    "movl %eax, %cr4\n"
    "movl $0xC0000080, %ecx\n"
    "rdmsr\n"
    "orl $0x100, %eax\n"
    "wrmsr\n"
    "movl %cr0, %eax\n"
    "andl $~0xC, %eax\n"
    "orl $0x80000023, %eax\n"
    "movl %eax, %cr0\n"
    "ljmpl $0x18, $1f\n"
    ".code64\n"
    "1: movl $0x10, %eax\n"
    "movl %eax, %ds\n"
    "movl %eax, %es\n"
    "movl %eax, %ss\n"
    "movl %eax, %fs\n"
    "movl %eax, %gs\n"
    "andl $-16, %esp\n"
    "subl $32, %esp\n"
    "movl %ebx, %ecx\n"
    "movl %edi, %edx\n"
    "movl %esi, %eax\n"
    "callq *%rax\n"
    "2: hlt\n"
    "jmp 2b\n"
    ".code32\n");

status EfiMain(void *image, u8 *table) {
    st = table;
    bs = CALL(st, 60);
    status (*watchdog)(u32, u64, u32, void *) = BOOT(29);
    watchdog(0, 0, 0, 0);
    if (!is_64bit()) die("hace falta un procesador de 64 bits");

    u8 *file = alloc(FILE_MAX);
    load_file(image, file);
    // As much memory as the image says it needs.
    u32 size = *(u32 *)(file + *(u32 *)(file + 60) + 24 + 56), entry;
    if (size > 512 * MIB) die("archivo de OrbytOS danado");
    place(file, alloc(size), size, &entry);
    release(file, FILE_MAX);

    u32 n = *(u32 *)(st + 64);
    u8 *t = CALL(st, 68);
    for (u32 i = 0; i < n; i++, t += 20) {
        if (same(t, ACPI2, 16)) info.rsdp = *(u32 *)(t + 16);
        if (same(t, ACPI1, 16) && !info.rsdp) info.rsdp = *(u32 *)(t + 16);
    }
    set_screen();

    // Page tables: every address is itself, in pages of 2 MiB; 4 GiB at least.
    u32 key, gibs = 4, got = read_map(&key);
    for (u32 at = 0; at + 40 <= got; at += info.region_bytes) {
        struct region *r = (struct region *)(map + at);
        u64 top = (r->start + (r->pages << 12) + (1u << 30) - 1) >> 30;
        if (r->type == 7 && top > gibs && top <= 256) gibs = (u32)top;
    }
    u64 *p = (u64 *)alloc((2 + gibs) * 4096);
    memset(p, 0, 8192);
    p[0] = (u32)(p + 512) | 3;
    for (u32 g = 0; g < gibs; g++) {
        u64 *pd = p + 1024 + 512 * g;
        p[512 + g] = (u32)pd | 3;
        for (u32 i = 0; i < 512; i++) pd[i] = ((u64)g << 30) + ((u64)i << 21) | 0x83;
    }

    status (*leave)(void *, u32) = BOOT(26);
    int tries = 0;
    do {
        if (++tries > 5) die("el firmware no cede el control");
        read_map(&key);
    } while (leave(image, key));
    info.map = (u32)map;
    gdtr.limit = sizeof gdt - 1;
    gdtr.at = (u32)gdt;
    enter64((u32)p, entry, (u32)&info, MAGIC);
    return 0;
}

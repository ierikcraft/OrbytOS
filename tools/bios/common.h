// What the two loaders share: loader.c (PCs without UEFI) and efi32.c (32-bit UEFI).

typedef unsigned char u8;
typedef unsigned short u16;
typedef unsigned int u32;
typedef unsigned long long u64;

#define MAGIC 0x4F524254u // "ORBT"
#define MIB 0x100000u

void die(const char *s);

// As UEFI's EFI_MEMORY_DESCRIPTOR.
struct region { u32 type, pad; u64 start, virt, pages, attr; };
struct info {
    u64 fb;
    u32 width, height, stride, rgb;
    u64 rsdp, map;
    u32 map_bytes, region_bytes;
    u8 part[16]; // GUID of the boot partition
};

void *memcpy(void *d, const void *s, unsigned long n) {
    void *r = d;
    unsigned long w = n / 4, b = n % 4;
    __asm__ volatile("rep movsl; mov %3,%%ecx; rep movsb" : "+D"(d), "+S"(s), "+c"(w) : "r"(b) : "memory");
    return r;
}
void *memset(void *d, int v, unsigned long n) {
    void *r = d;
    __asm__ volatile("rep stosb" : "+D"(d), "+c"(n) : "a"(v) : "memory");
    return r;
}

static int same(const void *a, const void *b, u32 n) {
    const u8 *x = a, *y = b;
    while (n--) if (*x++ != *y++) return 0;
    return 1;
}

// Counts this start in UPDATE.STA if the system is an update on trial, as trial.rs does with
// 64-bit UEFI (format in crates/orbyt-kernel/src/bootvol.rs).
enum { TRIAL_SAVE = 1, TRIAL_BACK = 2 };
static u32 trial_sum(const u8 *s) {
    u32 h = 0x811C9DC5;
    for (int i = 0; i < 20; i++) h = (h ^ s[i]) * 0x01000193;
    return h;
}
static int trial(u8 *s) {
    if (!same(s, "ORBYTUPD", 8) || *(u32 *)(s + 20) != trial_sum(s)) return 0;
    if (s[8] == 3) return TRIAL_BACK;
    if (s[8] != 1) return 0;
    int back = s[9] >= 3;
    if (back) s[8] = 3;
    else s[9]++;
    *(u32 *)(s + 20) = trial_sum(s);
    return back ? TRIAL_SAVE | TRIAL_BACK : TRIAL_SAVE;
}

// Places the PE image at `at`; returns its size in memory, and its entry point in *entry.
static u32 place(u8 *file, u8 *at, u32 room, u32 *entry) {
    u8 *pe = file + *(u32 *)(file + 60), *opt = pe + 24;
    if (!same(pe, "PE\0", 4) || *(u16 *)opt != 0x20B) die("archivo de OrbytOS danado");
    u32 size = *(u32 *)(opt + 56), headers = *(u32 *)(opt + 60);
    if (size > room) die("el sistema no cabe en la memoria");
    memset(at, 0, size);
    memcpy(at, file, headers);
    u8 *s = opt + *(u16 *)(pe + 20);
    for (int i = *(u16 *)(pe + 6); i--; s += 40) {
        u32 virt = *(u32 *)(s + 8), rva = *(u32 *)(s + 12), raw = *(u32 *)(s + 16), off = *(u32 *)(s + 20);
        memcpy(at + rva, file + off, raw < virt ? raw : virt);
    }
    u64 delta = (u64)(u32)at - *(u64 *)(opt + 24);
    u8 *r = at + *(u32 *)(opt + 152), *end = r + *(u32 *)(opt + 156);
    while (r < end && *(u32 *)(r + 4) >= 8) {
        u32 n = *(u32 *)(r + 4), page = *(u32 *)r;
        for (u16 *f = (u16 *)(r + 8); (u8 *)f < r + n; f++)
            if (*f >> 12 == 10) *(u64 *)(at + page + (*f & 4095)) += delta;
        r += n;
    }
    *entry = (u32)at + *(u32 *)(opt + 16);
    return size;
}

static int is_64bit(void) {
    u32 a = 0x80000000, b, c, d;
    __asm__("cpuid" : "+a"(a), "=b"(b), "=c"(c), "=d"(d));
    if (a < 0x80000001) return 0;
    a = 0x80000001;
    __asm__("cpuid" : "+a"(a), "=b"(b), "=c"(c), "=d"(d));
    return d >> 29 & 1;
}


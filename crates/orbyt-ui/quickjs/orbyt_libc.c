/*
 * The C-only part of OrbytOS's minimal libc for QuickJS.
 *
 * malloc/free, the str* functions, time, setjmp/longjmp and the
 * transcendental math live in Rust (crates/orbyt-ui/src/qjs/libc.rs).
 * What stays here needs C varargs (printf family) or must take doubles by
 * value (math.h): Rust is built soft-float, so math crosses into Rust as
 * raw IEEE-754 bits in integer registers.
 */
#include <stdint.h>
#include <stddef.h>
#include <stdarg.h>
#include <string.h>
#include <stdio.h>
#include <math.h>
#include <fenv.h>

extern void orbyt_qjs_write(const char *s, size_t len);
extern uint64_t orbyt_m1(int op, uint64_t x);
extern uint64_t orbyt_m2(int op, uint64_t a, uint64_t b);

struct orbyt_FILE {
    int fd;
};
static struct orbyt_FILE f_out = { 1 }, f_err = { 2 };
FILE *const orbyt_stdout = &f_out;
FILE *const orbyt_stderr = &f_err;

/* ───────────────────────────── printf ───────────────────────────── */

typedef struct {
    char *buf;
    size_t cap; /* bytes available including the NUL */
    size_t len; /* bytes the full output needs */
} Out;

static void out_c(Out *o, char c)
{
    if (o->len + 1 < o->cap)
        o->buf[o->len] = c;
    o->len++;
}

static void out_pad(Out *o, char c, int n)
{
    while (n-- > 0)
        out_c(o, c);
}

static int fmt_u(char *tmp, unsigned long long v, int base, int upper)
{
    const char *dig = upper ? "0123456789ABCDEF" : "0123456789abcdef";
    int n = 0;
    do {
        tmp[n++] = dig[v % base];
        v /= base;
    } while (v);
    return n; /* reversed */
}

/* %f / %e / %g with modest precision: only QuickJS debug dumps use them. */
static int fmt_float(char *s, double d, int prec, char conv)
{
    int n = 0, i, e = 0;
    unsigned long long ip, fp, scale = 1;
    if (isnan(d)) {
        memcpy(s, "nan", 3);
        return 3;
    }
    if (d < 0) {
        s[n++] = '-';
        d = -d;
    }
    if (isinf(d)) {
        memcpy(s + n, "inf", 3);
        return n + 3;
    }
    if (prec < 0)
        prec = 6;
    if (prec > 17)
        prec = 17;
    if (conv == 'e' || conv == 'E' || ((conv == 'g' || conv == 'G') && (d >= 1e17 || (d != 0 && d < 1e-4)))) {
        while (d >= 10) {
            d /= 10;
            e++;
        }
        while (d != 0 && d < 1) {
            d *= 10;
            e--;
        }
    } else if (d >= 1e18) {
        /* too large for the integer path */
        while (d >= 10) {
            d /= 10;
            e++;
        }
        conv = 'e';
    } else {
        e = 0x7fffffff;
    }
    for (i = 0; i < prec; i++)
        scale *= 10;
    ip = (unsigned long long)d;
    fp = (unsigned long long)((d - (double)ip) * (double)scale + 0.5);
    if (fp >= scale) {
        ip++;
        fp -= scale;
    }
    {
        char tmp[32];
        int k = fmt_u(tmp, ip, 10, 0);
        while (k)
            s[n++] = tmp[--k];
    }
    if (prec > 0) {
        char tmp[32];
        int k = fmt_u(tmp, fp, 10, 0);
        s[n++] = '.';
        for (i = k; i < prec; i++)
            s[n++] = '0';
        while (k)
            s[n++] = tmp[--k];
    }
    if (e != 0x7fffffff) {
        char tmp[16];
        int k;
        s[n++] = (conv == 'E' || conv == 'G') ? 'E' : 'e';
        s[n++] = e < 0 ? '-' : '+';
        k = fmt_u(tmp, (unsigned long long)(e < 0 ? -e : e), 10, 0);
        if (k < 2)
            s[n++] = '0';
        while (k)
            s[n++] = tmp[--k];
    }
    return n;
}

int vsnprintf(char *buf, size_t cap, const char *fmt, va_list ap)
{
    Out o = { buf, cap, 0 };
    char tmp[96];
    for (; *fmt; fmt++) {
        int left = 0, zero = 0, plus = 0, space = 0, alt = 0, width = 0, prec = -1, lng = 0;
        const char *s;
        int n, neg = 0;
        unsigned long long u;
        if (*fmt != '%') {
            out_c(&o, *fmt);
            continue;
        }
        fmt++;
        for (;; fmt++) {
            if (*fmt == '-')
                left = 1;
            else if (*fmt == '0')
                zero = 1;
            else if (*fmt == '+')
                plus = 1;
            else if (*fmt == ' ')
                space = 1;
            else if (*fmt == '#')
                alt = 1;
            else
                break;
        }
        if (*fmt == '*') {
            width = va_arg(ap, int);
            if (width < 0) {
                left = 1;
                width = -width;
            }
            fmt++;
        } else {
            while (*fmt >= '0' && *fmt <= '9')
                width = width * 10 + (*fmt++ - '0');
        }
        if (*fmt == '.') {
            fmt++;
            prec = 0;
            if (*fmt == '*') {
                prec = va_arg(ap, int);
                fmt++;
            } else {
                while (*fmt >= '0' && *fmt <= '9')
                    prec = prec * 10 + (*fmt++ - '0');
            }
        }
        for (;; fmt++) {
            if (*fmt == 'l')
                lng++;
            else if (*fmt == 'z' || *fmt == 'j' || *fmt == 't')
                lng = 2;
            else if (*fmt == 'h' || *fmt == 'L' || *fmt == 'q')
                ;
            else
                break;
        }
        switch (*fmt) {
        case 0:
            fmt--;
            continue;
        case '%':
            out_c(&o, '%');
            continue;
        case 'c':
            tmp[0] = (char)va_arg(ap, int);
            s = tmp;
            n = 1;
            goto emit;
        case 's':
            s = va_arg(ap, const char *);
            if (!s)
                s = "(null)";
            n = (int)(prec >= 0 ? strnlen(s, (size_t)prec) : strlen(s));
            goto emit;
        case 'd':
        case 'i': {
            long long v = lng >= 2 ? va_arg(ap, long long) : lng == 1 ? (long long)va_arg(ap, long) : (long long)va_arg(ap, int);
            neg = v < 0;
            u = neg ? 0ULL - (unsigned long long)v : (unsigned long long)v;
            n = fmt_u(tmp + 48, u, 10, 0);
            goto number;
        }
        case 'u':
        case 'x':
        case 'X':
        case 'o':
        case 'p': {
            int base = *fmt == 'u' ? 10 : *fmt == 'o' ? 8 : 16;
            if (*fmt == 'p') {
                u = (uintptr_t)va_arg(ap, void *);
                alt = 1;
            } else {
                u = lng >= 2 ? va_arg(ap, unsigned long long) : lng == 1 ? (unsigned long long)va_arg(ap, unsigned long) : (unsigned long long)va_arg(ap, unsigned int);
            }
            n = fmt_u(tmp + 48, u, base, *fmt == 'X');
            if (alt && base == 16 && (u || *fmt == 'p')) {
                plus = space = 0;
                /* prefix handled below */
            } else {
                alt = 0;
            }
            goto number;
        }
        case 'f':
        case 'F':
        case 'e':
        case 'E':
        case 'g':
        case 'G': {
            double d = va_arg(ap, double);
            n = fmt_float(tmp, d, prec, *fmt);
            s = tmp;
            prec = -1;
            if (zero && !left && n < width && (tmp[0] == '-')) {
                out_c(&o, '-');
                out_pad(&o, '0', width - n);
                s = tmp + 1;
                n--;
                width = 0;
            } else if (zero && !left) {
                out_pad(&o, '0', width - n);
                width = 0;
            }
            goto emit;
        }
        default:
            out_c(&o, '%');
            out_c(&o, *fmt);
            continue;
        }
    number: {
        /* digits are reversed at tmp+48 .. tmp+48+n */
        char num[80];
        int k = 0, digits = n, pad0;
        char sign = neg ? '-' : plus ? '+' : space ? ' ' : 0;
        pad0 = prec > digits ? prec - digits : 0;
        if (sign)
            num[k++] = sign;
        if (alt) {
            num[k++] = '0';
            num[k++] = 'x';
        }
        if (zero && !left && prec < 0) {
            int total = k + digits;
            if (width > total)
                pad0 = width - total;
        }
        while (pad0-- > 0 && k < 70)
            num[k++] = '0';
        while (digits > 0 && k < 79)
            num[k++] = tmp[48 + --digits];
        s = num;
        n = k;
        if (!left)
            out_pad(&o, ' ', width - n);
        for (k = 0; k < n; k++)
            out_c(&o, s[k]);
        if (left)
            out_pad(&o, ' ', width - n);
        continue;
    }
    emit: {
        int n0 = n;
        if (!left)
            out_pad(&o, ' ', width - n0);
        while (n-- > 0)
            out_c(&o, *s++);
        if (left)
            out_pad(&o, ' ', width - n0);
        continue;
    }
    }
    if (cap)
        buf[o.len < cap ? o.len : cap - 1] = 0;
    return (int)o.len;
}

int snprintf(char *buf, size_t n, const char *fmt, ...)
{
    va_list ap;
    int r;
    va_start(ap, fmt);
    r = vsnprintf(buf, n, fmt, ap);
    va_end(ap);
    return r;
}

int sprintf(char *buf, const char *fmt, ...)
{
    va_list ap;
    int r;
    va_start(ap, fmt);
    r = vsnprintf(buf, (size_t)1 << 30, fmt, ap);
    va_end(ap);
    return r;
}

int vfprintf(FILE *f, const char *fmt, va_list ap)
{
    char buf[512];
    va_list ap2;
    int r;
    (void)f;
    va_copy(ap2, ap);
    r = vsnprintf(buf, sizeof(buf), fmt, ap2);
    va_end(ap2);
    orbyt_qjs_write(buf, r < (int)sizeof(buf) ? (size_t)r : sizeof(buf) - 1);
    return r;
}

int fprintf(FILE *f, const char *fmt, ...)
{
    va_list ap;
    int r;
    va_start(ap, fmt);
    r = vfprintf(f, fmt, ap);
    va_end(ap);
    return r;
}

int vprintf(const char *fmt, va_list ap) { return vfprintf(stdout, fmt, ap); }

int printf(const char *fmt, ...)
{
    va_list ap;
    int r;
    va_start(ap, fmt);
    r = vfprintf(stdout, fmt, ap);
    va_end(ap);
    return r;
}

int fputc(int c, FILE *f)
{
    char ch = (char)c;
    (void)f;
    orbyt_qjs_write(&ch, 1);
    return c;
}
int putc(int c, FILE *f) { return fputc(c, f); }
int putchar(int c) { return fputc(c, stdout); }
int fputs(const char *s, FILE *f)
{
    (void)f;
    orbyt_qjs_write(s, strlen(s));
    return 0;
}
int puts(const char *s)
{
    fputs(s, stdout);
    return putchar('\n');
}
size_t fwrite(const void *p, size_t sz, size_t n, FILE *f)
{
    (void)f;
    orbyt_qjs_write(p, sz * n);
    return n;
}
int fflush(FILE *f)
{
    (void)f;
    return 0;
}

/* ───────────────────────────── math ───────────────────────────── */

static inline uint64_t d2u(double d)
{
    uint64_t u;
    memcpy(&u, &d, 8);
    return u;
}
static inline double u2d(uint64_t u)
{
    double d;
    memcpy(&d, &u, 8);
    return d;
}

/* operation codes understood by orbyt_m1 / orbyt_m2 (Rust) */
enum { M_SIN, M_COS, M_TAN, M_ASIN, M_ACOS, M_ATAN, M_EXP, M_LOG, M_CBRT, M_SINH, M_COSH, M_TANH,
       M_ASINH, M_ACOSH, M_ATANH, M_EXPM1, M_LOG1P, M_LOG2, M_LOG10 };
enum { M_ATAN2, M_POW, M_HYPOT };

#define M1(name, op) \
    double name(double x) { return u2d(orbyt_m1(op, d2u(x))); }
M1(sin, M_SIN)
M1(cos, M_COS)
M1(tan, M_TAN)
M1(asin, M_ASIN)
M1(acos, M_ACOS)
M1(atan, M_ATAN)
M1(exp, M_EXP)
M1(log, M_LOG)
M1(cbrt, M_CBRT)
M1(sinh, M_SINH)
M1(cosh, M_COSH)
M1(tanh, M_TANH)
M1(asinh, M_ASINH)
M1(acosh, M_ACOSH)
M1(atanh, M_ATANH)
M1(expm1, M_EXPM1)
M1(log1p, M_LOG1P)
M1(log2, M_LOG2)
M1(log10, M_LOG10)
double atan2(double y, double x) { return u2d(orbyt_m2(M_ATAN2, d2u(y), d2u(x))); }
double pow(double a, double b) { return u2d(orbyt_m2(M_POW, d2u(a), d2u(b))); }
double hypot(double a, double b) { return u2d(orbyt_m2(M_HYPOT, d2u(a), d2u(b))); }

/* Exact operations stay in C, on the SSE unit. */
double fabs(double x) { return u2d(d2u(x) & 0x7fffffffffffffffULL); }
float fabsf(float x) { return x < 0 ? -x : x; }
double copysign(double x, double y) { return u2d((d2u(x) & 0x7fffffffffffffffULL) | (d2u(y) & 0x8000000000000000ULL)); }
double sqrt(double x)
{
    double r;
    __asm__("sqrtsd %1, %0" : "=x"(r) : "x"(x));
    return r;
}
float sqrtf(float x) { return (float)sqrt(x); }

double trunc(double x)
{
    if (!(fabs(x) < 4503599627370496.0)) /* |x| >= 2^52, inf or nan */
        return x;
    return copysign((double)(int64_t)x, x);
}
double floor(double x)
{
    double t = trunc(x);
    return t > x ? t - 1.0 : t;
}
double ceil(double x)
{
    double t = trunc(x);
    return t < x ? copysign(t + 1.0, x) : t;
}
double round(double x)
{
    double t = trunc(x);
    if (fabs(x - t) >= 0.5)
        t += copysign(1.0, x);
    return t;
}
double rint(double x)
{
    volatile double big = 4503599627370496.0, y;
    if (!(fabs(x) < 4503599627370496.0))
        return x;
    y = x < 0 ? (x - big) + big : (x + big) - big;
    return copysign(y, x);
}
double nearbyint(double x) { return rint(x); }
long lrint(double x) { return (long)rint(x); }
long long llrint(double x) { return (long long)rint(x); }
double fmin(double a, double b) { return isnan(a) ? b : isnan(b) ? a : a < b ? a : b; }
double fmax(double a, double b) { return isnan(a) ? b : isnan(b) ? a : a > b ? a : b; }

/* fmod: exact, bit by bit (after musl). */
double fmod(double x, double y)
{
    uint64_t uxi = d2u(x), uyi = d2u(y), i;
    int ex = (int)(uxi >> 52 & 0x7ff), ey = (int)(uyi >> 52 & 0x7ff);
    uint64_t sx = uxi >> 63;
    if ((uyi << 1) == 0 || isnan(y) || ex == 0x7ff)
        return (x * y) / (x * y);
    if ((uxi << 1) <= (uyi << 1)) {
        if ((uxi << 1) == (uyi << 1))
            return 0 * x;
        return x;
    }
    if (!ex) {
        for (i = uxi << 12; i >> 63 == 0; ex--, i <<= 1)
            ;
        uxi <<= -ex + 1;
    } else {
        uxi &= (uint64_t)-1 >> 12;
        uxi |= 1ULL << 52;
    }
    if (!ey) {
        for (i = uyi << 12; i >> 63 == 0; ey--, i <<= 1)
            ;
        uyi <<= -ey + 1;
    } else {
        uyi &= (uint64_t)-1 >> 12;
        uyi |= 1ULL << 52;
    }
    for (; ex > ey; ex--) {
        i = uxi - uyi;
        if (i >> 63 == 0) {
            if (i == 0)
                return 0 * x;
            uxi = i;
        }
        uxi <<= 1;
    }
    i = uxi - uyi;
    if (i >> 63 == 0) {
        if (i == 0)
            return 0 * x;
        uxi = i;
    }
    for (; uxi >> 52 == 0; uxi <<= 1, ex--)
        ;
    if (ex > 0) {
        uxi -= 1ULL << 52;
        uxi |= (uint64_t)ex << 52;
    } else {
        uxi >>= -ex + 1;
    }
    uxi |= sx << 63;
    return u2d(uxi);
}

double ldexp(double x, int n)
{
    while (n > 0) {
        int k = n > 1000 ? 1000 : n;
        x *= u2d((uint64_t)(0x3ff + k) << 52);
        n -= k;
    }
    while (n < 0) {
        int k = n < -1000 ? 1000 : -n;
        x *= u2d((uint64_t)(0x3ff - k) << 52);
        n += k;
    }
    return x;
}
double scalbn(double x, int n) { return ldexp(x, n); }
double frexp(double x, int *e)
{
    uint64_t u = d2u(x);
    int ee = (int)(u >> 52 & 0x7ff);
    if (!ee) {
        if (x) {
            x = frexp(x * 18446744073709551616.0, e);
            *e -= 64;
        } else {
            *e = 0;
        }
        return x;
    }
    if (ee == 0x7ff) {
        *e = 0;
        return x;
    }
    *e = ee - 0x3fe;
    u &= 0x800fffffffffffffULL;
    u |= 0x3fe0000000000000ULL;
    return u2d(u);
}
double modf(double x, double *ip)
{
    double t = trunc(x);
    *ip = t;
    return isinf(x) ? copysign(0.0, x) : x - t;
}

/* Only round-to-nearest is supported (QuickJS's dtoa does not need others). */
int fesetround(int mode) { return mode == FE_TONEAREST ? 0 : -1; }
int fegetround(void) { return FE_TONEAREST; }

/* qsort: heapsort (in place, no recursion, O(n log n) worst case). */
static void qs_swap(unsigned char *a, unsigned char *b, size_t sz) {
    while (sz--) {
        unsigned char t = *a;
        *a++ = *b;
        *b++ = t;
    }
}

static void qs_sift(unsigned char *base, size_t root, size_t n, size_t sz, int (*cmp)(const void *, const void *)) {
    for (;;) {
        size_t child = 2 * root + 1;
        if (child >= n) return;
        if (child + 1 < n && cmp(base + child * sz, base + (child + 1) * sz) < 0) child++;
        if (cmp(base + root * sz, base + child * sz) >= 0) return;
        qs_swap(base + root * sz, base + child * sz, sz);
        root = child;
    }
}

void qsort(void *b, size_t n, size_t sz, int (*cmp)(const void *, const void *)) {
    unsigned char *base = (unsigned char *)b;
    if (n < 2 || sz == 0) return;
    for (size_t i = n / 2; i-- > 0;) qs_sift(base, i, n, sz, cmp);
    for (size_t end = n - 1; end > 0; end--) {
        qs_swap(base, base + end * sz, sz);
        qs_sift(base, 0, end, sz, cmp);
    }
}

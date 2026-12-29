/*
 * OrbytOS's own inference engine for RionSilicon Aero and Kryon (GGUF, "qwen3" architecture).
 *
 * Freestanding C: no library, no allocation (the caller hands over one block of memory) and
 * no floating point in its interface, since the Rust side is built soft-float. It needs AVX2,
 * FMA and F16C; whoever calls it checks that the processor has them.
 *
 * Threads: the caller runs `aero_eval` on one thread and `aero_worker` on the others. They
 * all walk through the same graph; each step hands out pieces of work from a shared counter
 * and ends in a barrier.
 *
 * Weights are used where they are, in the GGUF image: Q4_K and Q6_K blocks (256 weights each)
 * and Q8_0 ones (32 weights) against activations quantised to 8 bits.
 */
#include <immintrin.h>
#include <stddef.h>
#include <stdint.h>

void *memcpy(void *, const void *, size_t);
void *memset(void *, int, size_t);
int memcmp(const void *, const void *, size_t);
/* Gives the core to somebody else for a moment. */
extern void orbyt_aero_yield(void);

typedef uint8_t u8;
typedef uint16_t u16;
typedef uint32_t u32;
typedef uint64_t u64;
typedef int8_t i8;
typedef int16_t i16;
typedef int32_t i32;
typedef int64_t i64;

#define QK 256
#define MAX_LAYERS 64
#define BATCH 16
#define MAX_THREADS 16

enum { T_F32 = 0, T_F16 = 1, T_Q8_0 = 8, T_Q4_K = 12, T_Q6_K = 14 };

typedef struct {
    u16 d, dmin;
    u8 scales[12];
    u8 qs[128];
} Q4K;
typedef struct {
    u8 ql[128];
    u8 qh[64];
    i8 scales[16];
    u16 d;
} Q6K;
typedef struct {
    u16 d;
    i8 q[32];
} Q80;
/* 256 activations in 8 bits */
typedef struct {
    i8 q[QK];
    i16 sums[16];
    float d;
    u32 pad[7];
} Q8;
_Static_assert(sizeof(Q4K) == 144 && sizeof(Q6K) == 210 && sizeof(Q80) == 34 && sizeof(Q8) == 320, "blocks");

typedef struct {
    const u8 *data;
    u32 type;
    i32 cols, rows;
    u64 row_bytes;
} Mat;

typedef struct {
    const float *attn_norm, *q_norm, *k_norm, *ffn_norm;
    Mat q, k, v, o, gate, up, down;
} Layer;

typedef struct {
    const char *s;
    u32 len;
} Str;

typedef struct Aero {
    /* model */
    i32 n_layer, n_embd, n_ff, n_head, n_kv, head_dim, n_vocab, n_ctx;
    float rope_base, eps;
    Mat embd, out;
    const float *out_norm;
    Layer layers[MAX_LAYERS];
    /* tokenizer */
    Str *tok;
    u8 *tok_type;
    u32 *tok_hash; /* id + 1, open addressing */
    u32 tok_mask;
    struct Merge {
        u32 a, b, rank, id;
    } *merges;
    u32 merge_mask;
    u32 byte_id[256];
    i32 im_start, im_end, eot, think, unthink;
    /* context */
    u16 *kc, *vc; /* [layer][kv head][pos][head_dim], half floats */
    float *rope;  /* [pos][head_dim]: cosines, then sines */
    /* scratch, BATCH tokens each */
    float *x, *h, *qv, *kv, *vv, *z, *g, *u;
    Q8 *q8a, *q8b;
    float *logits;
    float *att[MAX_THREADS];
    float *tmp[MAX_THREADS];
    /* threads */
    i32 n_threads;
    volatile i32 next, arrived, epoch;
    volatile i32 job, stop, cancel;
    /* job */
    const i32 *in;
    i32 n, pos, want_logits;
    u64 rng;
} Aero;

/* ───────────────────────────── small helpers ───────────────────────────── */

static inline float half(u16 h) { return _mm_cvtss_f32(_mm_cvtph_ps(_mm_cvtsi32_si128(h))); }

static inline float hsum8(__m256 v)
{
    __m128 a = _mm_add_ps(_mm256_castps256_ps128(v), _mm256_extractf128_ps(v, 1));
    a = _mm_add_ps(a, _mm_movehl_ps(a, a));
    return _mm_cvtss_f32(_mm_add_ss(a, _mm_movehdup_ps(a)));
}

static inline i32 hsum8i(__m256i v)
{
    __m128i a = _mm_add_epi32(_mm256_castsi256_si128(v), _mm256_extracti128_si256(v, 1));
    a = _mm_add_epi32(a, _mm_shuffle_epi32(a, 0x4E));
    return _mm_cvtsi128_si32(_mm_add_epi32(a, _mm_shuffle_epi32(a, 0xB1)));
}

/* e^x, relative error about 2e-7 */
static inline __m256 vexp(__m256 x)
{
    x = _mm256_max_ps(_mm256_min_ps(x, _mm256_set1_ps(88.0f)), _mm256_set1_ps(-87.0f));
    __m256 n = _mm256_round_ps(_mm256_mul_ps(x, _mm256_set1_ps(1.44269504f)), _MM_FROUND_TO_NEAREST_INT | _MM_FROUND_NO_EXC);
    __m256 r = _mm256_fnmadd_ps(n, _mm256_set1_ps(0.693359375f), x);
    r = _mm256_fnmadd_ps(n, _mm256_set1_ps(-2.12194440e-4f), r);
    __m256 p = _mm256_set1_ps(1.9875691500e-4f);
    p = _mm256_fmadd_ps(p, r, _mm256_set1_ps(1.3981999507e-3f));
    p = _mm256_fmadd_ps(p, r, _mm256_set1_ps(8.3334519073e-3f));
    p = _mm256_fmadd_ps(p, r, _mm256_set1_ps(4.1665795894e-2f));
    p = _mm256_fmadd_ps(p, r, _mm256_set1_ps(1.6666665459e-1f));
    p = _mm256_fmadd_ps(p, r, _mm256_set1_ps(5.0000001201e-1f));
    p = _mm256_fmadd_ps(p, _mm256_mul_ps(r, r), _mm256_add_ps(r, _mm256_set1_ps(1.0f)));
    __m256i e = _mm256_slli_epi32(_mm256_add_epi32(_mm256_cvtps_epi32(n), _mm256_set1_epi32(127)), 23);
    return _mm256_mul_ps(p, _mm256_castsi256_ps(e));
}

static float exp1(float x) { return _mm256_cvtss_f32(vexp(_mm256_set1_ps(x))); }

static double dabs(double x) { return x < 0 ? -x : x; }

/* ln, for the rotary frequencies only */
static double dlog(double x)
{
    int e = 0;
    while (x > 1.5) { x *= 0.5; e++; }
    while (x < 0.75) { x *= 2; e--; }
    double y = (x - 1) / (x + 1), y2 = y * y, t = y, s = 0;
    for (int k = 1; k < 60; k += 2) { s += t / k; t *= y2; }
    return 2 * s + e * 0.693147180559945309417;
}

static double dexp(double x)
{
    int n = (int)(x * 1.4426950408889634 + (x < 0 ? -0.5 : 0.5));
    double r = x - n * 0.693147180559945309417, t = 1, s = 1;
    for (int k = 1; k < 20; k++) { t *= r / k; s += t; }
    while (n > 0) { s *= 2; n--; }
    while (n < 0) { s *= 0.5; n++; }
    return s;
}

static void dsincos(double x, double *sn, double *cs)
{
    const double P = 6.283185307179586476925;
    x -= P * (double)(i64)(x / P);
    if (x > P / 2) x -= P;
    double t = x, s = 0, c = 0, u = 1;
    for (int k = 1; k < 32; k += 2) {
        s += t; c += u;
        u *= -x * x / ((double)k * (k + 1));
        t *= -x * x / ((double)(k + 1) * (k + 2));
        if (dabs(t) < 1e-18 && dabs(u) < 1e-18) break;
    }
    *sn = s; *cs = c;
}

/* ───────────────────────────── kernels ───────────────────────────── */

static void quantize(const float *x, Q8 *q, int n)
{
    const __m256 sign = _mm256_set1_ps(-0.0f);
    const __m256i perm = _mm256_setr_epi32(0, 4, 1, 5, 2, 6, 3, 7);
    for (int b = 0; b < n / QK; b++, x += QK, q++) {
        __m256 m = _mm256_setzero_ps();
        for (int i = 0; i < QK; i += 8) m = _mm256_max_ps(m, _mm256_andnot_ps(sign, _mm256_loadu_ps(x + i)));
        float a[8], mx = 0;
        _mm256_storeu_ps(a, m);
        for (int i = 0; i < 8; i++) if (a[i] > mx) mx = a[i];
        if (!(mx > 0)) { memset(q, 0, sizeof *q); continue; }
        __m256 k = _mm256_set1_ps(127.0f / mx);
        q->d = mx / 127.0f;
        for (int i = 0; i < QK; i += 32) {
            __m256i v[4];
            for (int j = 0; j < 4; j++) v[j] = _mm256_cvtps_epi32(_mm256_mul_ps(k, _mm256_loadu_ps(x + i + j * 8)));
            __m256i r = _mm256_packs_epi16(_mm256_packs_epi32(v[0], v[1]), _mm256_packs_epi32(v[2], v[3]));
            r = _mm256_permutevar8x32_epi32(r, perm);
            _mm256_storeu_si256((__m256i *)(q->q + i), r);
            /* sums of 16 */
            __m256i s = _mm256_madd_epi16(_mm256_maddubs_epi16(_mm256_set1_epi8(1), r), _mm256_set1_epi16(1));
            __m128i lo = _mm256_castsi256_si128(s), hi = _mm256_extracti128_si256(s, 1);
            __m128i h = _mm_hadd_epi32(lo, hi);
            h = _mm_hadd_epi32(h, h);
            q->sums[i / 16] = (i16)_mm_extract_epi32(h, 0);
            q->sums[i / 16 + 1] = (i16)_mm_extract_epi32(h, 1);
        }
    }
}

/* One row of weights against `nt` vectors (each `stride` blocks after the other). */
static inline __attribute__((always_inline)) void row_q4(const Q4K *w, const Q8 *y, int blocks, int stride, int nt, float *out)
{
    const __m256i m4 = _mm256_set1_epi8(15);
    __m256 acc[4];
    __m128 accm[4];
    for (int t = 0; t < nt; t++) { acc[t] = _mm256_setzero_ps(); accm[t] = _mm_setzero_ps(); }
    for (int b = 0; b < blocks; b++, w++) {
        u32 s[4];
        __builtin_memcpy(s, w->scales, 12); /* a call to memcpy here would cost more than the sums */
        s[3] = ((s[2] >> 4) & 0x0f0f0f0f) | (((s[1] >> 6) & 0x03030303) << 4);
        u32 aux = s[1] & 0x3f3f3f3f;
        s[1] = (s[2] & 0x0f0f0f0f) | (((s[0] >> 6) & 0x03030303) << 4);
        s[2] = aux;
        s[0] &= 0x3f3f3f3f;
        __m256i ms = _mm256_cvtepu8_epi16(_mm_loadu_si128((const __m128i *)s));
        __m128i mins = _mm256_extracti128_si256(ms, 1);
        __m256i sc = _mm256_broadcastsi128_si256(_mm256_castsi256_si128(ms));
        float d = half(w->d), dm = half(w->dmin);
        __m256i sum[4];
        for (int t = 0; t < nt; t++) {
            const Q8 *q = y + t * stride + b;
            sum[t] = _mm256_setzero_si256();
            __m128i q8s = _mm_hadd_epi16(_mm_loadu_si128((const __m128i *)q->sums), _mm_loadu_si128((const __m128i *)(q->sums + 8)));
            accm[t] = _mm_fnmadd_ps(_mm_set1_ps(dm * q->d), _mm_cvtepi32_ps(_mm_madd_epi16(mins, q8s)), accm[t]);
        }
        for (int j = 0; j < 4; j++) {
            __m256i bits = _mm256_loadu_si256((const __m256i *)(w->qs + j * 32));
            __m256i lo = _mm256_and_si256(bits, m4), hi = _mm256_and_si256(_mm256_srli_epi16(bits, 4), m4);
            __m256i sl = _mm256_shuffle_epi8(sc, _mm256_set1_epi16((short)(0x0100 + j * 0x0404)));
            __m256i sh = _mm256_shuffle_epi8(sc, _mm256_set1_epi16((short)(0x0302 + j * 0x0404)));
            for (int t = 0; t < nt; t++) {
                const i8 *q = y[t * stride + b].q + j * 64;
                __m256i pl = _mm256_madd_epi16(sl, _mm256_maddubs_epi16(lo, _mm256_loadu_si256((const __m256i *)q)));
                __m256i ph = _mm256_madd_epi16(sh, _mm256_maddubs_epi16(hi, _mm256_loadu_si256((const __m256i *)(q + 32))));
                sum[t] = _mm256_add_epi32(sum[t], _mm256_add_epi32(pl, ph));
            }
        }
        for (int t = 0; t < nt; t++)
            acc[t] = _mm256_fmadd_ps(_mm256_set1_ps(d * y[t * stride + b].d), _mm256_cvtepi32_ps(sum[t]), acc[t]);
    }
    for (int t = 0; t < nt; t++) {
        __m128 m = _mm_add_ps(accm[t], _mm_movehl_ps(accm[t], accm[t]));
        out[t] = hsum8(acc[t]) + _mm_cvtss_f32(_mm_add_ss(m, _mm_movehdup_ps(m)));
    }
}

static inline __attribute__((always_inline)) void row_q6(const Q6K *w, const Q8 *y, int blocks, int stride, int nt, float *out)
{
    const __m256i m4 = _mm256_set1_epi8(15), m2 = _mm256_set1_epi8(3);
    __m256 acc[4];
    for (int t = 0; t < nt; t++) acc[t] = _mm256_setzero_ps();
    for (int b = 0; b < blocks; b++, w++) {
        float d = half(w->d);
        __m256i sc = _mm256_cvtepi8_epi16(_mm_loadu_si128((const __m128i *)w->scales));
        __m256i sum[4];
        for (int t = 0; t < nt; t++) {
            /* the weights are stored + 32 */
            __m256i m = _mm256_madd_epi16(sc, _mm256_loadu_si256((const __m256i *)y[t * stride + b].sums));
            sum[t] = _mm256_sub_epi32(_mm256_setzero_si256(), _mm256_slli_epi32(m, 5));
        }
        for (int j = 0; j < 2; j++) {
            __m256i a = _mm256_loadu_si256((const __m256i *)(w->ql + j * 64));
            __m256i c = _mm256_loadu_si256((const __m256i *)(w->ql + j * 64 + 32));
            __m256i h = _mm256_loadu_si256((const __m256i *)(w->qh + j * 32));
            __m256i q[4] = {
                _mm256_or_si256(_mm256_and_si256(a, m4), _mm256_slli_epi16(_mm256_and_si256(h, m2), 4)),
                _mm256_or_si256(_mm256_and_si256(c, m4), _mm256_slli_epi16(_mm256_and_si256(_mm256_srli_epi16(h, 2), m2), 4)),
                _mm256_or_si256(_mm256_and_si256(_mm256_srli_epi16(a, 4), m4), _mm256_slli_epi16(_mm256_and_si256(_mm256_srli_epi16(h, 4), m2), 4)),
                _mm256_or_si256(_mm256_and_si256(_mm256_srli_epi16(c, 4), m4), _mm256_slli_epi16(_mm256_and_si256(_mm256_srli_epi16(h, 6), m2), 4)),
            };
            for (int k = 0; k < 4; k++) {
                const i8 *s = w->scales + j * 8 + k * 2;
                __m256i sk = _mm256_set_m128i(_mm_set1_epi16(s[1]), _mm_set1_epi16(s[0]));
                for (int t = 0; t < nt; t++) {
                    __m256i p = _mm256_maddubs_epi16(q[k], _mm256_loadu_si256((const __m256i *)(y[t * stride + b].q + j * 128 + k * 32)));
                    sum[t] = _mm256_add_epi32(sum[t], _mm256_madd_epi16(sk, p));
                }
            }
        }
        for (int t = 0; t < nt; t++)
            acc[t] = _mm256_fmadd_ps(_mm256_set1_ps(d * y[t * stride + b].d), _mm256_cvtepi32_ps(sum[t]), acc[t]);
    }
    for (int t = 0; t < nt; t++) out[t] = hsum8(acc[t]);
}

static inline __attribute__((always_inline)) void row_q8(const Q80 *w, const Q8 *y, int blocks, int stride, int nt, float *out)
{
    const __m256i one = _mm256_set1_epi16(1);
    __m256 acc[4];
    for (int t = 0; t < nt; t++) acc[t] = _mm256_setzero_ps();
    for (int b = 0; b < blocks; b++) {
        for (int j = 0; j < QK / 32; j++, w++) {
            float d = half(w->d);
            __m256i v = _mm256_loadu_si256((const __m256i *)w->q), u = _mm256_abs_epi8(v);
            for (int t = 0; t < nt; t++) {
                const Q8 *q = y + t * stride + b;
                /* |w| * (q with the sign of w): at most 2 * 128 * 127, which fits in 16 bits */
                __m256i p = _mm256_maddubs_epi16(u, _mm256_sign_epi8(_mm256_loadu_si256((const __m256i *)(q->q + j * 32)), v));
                acc[t] = _mm256_fmadd_ps(_mm256_set1_ps(d * q->d), _mm256_cvtepi32_ps(_mm256_madd_epi16(p, one)), acc[t]);
            }
        }
    }
    for (int t = 0; t < nt; t++) out[t] = hsum8(acc[t]);
}

static inline __attribute__((always_inline)) void row_any(u32 type, const u8 *w, const Q8 *y, int blocks, int stride, int nt, float *out)
{
    if (type == T_Q4_K) row_q4((const Q4K *)w, y, blocks, stride, nt, out);
    else if (type == T_Q6_K) row_q6((const Q6K *)w, y, blocks, stride, nt, out);
    else row_q8((const Q80 *)w, y, blocks, stride, nt, out);
}

/* Rows [r0, r1) of m times n vectors: out[t * out_stride + row]. */
static void mat_rows(const Mat *m, const Q8 *y, int stride, int n, int r0, int r1, float *out, int out_stride)
{
    int blocks = m->cols / QK;
    float r[4];
    for (int i = r0; i < r1; i++) {
        const u8 *w = m->data + (u64)i * m->row_bytes;
        int t = 0;
        for (; t + 4 <= n; t += 4) {
            row_any(m->type, w, y + t * stride, blocks, stride, 4, r);
            for (int k = 0; k < 4; k++) out[(t + k) * out_stride + i] = r[k];
        }
        for (; t < n; t++) {
            row_any(m->type, w, y + t * stride, blocks, stride, 1, r);
            out[t * out_stride + i] = r[0];
        }
    }
}

/* One row as floats (the embedding of a token). */
static void row_floats(const Mat *m, int row, float *out)
{
    const u8 *w = m->data + (u64)row * m->row_bytes;
    for (int b = 0; b < m->cols / QK; b++, out += QK) {
        if (m->type == T_Q4_K) {
            const Q4K *q = (const Q4K *)w + b;
            const u8 *s = q->scales;
            float d = half(q->d), dm = half(q->dmin);
            for (int j = 0; j < 8; j++) {
                int sc, mn;
                if (j < 4) { sc = s[j] & 63; mn = s[j + 4] & 63; }
                else { sc = (s[j + 4] & 15) | ((s[j - 4] >> 6) << 4); mn = (s[j + 4] >> 4) | ((s[j] >> 6) << 4); }
                for (int k = 0; k < 32; k++) {
                    u8 v = q->qs[(j / 2) * 32 + k];
                    out[j * 32 + k] = d * sc * ((j & 1) ? v >> 4 : v & 15) - dm * mn;
                }
            }
        } else if (m->type == T_Q8_0) {
            const Q80 *q = (const Q80 *)w + b * (QK / 32);
            for (int i = 0; i < QK; i++) out[i] = half(q[i / 32].d) * q[i / 32].q[i % 32];
        } else {
            const Q6K *q = (const Q6K *)w + b;
            float d = half(q->d);
            for (int i = 0; i < QK; i++) {
                int g = i / 128, k = (i % 128) / 32, l = i % 32;
                int lo = q->ql[g * 64 + (k & 1) * 32 + l];
                lo = k >= 2 ? lo >> 4 : lo & 15;
                int hi = (q->qh[g * 32 + l] >> (k * 2)) & 3;
                out[i] = d * q->scales[i / 16] * ((lo | hi << 4) - 32);
            }
        }
    }
}

static void rmsnorm(float *out, const float *x, const float *w, int n, float eps)
{
    __m256 s = _mm256_setzero_ps();
    for (int i = 0; i < n; i += 8) { __m256 v = _mm256_loadu_ps(x + i); s = _mm256_fmadd_ps(v, v, s); }
    float m = hsum8(s) / (float)n + eps;
    __m256 k = _mm256_set1_ps(1.0f / _mm_cvtss_f32(_mm_sqrt_ss(_mm_set_ss(m))));
    for (int i = 0; i < n; i += 8)
        _mm256_storeu_ps(out + i, _mm256_mul_ps(_mm256_mul_ps(_mm256_loadu_ps(x + i), k), _mm256_loadu_ps(w + i)));
}

static void vadd(float *a, const float *b, int n)
{
    for (int i = 0; i < n; i += 8) _mm256_storeu_ps(a + i, _mm256_add_ps(_mm256_loadu_ps(a + i), _mm256_loadu_ps(b + i)));
}

/* Rotary position: pairs (i, i + dim/2). */
static void rotate(float *v, const float *cs, int dim)
{
    int hd = dim / 2;
    const float *sn = cs + hd;
    for (int i = 0; i < hd; i += 8) {
        __m256 a = _mm256_loadu_ps(v + i), b = _mm256_loadu_ps(v + hd + i), c = _mm256_loadu_ps(cs + i), s = _mm256_loadu_ps(sn + i);
        _mm256_storeu_ps(v + i, _mm256_fmsub_ps(a, c, _mm256_mul_ps(b, s)));
        _mm256_storeu_ps(v + hd + i, _mm256_fmadd_ps(a, s, _mm256_mul_ps(b, c)));
    }
}

static void to_half(u16 *out, const float *x, int n)
{
    for (int i = 0; i < n; i += 8) _mm_storeu_si128((__m128i *)(out + i), _mm256_cvtps_ph(_mm256_loadu_ps(x + i), 0));
}

/* One head of attention for one token: positions 0..np. */
static void attend(const float *q, const u16 *k, const u16 *v, int np, int dim, float scale, float *att, float *out)
{
    float mx = -1e30f;
    for (int p = 0; p < np; p++) {
        const u16 *kp = k + (size_t)p * dim;
        __m256 a = _mm256_setzero_ps(), b = a;
        for (int i = 0; i < dim; i += 16) {
            a = _mm256_fmadd_ps(_mm256_loadu_ps(q + i), _mm256_cvtph_ps(_mm_loadu_si128((const __m128i *)(kp + i))), a);
            b = _mm256_fmadd_ps(_mm256_loadu_ps(q + i + 8), _mm256_cvtph_ps(_mm_loadu_si128((const __m128i *)(kp + i + 8))), b);
        }
        float s = hsum8(_mm256_add_ps(a, b)) * scale;
        att[p] = s;
        if (s > mx) mx = s;
    }
    int np8 = (np + 7) & ~7;
    for (int p = np; p < np8; p++) att[p] = -1e30f;
    __m256 vm = _mm256_set1_ps(mx), sum = _mm256_setzero_ps();
    for (int p = 0; p < np8; p += 8) {
        __m256 e = vexp(_mm256_sub_ps(_mm256_loadu_ps(att + p), vm));
        _mm256_storeu_ps(att + p, e);
        sum = _mm256_add_ps(sum, e);
    }
    float inv = 1.0f / hsum8(sum);
    memset(out, 0, dim * 4);
    for (int p = 0; p < np; p++) {
        float w = att[p] * inv;
        if (w < 1e-7f) continue;
        __m256 vw = _mm256_set1_ps(w);
        const u16 *vp = v + (size_t)p * dim;
        for (int i = 0; i < dim; i += 8)
            _mm256_storeu_ps(out + i, _mm256_fmadd_ps(vw, _mm256_cvtph_ps(_mm_loadu_si128((const __m128i *)(vp + i))), _mm256_loadu_ps(out + i)));
    }
}

/* ───────────────────────────── threads ───────────────────────────── */

static inline void relax(int *spins)
{
    if (++*spins < 4000) _mm_pause();
    else { *spins = 0; orbyt_aero_yield(); }
}

/* Waits for everybody; the counter of pieces starts again for the next step. */
static void barrier(Aero *a)
{
    if (a->n_threads == 1) { a->next = 0; return; }
    i32 e = __atomic_load_n(&a->epoch, __ATOMIC_ACQUIRE);
    if (__atomic_add_fetch(&a->arrived, 1, __ATOMIC_ACQ_REL) == a->n_threads) {
        __atomic_store_n(&a->arrived, 0, __ATOMIC_RELAXED);
        __atomic_store_n(&a->next, 0, __ATOMIC_RELAXED);
        __atomic_store_n(&a->epoch, e + 1, __ATOMIC_RELEASE);
        return;
    }
    int spins = 0;
    while (__atomic_load_n(&a->epoch, __ATOMIC_ACQUIRE) == e) relax(&spins);
}

/* The next piece of `step` out of `total`; false when there are none left. */
static inline int take(Aero *a, int total, int step, int *from, int *to)
{
    int i = __atomic_fetch_add(&a->next, step, __ATOMIC_RELAXED);
    if (i >= total) return 0;
    *from = i;
    *to = i + step < total ? i + step : total;
    return 1;
}

/* Several matrices over the same vectors, as one list of rows. */
static void matmul(Aero *a, const Mat *const *m, float *const *out, int nm, const Q8 *y, int stride, int n)
{
    int total = 0;
    for (int i = 0; i < nm; i++) total += m[i]->rows;
    /* Small enough to even out, big enough not to fight over the counter. */
    int step = total / (a->n_threads * 12);
    step = step < 16 ? 16 : (step + 15) & ~15;
    int f, t;
    while (take(a, total, step, &f, &t)) {
        int base = 0;
        for (int i = 0; i < nm; i++) {
            int lo = f - base, hi = t - base, r = m[i]->rows;
            if (lo < 0) lo = 0;
            if (hi > r) hi = r;
            if (lo < hi) mat_rows(m[i], y, stride, n, lo, hi, out[i], r);
            base += r;
        }
    }
    barrier(a);
}

static void forward(Aero *a, int me)
{
    const int n = a->n, ne = a->n_embd, nf = a->n_ff, nh = a->n_head, nk = a->n_kv, hd = a->head_dim;
    const int sa = (ne > nh * hd ? ne : nh * hd) / QK; /* stride of q8a, in blocks */
    const float scale = 1.0f / _mm_cvtss_f32(_mm_sqrt_ss(_mm_set_ss((float)hd)));
    int f, t;
    while (take(a, n, 1, &f, &t)) row_floats(&a->embd, a->in[f], a->x + f * ne);
    barrier(a);
    for (int l = 0; l < a->n_layer; l++) {
        const Layer *L = &a->layers[l];
        const size_t kv0 = (size_t)l * nk * a->n_ctx * hd;
        while (take(a, n, 1, &f, &t)) {
            float *h = a->h + f * ne;
            rmsnorm(h, a->x + f * ne, L->attn_norm, ne, a->eps);
            quantize(h, a->q8a + f * sa, ne);
        }
        barrier(a);
        {
            const Mat *m[3] = { &L->q, &L->k, &L->v };
            float *o[3] = { a->qv, a->kv, a->vv };
            matmul(a, m, o, 3, a->q8a, sa, n);
        }
        while (take(a, nk, 1, &f, &t)) {
            for (int i = 0; i < n; i++) {
                float *k = a->kv + (i * nk + f) * hd;
                size_t at = kv0 + ((size_t)f * a->n_ctx + a->pos + i) * hd;
                rmsnorm(k, k, L->k_norm, hd, a->eps);
                rotate(k, a->rope + (size_t)(a->pos + i) * hd, hd);
                to_half(a->kc + at, k, hd);
                to_half(a->vc + at, a->vv + (i * nk + f) * hd, hd);
            }
        }
        barrier(a);
        while (take(a, nh, 1, &f, &t)) {
            size_t at = kv0 + (size_t)(f / (nh / nk)) * a->n_ctx * hd;
            for (int i = 0; i < n; i++) {
                float *q = a->qv + (i * nh + f) * hd;
                rmsnorm(q, q, L->q_norm, hd, a->eps);
                rotate(q, a->rope + (size_t)(a->pos + i) * hd, hd);
                attend(q, a->kc + at, a->vc + at, a->pos + i + 1, hd, scale, a->att[me], a->z + (i * nh + f) * hd);
            }
        }
        barrier(a);
        while (take(a, n, 1, &f, &t)) quantize(a->z + f * nh * hd, a->q8a + f * sa, nh * hd);
        barrier(a);
        {
            const Mat *m[1] = { &L->o };
            float *o[1] = { a->h };
            matmul(a, m, o, 1, a->q8a, sa, n);
        }
        while (take(a, n, 1, &f, &t)) {
            float *x = a->x + f * ne, *h = a->h + f * ne;
            vadd(x, h, ne);
            rmsnorm(h, x, L->ffn_norm, ne, a->eps);
            quantize(h, a->q8a + f * sa, ne);
        }
        barrier(a);
        {
            const Mat *m[2] = { &L->gate, &L->up };
            float *o[2] = { a->g, a->u };
            matmul(a, m, o, 2, a->q8a, sa, n);
        }
        while (take(a, n * (nf / QK), 8, &f, &t)) {
            for (int b = f; b < t; b++) {
                float *g = a->g + b * QK, *u = a->u + b * QK;
                for (int i = 0; i < QK; i += 8) {
                    __m256 v = _mm256_loadu_ps(g + i);
                    __m256 s = _mm256_div_ps(v, _mm256_add_ps(_mm256_set1_ps(1.0f), vexp(_mm256_sub_ps(_mm256_setzero_ps(), v))));
                    _mm256_storeu_ps(u + i, _mm256_mul_ps(s, _mm256_loadu_ps(u + i)));
                }
                quantize(u, a->q8b + b, QK);
            }
        }
        barrier(a);
        {
            const Mat *m[1] = { &L->down };
            float *o[1] = { a->h };
            matmul(a, m, o, 1, a->q8b, nf / QK, n);
        }
        while (take(a, n, 1, &f, &t)) vadd(a->x + f * ne, a->h + f * ne, ne);
        barrier(a);
    }
    if (a->want_logits) {
        if (me == 0) {
            rmsnorm(a->h, a->x + (n - 1) * ne, a->out_norm, ne, a->eps);
            quantize(a->h, a->q8a, ne);
        }
        barrier(a);
        const Mat *m[1] = { &a->out };
        float *o[1] = { a->logits };
        matmul(a, m, o, 1, a->q8a, sa, 1);
    }
}

/* Evaluates `n` tokens at position `pos`. 0 if fine, -1 cancelled, -2 no room. */
i64 aero_eval(Aero *a, const i32 *tokens, i64 n, i64 pos, i64 want_logits)
{
    if (pos < 0 || n < 0 || pos + n > a->n_ctx) return -2;
    for (i64 i = 0; i < n; i++) if (tokens[i] < 0 || tokens[i] >= a->n_vocab) return -3;
    while (n > 0) {
        i32 k = n > BATCH ? BATCH : (i32)n;
        /* Between batches only: everybody must agree on where to leave. */
        if (__atomic_load_n(&a->cancel, __ATOMIC_ACQUIRE)) return -1;
        a->in = tokens; a->n = k; a->pos = (i32)pos; a->want_logits = want_logits && k == n;
        a->next = 0;
        __atomic_add_fetch(&a->job, 1, __ATOMIC_RELEASE);
        forward(a, 0);
        barrier(a); /* nobody is still inside */
        tokens += k; n -= k; pos += k;
    }
    return 0;
}

/* Body of helper thread `me` (1..). Returns after `aero_stop`. */
void aero_worker(Aero *a, i64 me, i64 seen)
{
    i32 job = (i32)seen;
    int spins = 0;
    for (;;) {
        i32 j = __atomic_load_n(&a->job, __ATOMIC_ACQUIRE);
        if (j != job) {
            job = j;
            spins = 0;
            forward(a, (int)me);
            barrier(a);
        } else if (__atomic_load_n(&a->stop, __ATOMIC_ACQUIRE)) {
            return;
        } else relax(&spins);
    }
}

/* A new team of `threads`; returns what the helpers must be given as `seen`. */
i64 aero_team(Aero *a, i64 threads)
{
    a->n_threads = threads < 1 ? 1 : threads > MAX_THREADS ? MAX_THREADS : (i32)threads;
    a->next = a->arrived = a->cancel = 0;
    __atomic_store_n(&a->stop, 0, __ATOMIC_RELEASE);
    return a->job;
}

/* Ends the team (from the thread that calls aero_eval). */
void aero_stop(Aero *a) { __atomic_store_n(&a->stop, 1, __ATOMIC_RELEASE); }

/* ───────────────────────────── sampling ───────────────────────────── */

static u32 rnd(Aero *a)
{
    a->rng ^= a->rng << 13; a->rng ^= a->rng >> 7; a->rng ^= a->rng << 17;
    return (u32)(a->rng >> 32);
}

/* Picks the next token. `temp`, `top_p` and `penalty` in thousandths; `recent` are the last
 * tokens, which get less likely with a penalty over 1000. */
i64 aero_sample(Aero *a, i64 temp, i64 top_k, i64 top_p, i64 penalty, const i32 *recent, i64 nrecent, u64 seed)
{
    if (seed) a->rng = seed;
    if (!a->rng) a->rng = 0x9E3779B97F4A7C15ull;
    float *l = a->logits, pen = penalty / 1000.0f;
    if (penalty > 1000)
        for (i64 i = 0; i < nrecent; i++) {
            i32 t = recent[i];
            int again = 0;
            for (i64 j = 0; j < i; j++) again |= recent[j] == t;
            if (!again) l[t] = l[t] > 0 ? l[t] / pen : l[t] * pen;
        }
    if (top_k > 64) top_k = 64;
    if (temp <= 0 || top_k < 1) top_k = 1;
    float v[64]; i32 id[64]; int n = 0;
    for (i32 i = 0; i < a->n_vocab; i++) {
        /* Nobody here answers tool calls and the like: only plain text and the two endings. */
        if (a->tok_type[i] != 1 && i != a->im_end && i != a->eot) continue;
        if (n == top_k && l[i] <= v[n - 1]) continue;
        int p = n < top_k ? n++ : n - 1;
        while (p > 0 && v[p - 1] < l[i]) { v[p] = v[p - 1]; id[p] = id[p - 1]; p--; }
        v[p] = l[i]; id[p] = i;
    }
    if (n == 1) return id[0];
    float sum = 0, T = temp / 1000.0f, pr[64];
    for (int i = 0; i < n; i++) sum += pr[i] = exp1((v[i] - v[0]) / T);
    float keep = 0, lim = sum * (top_p / 1000.0f);
    int m = 0;
    while (m < n) { keep += pr[m++]; if (keep >= lim) break; }
    float r = (float)(rnd(a) >> 8) / 16777216.0f * keep;
    for (int i = 0; i < m; i++) { if (r < pr[i]) return id[i]; r -= pr[i]; }
    return id[0];
}

/* ───────────────────────────── tokenizer ───────────────────────────── */

static u32 hash_bytes(const char *s, u32 n)
{
    u64 h = 0xcbf29ce484222325ull;
    for (u32 i = 0; i < n; i++) h = (h ^ (u8)s[i]) * 0x100000001b3ull;
    return (u32)(h ^ (h >> 32));
}

static i32 tok_find(const Aero *a, const char *s, u32 n)
{
    for (u32 i = hash_bytes(s, n) & a->tok_mask;; i = (i + 1) & a->tok_mask) {
        u32 e = a->tok_hash[i];
        if (!e) return -1;
        if (a->tok[e - 1].len == n && !memcmp(a->tok[e - 1].s, s, n)) return (i32)e - 1;
    }
}

static u32 pair_hash(u32 x, u32 y) { u64 h = ((u64)x << 32 | y) * 0x9E3779B97F4A7C15ull; return (u32)(h >> 32); }

static const struct Merge *merge_find(const Aero *a, u32 x, u32 y)
{
    for (u32 i = pair_hash(x, y) & a->merge_mask;; i = (i + 1) & a->merge_mask) {
        const struct Merge *m = &a->merges[i];
        if (!m->id) return 0;
        if (m->a == x && m->b == y) return m;
    }
}

/* GPT-2's printable stand-in of each byte. */
static u32 byte_to_cp(u32 b)
{
    if ((b >= 33 && b <= 126) || (b >= 161 && b <= 172) || (b >= 174 && b <= 255)) return b;
    if (b <= 32) return 256 + b;
    if (b <= 160) return 256 + 33 + (b - 127);
    return 256 + 33 + 34; /* 173 */
}

static i32 cp_to_byte(u32 c)
{
    if (c < 256) return (i32)c;
    if (c <= 256 + 32) return (i32)c - 256;
    if (c <= 256 + 66) return (i32)c - 256 - 33 + 127;
    return c == 256 + 67 ? 173 : -1;
}

static u32 put_utf8(char *o, u32 c)
{
    if (c < 0x80) { o[0] = (char)c; return 1; }
    if (c < 0x800) { o[0] = (char)(0xC0 | c >> 6); o[1] = (char)(0x80 | (c & 63)); return 2; }
    o[0] = (char)(0xE0 | c >> 12); o[1] = (char)(0x80 | (c >> 6 & 63)); o[2] = (char)(0x80 | (c & 63));
    return 3;
}

static u32 get_utf8(const u8 *s, i64 n, u32 *c)
{
    if (s[0] < 0x80 || n < 2) { *c = s[0]; return 1; }
    if ((s[0] & 0xE0) == 0xC0) { *c = (s[0] & 31) << 6 | (s[1] & 63); return 2; }
    if ((s[0] & 0xF0) == 0xE0 && n >= 3) { *c = (s[0] & 15) << 12 | (s[1] & 63) << 6 | (s[2] & 63); return 3; }
    if ((s[0] & 0xF8) == 0xF0 && n >= 4) { *c = (s[0] & 7) << 18 | (s[1] & 63) << 12 | (s[2] & 63) << 6 | (s[3] & 63); return 4; }
    *c = 0xFFFD;
    return 1;
}

enum { C_LETTER, C_DIGIT, C_SPACE, C_NEWLINE, C_OTHER };

static int cp_class(u32 c)
{
    if (c < 128) {
        if ((c | 32) >= 'a' && (c | 32) <= 'z') return C_LETTER;
        if (c >= '0' && c <= '9') return C_DIGIT;
        if (c == '\n' || c == '\r') return C_NEWLINE;
        return c == ' ' || c == '\t' || c == 11 || c == 12 ? C_SPACE : C_OTHER;
    }
    if (c < 0xC0) {
        if (c == 0x85 || c == 0xA0) return C_SPACE;
        if (c == 0xAA || c == 0xB5 || c == 0xBA) return C_LETTER;
        return c == 0xB2 || c == 0xB3 || c == 0xB9 || (c >= 0xBC && c <= 0xBE) ? C_DIGIT : C_OTHER;
    }
    if (c == 0xD7 || c == 0xF7) return C_OTHER;
    if (c >= 0x300 && c < 0x370) return C_OTHER; /* combining marks */
    if ((c >= 0x2000 && c <= 0x200A) || c == 0x2028 || c == 0x2029 || c == 0x202F || c == 0x205F || c == 0x3000) return C_SPACE;
    if (c >= 0x660 && c <= 0x669) return C_DIGIT;
    if ((c >= 0x2070 && c <= 0x2079) || (c >= 0x2080 && c <= 0x2089) || (c >= 0x2150 && c <= 0x218B) || (c >= 0x2460 && c <= 0x249B)) return C_DIGIT;
    if (c >= 0x2000 && c < 0x2C00) return C_OTHER;
    if (c >= 0x3001 && c <= 0x3020) return C_OTHER;
    if (c >= 0xFF10 && c <= 0xFF19) return C_DIGIT;
    if ((c >= 0xFF00 && c <= 0xFF20) || (c >= 0xE000 && c <= 0xF8FF) || (c >= 0xFE00 && c <= 0xFE6F) || c >= 0xFFF0 && c <= 0xFFFF) return C_OTHER;
    if (c >= 0x1F000 && c < 0x1FC00) return C_OTHER;
    return C_LETTER;
}

typedef struct { const u8 *s; i64 n; } Text;
static int class_at(const Text *t, i64 i, u32 *len)
{
    if (i >= t->n) { *len = 0; return -1; }
    u32 c; *len = get_utf8(t->s + i, t->n - i, &c);
    return cp_class(c);
}

/* End of the word that starts at `i` (qwen2's pre-tokenizer rules, in order). */
static i64 next_word(const Text *t, i64 i)
{
    const u8 *s = t->s; i64 n = t->n;
    u32 l, l2; int c = class_at(t, i, &l), c2;
    if (s[i] == '\'' && i + 1 < n) {
        u8 a = s[i + 1] | 32, b = i + 2 < n ? s[i + 2] | 32 : 0;
        if (a == 's' || a == 't' || a == 'm' || a == 'd') return i + 2;
        if ((a == 'r' && b == 'e') || (a == 'v' && b == 'e') || (a == 'l' && b == 'l')) return i + 3;
    }
    /* [^\r\n\p{L}\p{N}]?\p{L}+ */
    c2 = class_at(t, i + l, &l2);
    if (c == C_LETTER || ((c == C_SPACE || c == C_OTHER) && c2 == C_LETTER)) {
        i64 e = i + l;
        while (class_at(t, e, &l) == C_LETTER) e += l;
        return e;
    }
    if (c == C_DIGIT) return i + l;
    /*  ?[^\s\p{L}\p{N}]+[\r\n]* */
    if (c == C_OTHER || (s[i] == ' ' && c2 == C_OTHER)) {
        i64 e = i + l;
        while (class_at(t, e, &l) == C_OTHER) e += l;
        while (class_at(t, e, &l) == C_NEWLINE) e += l;
        return e;
    }
    /* \s*[\r\n]+ | \s+(?!\S) | \s+ */
    i64 e = i, nl = -1, last = i;
    while ((c = class_at(t, e, &l)) == C_SPACE || c == C_NEWLINE) {
        last = e;
        e += l;
        if (c == C_NEWLINE) nl = e;
    }
    if (nl > 0) return nl;
    if (e < n && last > i) return last; /* leave one for the next word */
    return e;
}

#define MAX_WORD 512
static i64 bpe(const Aero *a, const u8 *s, i64 n, i32 *out, i64 max)
{
    u32 id[MAX_WORD];
    i64 k = 0;
    for (; k < n && k < MAX_WORD; k++) id[k] = a->byte_id[s[k]];
    while (k > 1) {
        u32 best = ~0u, at = 0, to = 0;
        for (i64 i = 0; i + 1 < k; i++) {
            const struct Merge *m = merge_find(a, id[i], id[i + 1]);
            if (m && m->rank < best) { best = m->rank; at = (u32)i; to = m->id; }
        }
        if (best == ~0u) break;
        id[at] = to;
        for (i64 i = at + 1; i + 1 < k; i++) id[i] = id[i + 1];
        k--;
    }
    if (k > max) return -1;
    for (i64 i = 0; i < k; i++) out[i] = (i32)id[i];
    return k;
}

/* Plain text to tokens (special tokens in it are treated as text). -1 if they do not fit. */
i64 aero_tokenize(const Aero *a, const u8 *text, i64 n, i32 *out, i64 max)
{
    Text t = { text, n };
    i64 k = 0;
    for (i64 i = 0; i < n;) {
        i64 e = next_word(&t, i);
        if (e <= i) e = i + 1;
        for (i64 p = i; p < e; p += MAX_WORD) {
            i64 r = bpe(a, text + p, e - p < MAX_WORD ? e - p : MAX_WORD, out + k, max - k);
            if (r < 0) return -1;
            k += r;
        }
        i = e;
    }
    return k;
}

/* Bytes of a token (at most `max`); 0 for special tokens. */
i64 aero_piece(const Aero *a, i64 id, u8 *out, i64 max)
{
    if (id < 0 || id >= a->n_vocab || a->tok_type[id] == 3) return 0;
    const u8 *s = (const u8 *)a->tok[id].s;
    i64 n = a->tok[id].len, k = 0;
    for (i64 i = 0; i < n && k < max;) {
        u32 c; i += get_utf8(s + i, n - i, &c);
        i32 b = cp_to_byte(c);
        if (b >= 0) out[k++] = (u8)b;
    }
    return k;
}

/* The next token will not be `id`. */
void aero_ban(Aero *a, i64 id)
{
    if (id >= 0 && id < a->n_vocab) a->logits[id] = -1e9f;
}

/* 0 <|im_start|>, 1 <|im_end|>, 2 <|endoftext|>, 3 context size, 4 vocabulary size,
 * 5 <think>, 6 </think> (-1 if it has none) */
i64 aero_info(const Aero *a, i64 what)
{
    switch (what) {
    case 0: return a->im_start;
    case 1: return a->im_end;
    case 2: return a->eot;
    case 3: return a->n_ctx;
    case 4: return a->n_vocab;
    case 5: return a->think;
    case 6: return a->unthink;
    }
    return -1;
}

void aero_cancel(Aero *a)
{
    __atomic_store_n(&a->cancel, 1, __ATOMIC_RELEASE);
}

/* ───────────────────────────── loading ───────────────────────────── */

typedef struct { const u8 *p, *end; int bad; } Rd;

static const u8 *skip(Rd *r, u64 n)
{
    if (r->bad || n > (u64)(r->end - r->p)) { r->bad = 1; return r->end - 8; }
    const u8 *p = r->p; r->p += n; return p;
}
static u32 r32(Rd *r) { u32 v = 0; const u8 *p = skip(r, 4); if (!r->bad) memcpy(&v, p, 4); return v; }
static u64 r64(Rd *r) { u64 v = 0; const u8 *p = skip(r, 8); if (!r->bad) memcpy(&v, p, 8); return v; }
static Str rstr(Rd *r) { Str s; u64 n = r64(r); if (n > 1u << 30) r->bad = 1; s.s = (const char *)skip(r, n); s.len = r->bad ? 0 : (u32)n; return s; }
static int is(Str s, const char *z) { u32 n = 0; while (z[n]) n++; return s.len == n && !memcmp(s.s, z, n); }
static u32 type_size(u32 t) { static const u8 z[13] = { 1, 1, 2, 2, 4, 4, 4, 1, 0, 0, 8, 8, 8 }; return t < 13 ? z[t] : 0; }

typedef struct {
    u32 layers, embd, ff, heads, kv, key_len, vocab, merges;
    float base, eps;
    Rd toks, types, mrg;
    int arch;
} Meta;

static void read_meta(Rd *r, u64 nkv, Meta *m)
{
    for (u64 i = 0; i < nkv && !r->bad; i++) {
        Str k = rstr(r);
        u32 t = r32(r);
        if (t == 8) {
            Str v = rstr(r);
            if (is(k, "general.architecture")) m->arch = is(v, "qwen3");
        } else if (t == 9) {
            u32 et = r32(r); u64 n = r64(r);
            Rd at = *r;
            if (n > 1u << 24) { r->bad = 1; return; }
            if (is(k, "tokenizer.ggml.tokens")) { m->toks = at; m->vocab = (u32)n; if (et != 8) r->bad = 1; }
            else if (is(k, "tokenizer.ggml.token_type")) { m->types = at; if (type_size(et) != 4) r->bad = 1; }
            else if (is(k, "tokenizer.ggml.merges")) { m->mrg = at; m->merges = (u32)n; if (et != 8) r->bad = 1; }
            if (et == 8) for (u64 j = 0; j < n && !r->bad; j++) rstr(r);
            else if (type_size(et)) skip(r, n * type_size(et));
            else r->bad = 1;
        } else {
            u32 z = type_size(t);
            if (!z) { r->bad = 1; return; }
            const u8 *p = skip(r, z);
            u32 v = 0; float f = 0;
            if (r->bad) return;
            if (z == 4) { memcpy(&v, p, 4); memcpy(&f, p, 4); }
            if (is(k, "qwen3.block_count")) m->layers = v;
            else if (is(k, "qwen3.embedding_length")) m->embd = v;
            else if (is(k, "qwen3.feed_forward_length")) m->ff = v;
            else if (is(k, "qwen3.attention.head_count")) m->heads = v;
            else if (is(k, "qwen3.attention.head_count_kv")) m->kv = v;
            else if (is(k, "qwen3.attention.key_length")) m->key_len = v;
            else if (is(k, "qwen3.rope.freq_base")) m->base = f;
            else if (is(k, "qwen3.attention.layer_norm_rms_epsilon")) m->eps = f;
        }
    }
}

static u32 pow2_over(u32 n) { u32 p = 1; while (p < n) p <<= 1; return p; }

typedef struct { u8 *base; u64 used, size; } Arena;
static void *grab(Arena *a, u64 n)
{
    u64 at = (a->used + 63) & ~63ull;
    a->used = at + n;
    return a->base && a->used <= a->size ? a->base + at : 0;
}

static void lay_out(Aero *a, Arena *m)
{
    u64 kv = (u64)a->n_layer * a->n_kv * a->n_ctx * a->head_dim * 2, B = BATCH;
    u64 wide = a->n_embd > a->n_head * a->head_dim ? a->n_embd : a->n_head * a->head_dim;
    a->tok = grab(m, (u64)a->n_vocab * sizeof(Str));
    a->tok_type = grab(m, a->n_vocab);
    a->tok_hash = grab(m, ((u64)a->tok_mask + 1) * 4);
    a->merges = grab(m, ((u64)a->merge_mask + 1) * sizeof(struct Merge));
    a->rope = grab(m, (u64)a->n_ctx * a->head_dim * 4);
    a->x = grab(m, B * a->n_embd * 4);
    a->h = grab(m, B * a->n_embd * 4);
    a->qv = grab(m, B * a->n_head * a->head_dim * 4);
    a->z = grab(m, B * a->n_head * a->head_dim * 4);
    a->kv = grab(m, B * a->n_kv * a->head_dim * 4);
    a->vv = grab(m, B * a->n_kv * a->head_dim * 4);
    a->g = grab(m, B * a->n_ff * 4);
    a->u = grab(m, B * a->n_ff * 4);
    a->q8a = grab(m, B * (wide / QK) * sizeof(Q8));
    a->q8b = grab(m, B * (a->n_ff / QK) * sizeof(Q8));
    a->logits = grab(m, (u64)a->n_vocab * 4);
    for (int i = 0; i < MAX_THREADS; i++) a->att[i] = grab(m, ((u64)a->n_ctx + 16) * 4);
    a->kc = grab(m, kv);
    a->vc = grab(m, kv);
}

/* Prepares the engine over a whole GGUF file in memory, with everything it needs inside
 * `arena`. With arena == 0 it returns the bytes it would need instead. Otherwise returns the
 * address of the engine, or a negative error: -1 damaged, -2 another architecture, -3 a kind
 * of weights it does not know, -4 not enough memory. */
i64 aero_open(const u8 *gguf, u64 size, i64 n_ctx, u8 *arena, u64 arena_size)
{
    Rd r = { gguf, gguf + size, 0 };
    if (size < 64 || r32(&r) != 0x46554747 || r32(&r) < 2) return -1;
    u64 nt = r64(&r), nkv = r64(&r);
    Meta m;
    memset(&m, 0, sizeof m);
    read_meta(&r, nkv, &m);
    if (r.bad || nt > 100000) return -1;
    if (!m.arch) return -2;
    if (!m.layers || m.layers > MAX_LAYERS || !m.heads || !m.kv || m.heads % m.kv || !m.key_len || !m.vocab || !m.merges ||
        m.embd % QK || m.ff % QK || m.key_len % 16 || m.key_len > 1024 || (m.heads * m.key_len) % QK || !(m.base > 1) || !m.types.p)
        return -3;
    Arena mem = { arena, 0, arena_size };
    Aero local, *a = grab(&mem, sizeof(Aero));
    if (arena && !a) return -4;
    if (!arena) a = &local;
    memset(a, 0, sizeof *a);
    a->n_layer = m.layers; a->n_embd = m.embd; a->n_ff = m.ff; a->n_head = m.heads; a->n_kv = m.kv;
    a->head_dim = m.key_len; a->n_vocab = m.vocab; a->n_ctx = (i32)n_ctx; a->rope_base = m.base; a->eps = m.eps;
    a->tok_mask = pow2_over(m.vocab * 2) - 1;
    a->merge_mask = pow2_over(m.merges * 2) - 1;
    lay_out(a, &mem);
    if (!arena) return (i64)mem.used;
    if (mem.used > arena_size) return -4;

    /* tensors */
    Rd at = r;
    for (u64 i = 0; i < nt && !r.bad; i++) {
        rstr(&r);
        u32 nd = r32(&r);
        if (nd > 4) return -1;
        skip(&r, nd * 8 + 12);
    }
    if (r.bad) return -1;
    u64 data = ((u64)(r.p - gguf) + 31) & ~31ull;
    for (u64 i = 0; i < nt; i++) {
        Str name = rstr(&at);
        u32 nd = r32(&at);
        u64 dim[4] = { 1, 1, 1, 1 };
        for (u32 d = 0; d < nd; d++) dim[d] = r64(&at);
        u32 type = r32(&at);
        u64 off = r64(&at);
        if (dim[0] > 1u << 24 || dim[1] > 1u << 24 || dim[2] != 1 || dim[3] != 1 || off > size) return -1;
        Mat t = { gguf + data + off, type, (i32)dim[0], (i32)dim[1], 0 };
        t.row_bytes = type == T_F32 ? dim[0] * 4 : type == T_Q4_K ? dim[0] / QK * 144 : type == T_Q6_K ? dim[0] / QK * 210 : type == T_Q8_0 ? dim[0] / 32 * 34 : 0;
        if (!t.row_bytes) return -3;
        if (data + off + t.row_bytes * dim[1] > size) return -1;
        Mat *dst = 0; const float **vec = 0; i32 want_c = 0, want_r = 1;
        const i32 ne = a->n_embd, qd = a->n_head * a->head_dim, kd = a->n_kv * a->head_dim;
        if (is(name, "token_embd.weight")) { dst = &a->embd; want_c = ne; want_r = a->n_vocab; }
        else if (is(name, "output.weight")) { dst = &a->out; want_c = ne; want_r = a->n_vocab; }
        else if (is(name, "output_norm.weight")) { vec = &a->out_norm; want_c = ne; }
        else if (name.len > 6 && !memcmp(name.s, "blk.", 4)) {
            u32 l = 0, p = 4;
            while (p < name.len && name.s[p] >= '0' && name.s[p] <= '9') l = l * 10 + (name.s[p++] - '0');
            if (l >= (u32)a->n_layer) return -1;
            Layer *L = &a->layers[l];
            Str q = { name.s + p, name.len - p };
            if (is(q, ".attn_norm.weight")) { vec = &L->attn_norm; want_c = ne; }
            else if (is(q, ".ffn_norm.weight")) { vec = &L->ffn_norm; want_c = ne; }
            else if (is(q, ".attn_q_norm.weight")) { vec = &L->q_norm; want_c = a->head_dim; }
            else if (is(q, ".attn_k_norm.weight")) { vec = &L->k_norm; want_c = a->head_dim; }
            else if (is(q, ".attn_q.weight")) { dst = &L->q; want_c = ne; want_r = qd; }
            else if (is(q, ".attn_k.weight")) { dst = &L->k; want_c = ne; want_r = kd; }
            else if (is(q, ".attn_v.weight")) { dst = &L->v; want_c = ne; want_r = kd; }
            else if (is(q, ".attn_output.weight")) { dst = &L->o; want_c = qd; want_r = ne; }
            else if (is(q, ".ffn_gate.weight")) { dst = &L->gate; want_c = ne; want_r = a->n_ff; }
            else if (is(q, ".ffn_up.weight")) { dst = &L->up; want_c = ne; want_r = a->n_ff; }
            else if (is(q, ".ffn_down.weight")) { dst = &L->down; want_c = a->n_ff; want_r = ne; }
        }
        if (!dst && !vec) continue;
        if (t.cols != want_c || t.rows != want_r || (vec ? type != T_F32 : type == T_F32)) return -3;
        if (vec) *vec = (const float *)t.data; else *dst = t;
    }
    if (!a->out.data) a->out = a->embd;
    if (!a->embd.data || !a->out_norm) return -3;
    for (int l = 0; l < a->n_layer; l++) {
        Layer *L = &a->layers[l];
        if (!L->attn_norm || !L->ffn_norm || !L->q_norm || !L->k_norm || !L->q.data || !L->k.data || !L->v.data || !L->o.data ||
            !L->gate.data || !L->up.data || !L->down.data) return -3;
    }

    /* vocabulary */
    memset(a->tok_hash, 0, ((u64)a->tok_mask + 1) * 4);
    for (i32 i = 0; i < a->n_vocab; i++) {
        a->tok[i] = rstr(&m.toks);
        a->tok_type[i] = (u8)r32(&m.types);
        u32 h = hash_bytes(a->tok[i].s, a->tok[i].len) & a->tok_mask;
        while (a->tok_hash[h]) h = (h + 1) & a->tok_mask;
        a->tok_hash[h] = i + 1;
    }
    if (m.toks.bad || m.types.bad) return -1;
    for (u32 b = 0; b < 256; b++) {
        char s[4];
        i32 id = tok_find(a, s, put_utf8(s, byte_to_cp(b)));
        if (id < 0) return -1;
        a->byte_id[b] = id;
    }
    memset(a->merges, 0, ((u64)a->merge_mask + 1) * sizeof(struct Merge));
    for (u32 i = 0; i < m.merges; i++) {
        Str s = rstr(&m.mrg);
        char both[512];
        u32 sp = 1;
        while (sp < s.len && s.s[sp] != ' ') sp++;
        if (m.mrg.bad) return -1;
        if (sp + 1 >= s.len || s.len > sizeof both) continue;
        memcpy(both, s.s, sp);
        memcpy(both + sp, s.s + sp + 1, s.len - sp - 1);
        i32 x = tok_find(a, s.s, sp), y = tok_find(a, s.s + sp + 1, s.len - sp - 1), z = tok_find(a, both, s.len - 1);
        if (x < 0 || y < 0 || z <= 0) continue;
        u32 h = pair_hash(x, y) & a->merge_mask;
        while (a->merges[h].id) h = (h + 1) & a->merge_mask;
        a->merges[h] = (struct Merge){ x, y, i, z };
    }
    a->im_start = tok_find(a, "<|im_start|>", 12);
    a->think = tok_find(a, "<think>", 7);
    a->unthink = tok_find(a, "</think>", 8);
    a->im_end = tok_find(a, "<|im_end|>", 10);
    a->eot = tok_find(a, "<|endoftext|>", 13);
    if (a->im_start < 0 || a->im_end < 0) return -3;

    /* rotary positions */
    int hd = a->head_dim / 2;
    double lb = dlog(a->rope_base);
    for (int i = 0; i < hd; i++) {
        double fr = dexp(-lb * i / hd);
        for (int p = 0; p < a->n_ctx; p++) {
            double s, c;
            dsincos(p * fr, &s, &c);
            a->rope[(size_t)p * hd * 2 + i] = (float)c;
            a->rope[(size_t)p * hd * 2 + hd + i] = (float)s;
        }
    }
    a->n_threads = 1;
    return (i64)(uintptr_t)a;
}

/* ───────────────────────────── SHA-256 (to check the download) ───────────────────────────── */

static const u32 K256[64] = {
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be,
    0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa,
    0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85,
    0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3,
    0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f,
    0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2
};

__attribute__((target("sha,sse4.1"))) static void sha_hw(u32 *h, const u8 *p, u64 blocks)
{
    const __m128i swap = _mm_set_epi64x(0x0c0d0e0f08090a0bull, 0x0405060700010203ull);
    __m128i t = _mm_shuffle_epi32(_mm_loadu_si128((const __m128i *)h), 0xB1);
    __m128i s1 = _mm_shuffle_epi32(_mm_loadu_si128((const __m128i *)(h + 4)), 0x1B);
    __m128i s0 = _mm_alignr_epi8(t, s1, 8);
    s1 = _mm_blend_epi16(s1, t, 0xF0);
    for (; blocks; blocks--, p += 64) {
        __m128i a = s0, c = s1, w[4];
        for (int i = 0; i < 4; i++) w[i] = _mm_shuffle_epi8(_mm_loadu_si128((const __m128i *)(p + i * 16)), swap);
        for (int i = 0; i < 16; i++) {
            __m128i m = w[i & 3];
            if (i >= 4) {
                m = _mm_sha256msg1_epu32(m, w[(i + 1) & 3]);
                m = _mm_add_epi32(m, _mm_alignr_epi8(w[(i + 3) & 3], w[(i + 2) & 3], 4));
                m = _mm_sha256msg2_epu32(m, w[(i + 3) & 3]);
                w[i & 3] = m;
            }
            __m128i k = _mm_add_epi32(m, _mm_loadu_si128((const __m128i *)(K256 + i * 4)));
            s1 = _mm_sha256rnds2_epu32(s1, s0, k);
            s0 = _mm_sha256rnds2_epu32(s0, s1, _mm_shuffle_epi32(k, 0x0E));
        }
        s0 = _mm_add_epi32(s0, a);
        s1 = _mm_add_epi32(s1, c);
    }
    t = _mm_shuffle_epi32(s0, 0x1B);
    s1 = _mm_shuffle_epi32(s1, 0xB1);
    _mm_storeu_si128((__m128i *)h, _mm_blend_epi16(t, s1, 0xF0));
    _mm_storeu_si128((__m128i *)(h + 4), _mm_alignr_epi8(s1, t, 8));
}

static inline u32 rr(u32 x, int n) { return x >> n | x << (32 - n); }

static void sha_sw(u32 *h, const u8 *p, u64 blocks)
{
    for (; blocks; blocks--, p += 64) {
        u32 w[64], v[8];
        for (int i = 0; i < 16; i++) w[i] = (u32)p[i * 4] << 24 | (u32)p[i * 4 + 1] << 16 | (u32)p[i * 4 + 2] << 8 | p[i * 4 + 3];
        for (int i = 16; i < 64; i++)
            w[i] = w[i - 16] + w[i - 7] + (rr(w[i - 15], 7) ^ rr(w[i - 15], 18) ^ w[i - 15] >> 3) + (rr(w[i - 2], 17) ^ rr(w[i - 2], 19) ^ w[i - 2] >> 10);
        memcpy(v, h, 32);
        for (int i = 0; i < 64; i++) {
            u32 a = v[7] + (rr(v[4], 6) ^ rr(v[4], 11) ^ rr(v[4], 25)) + ((v[4] & v[5]) ^ (~v[4] & v[6])) + K256[i] + w[i];
            u32 b = (rr(v[0], 2) ^ rr(v[0], 13) ^ rr(v[0], 22)) + ((v[0] & v[1]) ^ (v[0] & v[2]) ^ (v[1] & v[2]));
            for (int k = 7; k > 0; k--) v[k] = v[k - 1];
            v[4] += a;
            v[0] = a + b;
        }
        for (int i = 0; i < 8; i++) h[i] += v[i];
    }
}

/* Goes on with a hash: `h` is the state, `hw` whether the processor has the instructions. */
void aero_sha256(u32 *h, const u8 *p, u64 blocks, i64 hw)
{
    if (hw) sha_hw(h, p, blocks);
    else sha_sw(h, p, blocks);
}

#ifdef AERO_TEST
/* Compares the kernels with the plain definition of the formats. */
double aero_check(Aero *a, int layer)
{
    const Mat *ms[4] = { &a->layers[layer].q, &a->layers[layer].v, &a->layers[layer].down, &a->embd };
    static float v[4][20480], w[20480], back[20480], got[4]; static Q8 q[4 * 80];
    double worst = 0; u32 s = 12345;
    for (int k = 0; k < 4; k++) {
        const Mat *m = ms[k]; int bl = m->cols / QK;
        for (int t = 0; t < 4; t++) {
            for (int i = 0; i < m->cols; i++) { s = s * 1664525 + 1013904223; v[t][i] = (float)((i32)s >> 8) / 8388608.0f; }
            quantize(v[t], q + t * bl, m->cols);
        }
        for (int r = 0; r < m->rows; r += m->rows / 7) {
            const u8 *row = m->data + (u64)r * m->row_bytes;
            row_any(m->type, row, q, bl, bl, 4, got);
            row_floats(m, r, w);
            for (int t = 0; t < 4; t++) {
                double e = 0, n = 0;
                for (int i = 0; i < m->cols; i++) { back[i] = q[t * bl + i / QK].q[i % QK] * q[t * bl + i / QK].d; e += (double)w[i] * back[i]; n += dabs((double)w[i] * back[i]); }
                double d = dabs(e - got[t]) / (n + 1e-30);
                if (d > worst) worst = d;
            }
        }
    }
    return worst;
}
#endif

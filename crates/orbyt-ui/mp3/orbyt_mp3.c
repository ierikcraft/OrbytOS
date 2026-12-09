// OrbytOS glue for minimp3: decodes a whole MP3 file to interleaved 16-bit PCM.
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#define MINIMP3_IMPLEMENTATION
#define MINIMP3_NO_SIMD
#define MINIMP3_ONLY_MP3
#include "minimp3.h"

// Returns a malloc'd buffer of interleaved samples (free with free()), or NULL.
// *count = number of int16 values; *hz, *channels describe the stream (first frame).
// Stops after max_values samples so a long file can't eat the heap.
int16_t *omp3_decode(const uint8_t *buf, size_t len, size_t max_values, size_t *count, int *hz, int *channels) {
    static mp3dec_t dec;
    mp3dec_frame_info_t info;
    static short pcm[MINIMP3_MAX_SAMPLES_PER_FRAME];
    int16_t *out = NULL;
    size_t cap = 0, n = 0;
    *count = 0;
    *hz = 0;
    *channels = 0;
    mp3dec_init(&dec);
    while (len > 0 && n < max_values) {
        int s = mp3dec_decode_frame(&dec, buf, (int)(len > 0x7fffffff ? 0x7fffffff : len), pcm, &info);
        if (info.frame_bytes == 0) break;
        buf += info.frame_bytes;
        len -= (size_t)info.frame_bytes;
        if (s <= 0) continue;
        if (*hz == 0) {
            *hz = info.hz;
            *channels = info.channels;
        }
        if (info.channels != *channels) continue;
        size_t add = (size_t)s * (size_t)info.channels;
        if (n + add > cap) {
            size_t ncap = cap ? cap * 2 : 1 << 20;
            while (ncap < n + add) ncap *= 2;
            int16_t *o = (int16_t *)realloc(out, ncap * sizeof(int16_t));
            if (!o) break;
            out = o;
            cap = ncap;
        }
        memcpy(out + n, pcm, add * sizeof(int16_t));
        n += add;
    }
    *count = n;
    return out;
}

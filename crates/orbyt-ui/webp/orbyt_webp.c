// OrbytOS glue for libwebp's decoder: one call that turns a WebP file into RGBA.
#include <stddef.h>
#include <stdint.h>
#include "src/webp/decode.h"

// Returns a malloc'd RGBA buffer (free with owebp_free) or NULL.
uint8_t *owebp_decode(const uint8_t *data, size_t len, int *w, int *h) {
    return WebPDecodeRGBA(data, len, w, h);
}

void owebp_free(void *p) { WebPFree(p); }

#ifndef OPAL_ISOLATED_WIRE_H
#define OPAL_ISOLATED_WIRE_H
#include <stdint.h>

/* Fixed v1 big-endian envelope: magic, entry/result tag, payload size,
 * requested result limit (zero for a reply). No native layouts on the wire. */
enum {
    OPAL_ISOLATED_HEADER_SIZE = 16,
    OPAL_ISOLATED_MAGIC = 0x4f504931,
    OPAL_ISOLATED_WIRE_TRANSFER_FAILURE = 3,
    OPAL_ISOLATED_WIRE_STOPPED = 4,
};

static inline uint32_t opal_isolated_read_word(const uint8_t *bytes) {
    return (uint32_t)bytes[0] << 24 | (uint32_t)bytes[1] << 16 | (uint32_t)bytes[2] << 8 | bytes[3];
}

static inline void opal_isolated_write_word(uint8_t *dest, uint32_t word) {
    for (unsigned i = 0; i < 4; ++i) dest[i] = (uint8_t)(word >> (24 - 8 * i));
}

static inline void opal_isolated_header(uint8_t *dest, uint32_t tag, uint32_t size, uint32_t limit) {
    opal_isolated_write_word(dest, OPAL_ISOLATED_MAGIC);
    opal_isolated_write_word(dest + 4, tag);
    opal_isolated_write_word(dest + 8, size);
    opal_isolated_write_word(dest + 12, limit);
}
#endif

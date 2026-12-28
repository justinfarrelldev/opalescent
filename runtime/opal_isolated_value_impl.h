/* Include in the runtime amalgamation after opal_error.c and opal_fs.c. */
#ifndef OPAL_ISOLATED_VALUE_IMPL_H
#define OPAL_ISOLATED_VALUE_IMPL_H
#include "opal_isolated_value.h"
#include "opal_isolated.h"
#include "opal_isolated_wire.h"

typedef struct { uint8_t *bytes; size_t size, limit; } OpalIsolatedValueWriter;
typedef struct { const uint8_t *next; size_t left; } OpalIsolatedValueReader;
typedef struct { const uint8_t *bytes; size_t size; } OpalIsolatedText;

static bool opal_isolated_value_write(OpalIsolatedValueWriter *writer, const void *bytes, size_t size) {
    if (size > writer->limit - writer->size) return false;
    if (writer->bytes && size) memcpy(writer->bytes + writer->size, bytes, size);
    writer->size += size;
    return true;
}

static const uint8_t *opal_isolated_value_read(OpalIsolatedValueReader *reader, size_t size) {
    if (size > reader->left) return NULL;
    const uint8_t *bytes = reader->next;
    reader->next += size;
    reader->left -= size;
    return bytes;
}

static bool opal_isolated_utf8(OpalIsolatedText text) {
    return !text.size || (text.bytes && !memchr(text.bytes, 0, text.size) &&
        opal_validate_utf8(text.bytes, text.size, NULL));
}

static bool opal_isolated_write_text(OpalIsolatedValueWriter *writer, OpalIsolatedText text) {
    uint8_t length[4];
    size_t left = writer->limit - writer->size;
    if (left < sizeof(length) || text.size > left - sizeof(length) || !opal_isolated_utf8(text))
        return false;
    opal_isolated_write_word(length, (uint32_t)text.size);
    return opal_isolated_value_write(writer, length, sizeof(length)) &&
        opal_isolated_value_write(writer, text.bytes, text.size);
}

static bool opal_isolated_read_text(OpalIsolatedValueReader *reader, size_t limit, OpalIsolatedText *text) {
    const uint8_t *length = opal_isolated_value_read(reader, 4);
    if (!length) return false;
    size_t size = opal_isolated_read_word(length);
    if (size > limit) return false;
    const uint8_t *bytes = opal_isolated_value_read(reader, size);
    if (!bytes) return false;
    *text = (OpalIsolatedText){bytes, size};
    return opal_isolated_utf8(*text);
}

static char *opal_isolated_copy_text(OpalIsolatedText text, bool managed) {
    char *copy = managed ? opal_string_alloc(text.size + 1) : malloc(text.size + 1);
    if (copy) {
        memcpy(copy, text.bytes, text.size);
        copy[text.size] = 0;
    }
    return copy;
}

uint64_t opal_isolated_text_size(const char *text) {
    if (!text) return UINT64_MAX;
    size_t size = strnlen(text, OPAL_ISOLATED_PACKET_LIMIT);
    return size < OPAL_ISOLATED_PACKET_LIMIT ? size : UINT64_MAX;
}

/* A value is a single exact type tag, then big-endian bits for its declared
 * width, or a u32 byte length followed by UTF-8. Void has no body. */
static int opal_isolated_word_width(uint8_t type) {
    switch (type) {
    case OPAL_ISOLATED_VOID: return 0;
    case OPAL_ISOLATED_BOOL: case OPAL_ISOLATED_I8: case OPAL_ISOLATED_U8: return 1;
    case OPAL_ISOLATED_I16: case OPAL_ISOLATED_U16: return 2;
    case OPAL_ISOLATED_I32: case OPAL_ISOLATED_U32: case OPAL_ISOLATED_F32: return 4;
    case OPAL_ISOLATED_I64: case OPAL_ISOLATED_U64: case OPAL_ISOLATED_F64: return 8;
    default: return -1;
    }
}

static bool opal_isolated_word_fits(uint8_t type, int width, uint64_t word) {
    if (type == OPAL_ISOLATED_BOOL) return word <= 1;
    return width == 8 || word >> (8 * width) == 0;
}

int32_t opal_isolated_values_encode(const uint8_t *types, const uint64_t *words,
    const char *const *texts, uint64_t count, uint8_t *bytes, uint64_t capacity, uint64_t *size) {
    *size = 0;
    if (capacity > OPAL_ISOLATED_PACKET_LIMIT || count > capacity ||
        (count && (!types || !words || !texts))) return 0;
    OpalIsolatedValueWriter writer = {bytes, 0, (size_t)capacity};
    for (size_t i = 0; i < count; ++i) {
        uint8_t type = types[i];
        uint64_t word = words[i];
        if (!opal_isolated_value_write(&writer, &type, 1)) return 0;
        if (type == OPAL_ISOLATED_TEXT) {
            if (word > OPAL_ISOLATED_PACKET_LIMIT ||
                !opal_isolated_write_text(&writer, (OpalIsolatedText){(const uint8_t *)texts[i], (size_t)word}))
                return 0;
        } else {
            int width = opal_isolated_word_width(type);
            if (width < 0 || !opal_isolated_word_fits(type, width, word)) return 0;
            uint8_t scalar[8];
            for (int j = 0; j < width; ++j) scalar[width - j - 1] = (uint8_t)(word >> (8 * j));
            if (!opal_isolated_value_write(&writer, scalar, (size_t)width)) return 0;
        }
    }
    *size = writer.size;
    return 1;
}

static bool opal_isolated_read_value(OpalIsolatedValueReader *reader, uint8_t type,
    uint64_t *word, char **owned) {
    const uint8_t *tag = opal_isolated_value_read(reader, 1);
    if (!tag || *tag != type) return false;
    if (type == OPAL_ISOLATED_TEXT) {
        OpalIsolatedText text;
        if (!opal_isolated_read_text(reader, OPAL_ISOLATED_PACKET_LIMIT, &text)) return false;
        char *copy = opal_isolated_copy_text(text, true);
        if (!copy) return false;
        *owned = copy;
        *word = text.size;
        return true;
    }
    int width = opal_isolated_word_width(type);
    if (width < 0) return false;
    const uint8_t *bits = opal_isolated_value_read(reader, (size_t)width);
    if (!bits) return false;
    uint64_t value = 0;
    for (int j = 0; j < width; ++j) value = value << 8 | bits[j];
    if (!opal_isolated_word_fits(type, width, value)) return false;
    *word = value;
    return true;
}

int32_t opal_isolated_values_decode(const uint8_t *bytes, uint64_t size, const uint8_t *types,
    uint64_t count, uint64_t *words, char **texts) {
    if (size > OPAL_ISOLATED_PACKET_LIMIT || count > size || (size && !bytes) ||
        (count && (!types || !words || !texts))) return 0;
    OpalIsolatedValueReader reader = {bytes, (size_t)size};
    size_t i = 0;
    for (; i < count; ++i)
        if (!opal_isolated_read_value(&reader, types[i], &words[i], &texts[i])) break;
    if (i == count && !reader.left) return 1;
    while (i) {
        --i;
        opal_string_release(texts[i]);
        texts[i] = NULL;
        words[i] = 0;
    }
    return 0;
}

#include "opal_isolated_value_error.h"
#endif

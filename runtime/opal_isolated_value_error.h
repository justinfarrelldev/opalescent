#ifndef OPAL_ISOLATED_VALUE_ERROR_H
#define OPAL_ISOLATED_VALUE_ERROR_H

/* Optional legacy type (empty length for exact identities), then a preorder
 * tree. A node has a suppressed count, flags, name, present metadata fields,
 * then its cause followed by each suppressed child. No backreferences. */
enum {
    OPAL_ISOLATED_HAS_CAUSE = 1,
    OPAL_ISOLATED_TRUNC_CAUSE = 2,
    OPAL_ISOLATED_TRUNC_COUNT = 4,
    OPAL_ISOLATED_TRUNC_BYTES = 8,
    OPAL_ISOLATED_HAS_FAMILY = 16,
};
enum {
    OPAL_ISOLATED_ERROR_NAME, OPAL_ISOLATED_ERROR_FAMILY, OPAL_ISOLATED_ERROR_ORIGIN,
    OPAL_ISOLATED_ERROR_SUPERVISION, OPAL_ISOLATED_ERROR_FIELDS,
};

static const size_t opal_isolated_error_field_limit[OPAL_ISOLATED_ERROR_FIELDS] = {
    OPAL_ERROR_IDENTITY_BYTES - 1, OPAL_ERROR_IDENTITY_BYTES - 1,
    OPAL_ERROR_ORIGIN_BYTES, OPAL_ERROR_SUPERVISION_BYTES - 1,
};

uint64_t opal_isolated_error_limit(void) {
    /* A standalone identity can use the full name and family limits (or
     * name and legacy tag). Attached nodes spend the existing graph budget,
     * where the charged metadata is larger than a node's wire headers. */
    return 2u * OPAL_ERROR_IDENTITY_BYTES + OPAL_ERROR_MAX_BYTES +
        OPAL_ERROR_ORIGIN_BYTES + OPAL_ERROR_SUPERVISION_BYTES + 2u + 5u * 4u;
}

static unsigned opal_isolated_error_field_flag(unsigned i) {
    return OPAL_ISOLATED_HAS_FAMILY << (i - OPAL_ISOLATED_ERROR_FAMILY);
}

/* Charge the same bytes as an attachment, except top-level observation and
 * supervision can be added after attachment. A bare primary is indivisible. */
static bool opal_isolated_charge_error(size_t *remaining, const OpalIsolatedText *fields,
    unsigned depth, bool attached) {
    if (!depth && !attached) return true;
    size_t charge = sizeof(OpalErrorMeta);
    unsigned field_count = depth ? OPAL_ISOLATED_ERROR_FIELDS : OPAL_ISOLATED_ERROR_ORIGIN;
    for (unsigned i = 0; i < field_count; ++i)
        if (fields[i].bytes) charge += fields[i].size + 1;
    if (charge > *remaining) return false;
    *remaining -= charge;
    return true;
}

static bool opal_isolated_write_error(OpalIsolatedValueWriter *writer, const char *name,
    bool legacy, size_t *remaining, unsigned depth, unsigned causes) {
    if (!name || depth > OPAL_ERROR_GRAPH_RECURSION_LIMIT || causes > OPAL_ERROR_MAX_CAUSE_DEPTH)
        return false;
    const OpalErrorMeta *meta = opal_error_find_meta(name);
    uint8_t header[2] = {0};
    const char *source[OPAL_ISOLATED_ERROR_FIELDS] = {name};
    if (meta) {
        if (meta->pending || meta->suppressed_count < 0 || meta->suppressed_count > OPAL_ERROR_MAX_SUPPRESSED ||
            (legacy && meta->family)) return false;
        header[0] = (uint8_t)meta->suppressed_count;
        header[1] = (meta->cause ? OPAL_ISOLATED_HAS_CAUSE : 0) |
            (meta->truncation.cause_depth ? OPAL_ISOLATED_TRUNC_CAUSE : 0) |
            (meta->truncation.suppressed_count ? OPAL_ISOLATED_TRUNC_COUNT : 0) |
            (meta->truncation.bytes ? OPAL_ISOLATED_TRUNC_BYTES : 0);
        source[OPAL_ISOLATED_ERROR_FAMILY] = meta->family;
        source[OPAL_ISOLATED_ERROR_ORIGIN] = meta->observed_origin;
        source[OPAL_ISOLATED_ERROR_SUPERVISION] = meta->supervision;
    }
    OpalIsolatedText fields[OPAL_ISOLATED_ERROR_FIELDS] = {0};
    for (unsigned i = 0; i < OPAL_ISOLATED_ERROR_FIELDS; ++i) {
        if (!source[i]) continue;
        size_t length = strnlen(source[i], opal_isolated_error_field_limit[i] + 1);
        if (length > opal_isolated_error_field_limit[i] || (i <= OPAL_ISOLATED_ERROR_FAMILY && !length)) return false;
        fields[i] = (OpalIsolatedText){(const uint8_t *)source[i], length};
        if (i) header[1] |= opal_isolated_error_field_flag(i);
    }
    if (!opal_isolated_charge_error(remaining, fields, depth, header[0] || (meta && meta->cause)) ||
        !opal_isolated_value_write(writer, header, sizeof(header))) return false;
    for (unsigned i = 0; i < OPAL_ISOLATED_ERROR_FIELDS; ++i)
        if (fields[i].bytes && !opal_isolated_write_text(writer, fields[i])) return false;
    if (meta && meta->cause && !opal_isolated_write_error(writer, meta->cause, false,
        remaining, depth + 1, causes + 1)) return false;
    for (unsigned i = 0; i < header[0]; ++i)
        if (!opal_isolated_write_error(writer, meta->suppressed[i], false, remaining, depth + 1, 0))
            return false;
    return true;
}

int32_t opal_isolated_error_encode(const char *error, const char *legacy_type,
    uint8_t *bytes, uint64_t capacity, uint64_t *size) {
    *size = 0;
    if (capacity > OPAL_ISOLATED_PACKET_LIMIT) return 0;
    if (capacity > opal_isolated_error_limit()) capacity = opal_isolated_error_limit();
    size_t length = legacy_type ? strnlen(legacy_type, OPAL_ERROR_IDENTITY_BYTES) : 0;
    if ((legacy_type && !length) || length == OPAL_ERROR_IDENTITY_BYTES) return 0;
    OpalIsolatedValueWriter writer = {bytes, 0, (size_t)capacity};
    size_t remaining = OPAL_ERROR_MAX_BYTES;
    if (!opal_isolated_write_text(&writer, (OpalIsolatedText){(const uint8_t *)legacy_type, length}) ||
        !opal_isolated_write_error(&writer, error, legacy_type != NULL, &remaining, 0, 0)) return 0;
    *size = writer.size;
    return 1;
}

typedef struct {
    const OpalIsolatedErrorType *exact;
    uint64_t count;
    bool legacy;
} OpalIsolatedExpectedError;

static bool opal_isolated_text_equals(OpalIsolatedText text, const char *expected) {
    if (!text.bytes || !expected) return !text.bytes && !expected;
    return strnlen(expected, text.size + 1) == text.size && !memcmp(text.bytes, expected, text.size);
}

static bool opal_isolated_error_matches(const OpalIsolatedExpectedError *expected,
    const OpalIsolatedText *fields) {
    if (expected->legacy) return !fields[OPAL_ISOLATED_ERROR_FAMILY].bytes;
    for (uint64_t i = 0; i < expected->count; ++i)
        if (opal_isolated_text_equals(fields[OPAL_ISOLATED_ERROR_NAME], expected->exact[i].name) &&
            opal_isolated_text_equals(fields[OPAL_ISOLATED_ERROR_FAMILY], expected->exact[i].family)) return true;
    return false;
}

/* Decoder-owned trees have neither shared nodes nor pending cleanup.
 * Sever their edges before releasing each node: the decode depth bound
 * bounds this traversal, and the RC worklist never has to allocate. */
static void opal_isolated_drop_unpublished_error(const char *error) {
    if (!error) return;
    OpalErrorMeta *meta = opal_error_find_meta(error);
    if (meta) {
        const char *cause = meta->cause;
        meta->cause = NULL;
        opal_isolated_drop_unpublished_error(cause);
        while (meta->suppressed_count) {
            size_t index = (size_t)--meta->suppressed_count;
            const char *child = meta->suppressed[index];
            meta->suppressed[index] = NULL;
            opal_isolated_drop_unpublished_error(child);
        }
    }
    opal_string_release((char *)error);
}

static char *opal_isolated_read_error(OpalIsolatedValueReader *reader, const OpalIsolatedExpectedError *expected,
    size_t *remaining, unsigned depth, unsigned causes) {
    if (depth > OPAL_ERROR_GRAPH_RECURSION_LIMIT || causes > OPAL_ERROR_MAX_CAUSE_DEPTH) return NULL;
    const uint8_t *header = opal_isolated_value_read(reader, 2);
    if (!header || header[0] > OPAL_ERROR_MAX_SUPPRESSED || (header[1] & 0x80)) return NULL;
    bool has_cause = (header[1] & OPAL_ISOLATED_HAS_CAUSE) != 0;
    OpalIsolatedText fields[OPAL_ISOLATED_ERROR_FIELDS] = {0};
    for (unsigned i = 0; i < OPAL_ISOLATED_ERROR_FIELDS; ++i) {
        if (i && !(header[1] & opal_isolated_error_field_flag(i))) continue;
        if (!opal_isolated_read_text(reader, opal_isolated_error_field_limit[i], &fields[i]) ||
            (i <= OPAL_ISOLATED_ERROR_FAMILY && !fields[i].size)) return NULL;
    }
    /* Supervision must not hide a missing observation origin. */
    if (fields[OPAL_ISOLATED_ERROR_SUPERVISION].bytes && !fields[OPAL_ISOLATED_ERROR_ORIGIN].bytes)
        return NULL;
    if ((expected && !opal_isolated_error_matches(expected, fields)) ||
        !opal_isolated_charge_error(remaining, fields, depth, header[0] || has_cause)) return NULL;
    char *name = opal_isolated_copy_text(fields[OPAL_ISOLATED_ERROR_NAME], true);
    if (!name || (!header[0] && !header[1])) return name;
    OpalErrorMeta *meta = opal_error_alloc_meta(name);
    if (!meta) goto failed;
    meta->truncation = (OpalErrorTruncation){(header[1] & OPAL_ISOLATED_TRUNC_CAUSE) != 0,
        (header[1] & OPAL_ISOLATED_TRUNC_COUNT) != 0, (header[1] & OPAL_ISOLATED_TRUNC_BYTES) != 0};
    char **dest[] = {&meta->family, &meta->observed_origin, &meta->supervision};
    for (unsigned i = 1; i < OPAL_ISOLATED_ERROR_FIELDS; ++i) {
        if (!fields[i].bytes) continue;
        *dest[i - 1] = opal_isolated_copy_text(fields[i], false);
        if (!*dest[i - 1]) goto failed;
    }
    if (has_cause) {
        meta->cause = opal_isolated_read_error(reader, NULL, remaining, depth + 1, causes + 1);
        if (!meta->cause) goto failed;
    }
    while (meta->suppressed_count < header[0]) {
        char *child = opal_isolated_read_error(reader, NULL, remaining, depth + 1, 0);
        if (!child) goto failed;
        meta->suppressed[meta->suppressed_count++] = child;
    }
    return name;
failed:
    opal_isolated_drop_unpublished_error(name);
    return NULL;
}

int32_t opal_isolated_error_decode(const uint8_t *bytes, uint64_t size,
    const OpalIsolatedErrorType *expected, uint64_t count, const char *legacy_type, char **error) {
    *error = NULL;
    if (!bytes || size > opal_isolated_error_limit() || (count && (!expected || legacy_type))) return 0;
    OpalIsolatedValueReader reader = {bytes, (size_t)size};
    OpalIsolatedText legacy;
    if (!opal_isolated_read_text(&reader, OPAL_ERROR_IDENTITY_BYTES - 1, &legacy) ||
        (legacy_type ? !legacy.size || !opal_isolated_text_equals(legacy, legacy_type) : legacy.size != 0))
        return 0;
    size_t remaining = OPAL_ERROR_MAX_BYTES;
    OpalIsolatedExpectedError type = {expected, count, legacy_type != NULL};
    char *decoded = opal_isolated_read_error(&reader, &type, &remaining, 0, 0);
    if (!decoded || reader.left) {
        opal_isolated_drop_unpublished_error(decoded);
        return 0;
    }
    *error = decoded;
    return 1;
}
#endif

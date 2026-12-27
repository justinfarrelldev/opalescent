/* In-process worker error packets. No identity, borrowed provider text,
 * stack cursor, allocator header or visitor crosses with the byte buffer.
 * This is not an IPC decoder: both domains run the same checked image. */
#ifndef OPAL_TRANSFER_ERROR_H
#define OPAL_TRANSFER_ERROR_H

/* Every attached subtree was charged including its local metadata, which
 * is larger than a packet header. Only the root can gain observation and
 * supervision labels after that check. Reserve room for both annotations
 * and both primary identity fields, even for an unattached large error. */
#define OPAL_ERROR_WIRE_BYTES (2u * OPAL_ERROR_IDENTITY_BYTES + OPAL_ERROR_MAX_BYTES + \
                               OPAL_ERROR_ORIGIN_BYTES + 1u + OPAL_ERROR_SUPERVISION_BYTES)

typedef struct {
    unsigned char *bytes;
    size_t length, capacity;
} OpalTransferError;

static void opal_transfer_error_drop(OpalTransferError *packet) {
    free(packet->bytes);
    *packet = (OpalTransferError){0};
}

static int opal_transfer_append(OpalTransferError *packet, const void *data, size_t size) {
    if (size > OPAL_ERROR_WIRE_BYTES - packet->length) return 0;
    size_t end = packet->length + size;
    if (end > packet->capacity) {
        size_t capacity = packet->capacity ? packet->capacity : 128;
        while (capacity < end) capacity *= 2;
        if (capacity > OPAL_ERROR_WIRE_BYTES) capacity = OPAL_ERROR_WIRE_BYTES;
        unsigned char *grown = realloc(packet->bytes, capacity);
        if (!grown) return 0;
        packet->bytes = grown;
        packet->capacity = capacity;
    }
    memcpy(packet->bytes + packet->length, data, size);
    packet->length = end;
    return 1;
}

/* One byte per field; no struct padding or source pointers on the wire. */
enum { OPAL_ERR_CHILDREN, OPAL_ERR_CAUSE, OPAL_ERR_DEPTH_LIMIT, OPAL_ERR_COUNT_LIMIT,
       OPAL_ERR_BYTE_LIMIT, OPAL_ERR_FIELDS, OPAL_ERR_HEADER };

/* Preorder tree. A repeated edge exports another value, not a shared
 * reference. A cyclic graph cannot terminate within the depth bound. */
static int opal_transfer_encode(OpalTransferError *packet, const char *name,
                                unsigned depth, unsigned causes) {
    if (!name || depth > OPAL_ERROR_GRAPH_RECURSION_LIMIT || causes > OPAL_ERROR_MAX_CAUSE_DEPTH) return 0;
    const OpalErrorMeta *meta = opal_error_find_meta(name);
    if (meta && (meta->pending || meta->suppressed_count < 0 ||
                 meta->suppressed_count > OPAL_ERROR_MAX_SUPPRESSED)) return 0;
    unsigned char header[OPAL_ERR_HEADER] = {0};
    const char *fields[4] = {name};
    if (meta) {
        header[OPAL_ERR_CHILDREN] = (unsigned char)meta->suppressed_count;
        header[OPAL_ERR_CAUSE] = meta->cause != NULL;
        header[OPAL_ERR_DEPTH_LIMIT] = meta->truncation.cause_depth;
        header[OPAL_ERR_COUNT_LIMIT] = meta->truncation.suppressed_count;
        header[OPAL_ERR_BYTE_LIMIT] = meta->truncation.bytes;
        fields[1] = meta->family;
        fields[2] = meta->observed_origin;
        fields[3] = meta->supervision;
    }
    for (unsigned i = 0; i < 4; ++i) if (fields[i]) header[OPAL_ERR_FIELDS] |= 1u << i;
    if (!opal_transfer_append(packet, header, sizeof(header))) return 0;
    for (unsigned i = 0; i < 4; ++i) {
        if (!fields[i]) continue;
        size_t n = strnlen(fields[i], OPAL_ERROR_IDENTITY_BYTES);
        if (n == OPAL_ERROR_IDENTITY_BYTES) return 0;
        if (!opal_transfer_append(packet, fields[i], n + 1)) return 0;
    }
    if (meta && meta->cause && !opal_transfer_encode(packet, meta->cause, depth + 1, causes + 1)) return 0;
    for (unsigned i = 0; i < header[OPAL_ERR_CHILDREN]; ++i)
        if (!opal_transfer_encode(packet, meta->suppressed[i], depth + 1, 0)) return 0;
    return 1;
}

static int opal_transfer_error_export(OpalTransferError *packet, const char *name) {
    if (packet->bytes) abort();
    if (opal_transfer_encode(packet, name, 0, 0)) return 1;
    opal_transfer_error_drop(packet);
    return 0;
}

typedef struct {
    const unsigned char *next;
    size_t left;
} OpalErrorReader;

/* Metadata strings are raw owned allocations. Only the identity itself
 * goes into the receiving domain's managed-string registry. */
static char *opal_transfer_text(OpalErrorReader *reader, int identity) {
    const unsigned char *end = memchr(reader->next, 0, reader->left);
    if (!end || (size_t)(end - reader->next) >= OPAL_ERROR_IDENTITY_BYTES) return NULL;
    size_t size = (size_t)(end - reader->next) + 1;
    char *copy = identity ? opal_string_alloc(size) : malloc(size);
    if (!copy) return NULL;
    memcpy(copy, reader->next, size);
    reader->next += size;
    reader->left -= size;
    return copy;
}

static char *opal_transfer_decode(OpalErrorReader *reader, unsigned depth, unsigned causes) {
    if (depth > OPAL_ERROR_GRAPH_RECURSION_LIMIT || causes > OPAL_ERROR_MAX_CAUSE_DEPTH ||
        reader->left < OPAL_ERR_HEADER) return NULL;
    const unsigned char *header = reader->next;
    reader->next += OPAL_ERR_HEADER;
    reader->left -= OPAL_ERR_HEADER;
    if (header[OPAL_ERR_CHILDREN] > OPAL_ERROR_MAX_SUPPRESSED ||
        !(header[OPAL_ERR_FIELDS] & 1) || header[OPAL_ERR_FIELDS] > 15) return NULL;
    for (unsigned i = OPAL_ERR_CAUSE; i <= OPAL_ERR_BYTE_LIMIT; ++i)
        if (header[i] > 1) return NULL;
    char *name = opal_transfer_text(reader, 1);
    if (!name) return NULL;
    OpalErrorMeta *meta = opal_error_alloc_meta(name);
    if (!meta) goto rollback;
    meta->truncation = (OpalErrorTruncation){header[OPAL_ERR_DEPTH_LIMIT],
        header[OPAL_ERR_COUNT_LIMIT], header[OPAL_ERR_BYTE_LIMIT]};
    char **fields[] = {&meta->family, &meta->observed_origin, &meta->supervision};
    for (unsigned i = 0; i < 3; ++i) {
        if (!(header[OPAL_ERR_FIELDS] & (2u << i))) continue;
        *fields[i] = opal_transfer_text(reader, 0);
        if (!*fields[i]) goto rollback;
    }
    if (header[OPAL_ERR_CAUSE]) {
        meta->cause = opal_transfer_decode(reader, depth + 1, causes + 1);
        if (!meta->cause) goto rollback;
    }
    while (meta->suppressed_count < header[OPAL_ERR_CHILDREN]) {
        char *child = opal_transfer_decode(reader, depth + 1, 0);
        if (!child) goto rollback;
        meta->suppressed[meta->suppressed_count++] = child;
    }
    return name;
rollback:
    /* The visitor sees exactly the installed prefix. No child has a
     * second local owner, even when a later sibling fails to import. */
    opal_string_release(name);
    return NULL;
}

static char *opal_transfer_error_import(const OpalTransferError *packet) {
    if (!packet->bytes || packet->length > packet->capacity ||
        packet->length > OPAL_ERROR_WIRE_BYTES) return NULL;
    OpalErrorReader reader = {packet->bytes, packet->length};
    char *name = opal_transfer_decode(&reader, 0, 0);
    if (!reader.left) return name;
    opal_string_release(name);
    return NULL;
}
#endif

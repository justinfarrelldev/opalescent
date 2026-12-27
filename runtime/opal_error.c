#include "opal_portability.h"
#include "opal_rc.h"

/* Keep the embedded amalgamation independent of the standalone ABI typedefs. */
char *opal_string_alloc(uint64_t size);
char *opal_string_retain(char *value);
void opal_string_release(char *value);
void opal_string_drop_child(char*, void***, size_t*, size_t*);
void opal_string_set_metadata(char*, void*, void (*)(void*, void***, size_t*, size_t*));
void *opal_string_metadata(const char*);
void opal_runtime_error(const char*);
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#if defined(OPAL_ENABLE_INTERNAL_TESTING)
#include "opal_test_alloc.h"
#endif

#define OPAL_ERROR_MAX_CAUSE_DEPTH 8
#define OPAL_ERROR_MAX_SUPPRESSED 8
#define OPAL_ERROR_MAX_BYTES 65536u
/* A typed primary is indivisible. Its name and lexical family have
 * independent allocation bounds, not the optional attachment budget.
 * Never truncate either field: a prefix may identify another variant. */
#define OPAL_ERROR_IDENTITY_BYTES 131072u
#define OPAL_ERROR_ORIGIN_BYTES 448
#define OPAL_ERROR_SUPERVISION_BYTES 1536
#define OPAL_ERROR_GRAPH_RECURSION_LIMIT 64

#ifndef OPAL_FS_STRING_RESULT_DEFINED
typedef struct {
    char* value;
    const char* error;
} FsStringResult;
#define OPAL_FS_STRING_RESULT_DEFINED 1
#endif

#ifndef OPAL_ERROR_TRUNCATION_DEFINED
typedef struct OpalErrorTruncation {
    int8_t cause_depth;
    int8_t suppressed_count;
    int8_t bytes;
} OpalErrorTruncation;
#define OPAL_ERROR_TRUNCATION_DEFINED 1
#endif

/* Private to a nonterminal lexical drain. These shares are not part of
 * the first failure's public graph and must not be cloned with it. */
typedef struct {
    char *siblings[OPAL_ERROR_MAX_SUPPRESSED];
    size_t count, omitted;
} OpalPendingCleanup;

typedef struct OpalErrorMeta {
    const char* cause;
    const char* suppressed[OPAL_ERROR_MAX_SUPPRESSED];
    int64_t suppressed_count;
    OpalErrorTruncation truncation;
    OpalPendingCleanup *pending;
    /* Rendering context is not a cause and does not alter variant matching.
     * Copy the text before retiring the producer's code image. */
    char *supervision;
    char *observed_origin;
    /* Source sums can share a display name. Own the lexical family key
     * independently of the provider, just like the public variant name. */
    char *family;
} OpalErrorMeta;

static OpalErrorTruncation opal_error_empty_truncation = {0, 0, 0};

static char* opal_error_duplicate_text(const char* text) {
    const char* source = text != NULL ? text : "UnknownError";
    size_t length = strnlen(source, OPAL_ERROR_IDENTITY_BYTES);
    if (length == OPAL_ERROR_IDENTITY_BYTES)
        opal_runtime_error("error identity exceeds allocation limit (128 KiB)");
    char* copy = opal_string_alloc(length + 1u);
    if (!copy) return NULL;
    memcpy(copy, source, length + 1u);
    return copy;
}

static OpalErrorMeta* opal_error_find_meta(const char* identity) {
    return opal_string_metadata(identity);
}

static void drop_error_metadata(void *data, void ***stack, size_t *top, size_t *cap) {
    OpalErrorMeta *meta = data;
    opal_string_drop_child((char*)meta->cause, stack, top, cap);
    for (int64_t i = 0; i < meta->suppressed_count; ++i)
        opal_string_drop_child((char*)meta->suppressed[i], stack, top, cap);
    if (meta->pending) {
        for (size_t i = 0; i < meta->pending->count; ++i)
            opal_string_drop_child(meta->pending->siblings[i], stack, top, cap);
        free(meta->pending);
    }
    free(meta->supervision);
    free(meta->family);
    free(meta->observed_origin);
    free(meta);
}

static OpalErrorMeta* opal_error_alloc_meta(const char* identity) {
    OpalErrorMeta* meta = (OpalErrorMeta*)calloc(1u, sizeof(OpalErrorMeta));
    if (meta == NULL) {
        return NULL;
    }
    opal_string_set_metadata((char*)identity, meta, drop_error_metadata);
    return meta;
}

static char *opal_error_copy_family(const char *family) {
    size_t bytes = strnlen(family, OPAL_ERROR_IDENTITY_BYTES) + 1;
    if (bytes > OPAL_ERROR_IDENTITY_BYTES)
        opal_runtime_error("error family exceeds allocation limit (128 KiB)");
    char *copy = malloc(bytes);
    if (!copy) opal_runtime_error("out of memory copying error family");
    memcpy(copy, family, bytes);
    return copy;
}

static OpalErrorMeta* opal_error_clone_meta(const char* clone, const OpalErrorMeta* source) {
    OpalErrorMeta* meta = opal_error_alloc_meta(clone);
    if (meta == NULL) {
        return NULL;
    }
    if (source == NULL) {
        return meta;
    }
    meta->cause = opal_string_retain((char*)source->cause);
    meta->suppressed_count = source->suppressed_count;
    for (int64_t index = 0; index < source->suppressed_count; ++index) {
        meta->suppressed[index] = opal_string_retain((char*)source->suppressed[index]);
    }
    meta->truncation = source->truncation;
    if (source->family) meta->family = opal_error_copy_family(source->family);
    if (source->observed_origin) {
        size_t length = strlen(source->observed_origin) + 1;
        meta->observed_origin = malloc(length);
        if (!meta->observed_origin) opal_runtime_error("out of memory copying failure origin");
        memcpy(meta->observed_origin, source->observed_origin, length);
    }
    if (source->supervision) {
        size_t length = strlen(source->supervision) + 1;
        meta->supervision = malloc(length);
        if (!meta->supervision) opal_runtime_error("out of memory copying failure context");
        memcpy(meta->supervision, source->supervision, length);
    }
    return meta;
}

static char* opal_error_clone_identity(const char* identity, OpalErrorMeta** out_meta) {
    char* clone = opal_error_duplicate_text(identity);
    if (!clone) {
        *out_meta = NULL;
        return NULL;
    }
    *out_meta = opal_error_clone_meta(clone, opal_error_find_meta(identity));
    if (*out_meta == NULL) {
        opal_string_release(clone);
        return NULL;
    }
    return clone;
}

char* opal_error_new(const char* variant_name) {
    char *identity = opal_error_duplicate_text(variant_name);
    if (!identity) opal_runtime_error("out of memory creating error identity");
    return identity;
}

char *opal_error_source(const char *variant, const char *family) {
    char *identity = opal_error_new(variant);
    OpalErrorMeta *meta = opal_error_alloc_meta(identity);
    if (!meta) opal_runtime_error("out of memory creating error metadata");
    meta->family = opal_error_copy_family(family);
    return identity;
}

int32_t opal_error_is_source(const char *identity, const char *family, const char *variant) {
    const OpalErrorMeta *meta = opal_error_find_meta(identity);
    return meta && meta->family && !strcmp(meta->family, family) && !strcmp(identity, variant);
}

static int opal_error_graph_contains_depth(
    const char* root,
    const char* target,
    int depth
) {
    if (root == NULL || target == NULL || depth > OPAL_ERROR_GRAPH_RECURSION_LIMIT) {
        return 0;
    }
    if (root == target) {
        return 1;
    }
    OpalErrorMeta* meta = opal_error_find_meta(root);
    if (meta == NULL) {
        return 0;
    }
    if (opal_error_graph_contains_depth(meta->cause, target, depth + 1)) {
        return 1;
    }
    for (int64_t index = 0; index < meta->suppressed_count; ++index) {
        if (opal_error_graph_contains_depth(meta->suppressed[index], target, depth + 1)) {
            return 1;
        }
    }
    return 0;
}

static int opal_error_graph_contains(const char* root, const char* target) {
    return opal_error_graph_contains_depth(root, target, 0);
}

static int opal_error_cause_depth(const char* error, int depth) {
    if (error == NULL || depth > OPAL_ERROR_GRAPH_RECURSION_LIMIT) {
        return 0;
    }
    OpalErrorMeta* meta = opal_error_find_meta(error);
    if (meta == NULL || meta->cause == NULL) {
        return 0;
    }
    return 1 + opal_error_cause_depth(meta->cause, depth + 1);
}

static size_t opal_error_graph_bytes_depth(const char* error, int depth) {
    if (error == NULL) return 0u;
    if (depth > OPAL_ERROR_GRAPH_RECURSION_LIMIT) return SIZE_MAX;
    size_t total = strlen(error) + 1u + sizeof(OpalErrorMeta);
    OpalErrorMeta* meta = opal_error_find_meta(error);
    if (meta && meta->supervision) total += strlen(meta->supervision) + 1;
    if (meta && meta->observed_origin) total += strlen(meta->observed_origin) + 1;
    if (meta == NULL) {
        return total;
    }
    if (meta->family) total += strlen(meta->family) + 1;
    /* Count the prospective incoming edge as well as the existing graph.
     * A depth overflow must not look like a zero-byte subtree: it would
     * become impossible to traverse, report or transfer after attachment. */
    for (int64_t index = -1; index < meta->suppressed_count; ++index) {
        const char *child = index < 0 ? meta->cause : meta->suppressed[index];
        size_t bytes = opal_error_graph_bytes_depth(child, depth + 1);
        if (bytes == SIZE_MAX) return SIZE_MAX;
        if (total > OPAL_ERROR_MAX_BYTES || bytes > OPAL_ERROR_MAX_BYTES) return OPAL_ERROR_MAX_BYTES + 1u;
        total += bytes;
    }
    return total;
}

static OpalErrorTruncation opal_attachment_limit(const char *primary, const char *child, int cause) {
    size_t bytes = opal_error_graph_bytes_depth(child, 1);
    if (bytes == SIZE_MAX) return (OpalErrorTruncation){cause, !cause, 0};
    int excess = bytes > OPAL_ERROR_MAX_BYTES ||
        opal_error_graph_bytes_depth(primary, 0) > OPAL_ERROR_MAX_BYTES - bytes;
    return (OpalErrorTruncation){0, 0, excess};
}

static char* opal_error_clone_with_marker(
    const char* primary,
    int8_t cause_depth,
    int8_t suppressed_count,
    int8_t bytes
) {
    OpalErrorMeta* meta = NULL;
    char* clone = opal_error_clone_identity(primary, &meta);
    if (meta == NULL) {
        opal_runtime_error("out of memory recording error truncation");
        return NULL;
    }
    meta->truncation.cause_depth = (int8_t)(meta->truncation.cause_depth || cause_depth);
    meta->truncation.suppressed_count = (int8_t)(
        meta->truncation.suppressed_count || suppressed_count
    );
    meta->truncation.bytes = (int8_t)(meta->truncation.bytes || bytes);
    return clone;
}

char* opal_error_attach_cause(const char* primary, const char* cause) {
    if (primary == NULL) {
        return NULL;
    }
    if (cause == NULL) {
        return opal_string_retain((char*)primary);
    }

    OpalErrorMeta* primary_meta = opal_error_find_meta(primary);
    const char* immediate_cause = primary_meta != NULL ? primary_meta->cause : NULL;

    if (immediate_cause == cause || opal_error_graph_contains(primary, cause)) {
        return opal_string_retain((char*)primary);
    }

    if (primary == cause || opal_error_graph_contains(cause, primary)) {
        return opal_error_clone_with_marker(
            primary,
            immediate_cause == NULL,
            immediate_cause != NULL,
            0
        );
    }

    if (immediate_cause == NULL) {
        if (opal_error_cause_depth(cause, 0) + 1 > OPAL_ERROR_MAX_CAUSE_DEPTH) {
            return opal_error_clone_with_marker(primary, 1, 0, 0);
        }
        OpalErrorTruncation limit = opal_attachment_limit(primary, cause, 1);
        if (limit.cause_depth || limit.bytes)
            return opal_error_clone_with_marker(primary, limit.cause_depth, 0, limit.bytes);
        OpalErrorMeta* derived_meta = NULL;
        char* derived = opal_error_clone_identity(primary, &derived_meta);
        if (derived_meta == NULL) {
            return opal_error_clone_with_marker(primary, 0, 0, 1);
        }
        derived_meta->cause = opal_string_retain((char*)cause);
        return derived;
    }

    int64_t suppressed_count = primary_meta != NULL ? primary_meta->suppressed_count : 0;
    if (suppressed_count >= OPAL_ERROR_MAX_SUPPRESSED) {
        return opal_error_clone_with_marker(primary, 0, 1, 0);
    }
    OpalErrorTruncation limit = opal_attachment_limit(primary, cause, 0);
    if (limit.suppressed_count || limit.bytes)
        return opal_error_clone_with_marker(primary, 0, limit.suppressed_count, limit.bytes);

    OpalErrorMeta* derived_meta = NULL;
    char* derived = opal_error_clone_identity(primary, &derived_meta);
    if (derived_meta == NULL) {
        return opal_error_clone_with_marker(primary, 0, 0, 1);
    }
    derived_meta->suppressed[derived_meta->suppressed_count] = opal_string_retain((char*)cause);
    derived_meta->suppressed_count += 1;
    return derived;
}

FsStringResult error_cause(const char* error_value) {
    FsStringResult result;
    result.value = NULL;
    result.error = NULL;
    OpalErrorMeta* meta = opal_error_find_meta(error_value);
    if (meta != NULL && meta->cause != NULL) {
        result.value = opal_string_retain((char*)meta->cause);
        return result;
    }
    result.error = opal_error_new("ErrorAttachmentAbsentError");
    return result;
}

int64_t error_suppressed_length(const char* error_value) {
    OpalErrorMeta* meta = opal_error_find_meta(error_value);
    return meta != NULL ? meta->suppressed_count : 0;
}

FsStringResult error_suppressed_at(const char* error_value, int64_t index) {
    FsStringResult result;
    result.value = NULL;
    result.error = NULL;
    OpalErrorMeta* meta = opal_error_find_meta(error_value);
    if (meta != NULL && index >= 0 && index < meta->suppressed_count) {
        result.value = opal_string_retain((char*)meta->suppressed[index]);
        return result;
    }
    result.error = opal_error_new("IndexOutOfBoundsError");
    return result;
}

OpalErrorTruncation* error_attachment_truncation(const char* error_value) {
    OpalErrorTruncation* truncation = opal_rc_alloc(sizeof(OpalErrorTruncation), NULL);
    if (!truncation) opal_runtime_error("out of memory reading error truncation");
    OpalErrorMeta* meta = opal_error_find_meta(error_value);
    *truncation = meta != NULL ? meta->truncation : opal_error_empty_truncation;
    return truncation;
}

int8_t error_attachment_truncation_cause_depth(OpalErrorTruncation* truncation) {
    return truncation != NULL ? truncation->cause_depth : 0;
}

int8_t error_attachment_truncation_suppressed_count(OpalErrorTruncation* truncation) {
    return truncation != NULL ? truncation->suppressed_count : 0;
}

int8_t error_attachment_truncation_bytes(OpalErrorTruncation* truncation) {
    return truncation != NULL ? truncation->bytes : 0;
}

/* Consume an independently owned secondary into a private, unpublished
 * primary. Exceeding an attachment bound still retires the incoming share. */
void opal_error_suppress_owned(char *primary, char *secondary) {
    OpalErrorMeta *meta = opal_error_find_meta(primary);
    if (!meta || !secondary) abort();
    OpalErrorTruncation limit = meta->suppressed_count >= OPAL_ERROR_MAX_SUPPRESSED
        ? (OpalErrorTruncation){0, 1, 0} : opal_attachment_limit(primary, secondary, 0);
    if (!limit.suppressed_count && !limit.bytes) {
        meta->suppressed[meta->suppressed_count++] = secondary;
        return;
    }
    meta->truncation.suppressed_count |= limit.suppressed_count;
    meta->truncation.bytes |= limit.bytes;
    opal_string_release(secondary);
}

/* Materialize module literals and keep published error graphs immutable. */
static char *opal_cleanup_private_identity(char *error) {
    OpalErrorMeta *meta = NULL;
    char *owned = opal_error_clone_identity(error, &meta);
    if (!owned) opal_runtime_error("out of memory preserving cleanup error");
    opal_string_release(error);
    return owned;
}

/* The caller keeps the accumulator alive while the worker copies diagnostics.
 * Visit only direct siblings, in suppression order, not arbitrary cause graphs. */
void opal_error_visit_cleanup_notes(uint64_t origin, const char *primary,
    void (*record)(uint64_t, const char *)) {
    const OpalErrorMeta *meta = opal_error_find_meta(primary);
    if (!meta) return;
    for (int64_t i = 0; i < meta->suppressed_count; ++i)
        record(origin, meta->suppressed[i]);
}

/* Consume a cleanup result into a lexical slot that owns its primary. */
void opal_error_record_cleanup(char **outgoing, char *failure) {
    if (!failure) return;
    if (!outgoing) abort();
    char *owned = opal_cleanup_private_identity(failure);
    if (!*outgoing) {
        *outgoing = owned;
        return;
    }
    *outgoing = opal_cleanup_private_identity(*outgoing);
    opal_error_suppress_owned(*outgoing, owned);
}

/* A stop decision starts empty; a group join can start with a shared body
 * error. A pending list proves exclusive ownership, otherwise privatize
 * before staging the first sibling. Never mutate published error graphs. */
void opal_error_stage_cleanup(char **slot, char *failure) {
    if (!failure) return;
    if (!*slot) {
        *slot = opal_cleanup_private_identity(failure);
        return;
    }
    OpalErrorMeta *meta = opal_error_find_meta(*slot);
    if (!meta || !meta->pending) {
        *slot = opal_cleanup_private_identity(*slot);
        meta = opal_error_find_meta(*slot);
        meta->pending = calloc(1, sizeof(*meta->pending));
        if (!meta->pending) opal_runtime_error("out of memory staging cleanup failures");
    }
    OpalPendingCleanup *pending = meta->pending;
    if (pending->count == OPAL_ERROR_MAX_SUPPRESSED) {
        ++pending->omitted;
        opal_string_release(failure);
        return;
    }
    pending->siblings[pending->count++] = opal_cleanup_private_identity(failure);
}

/* Normal propagation transfers the staged shares to the first failure,
 * enforcing graph bounds only now that the destination is known. */
void opal_error_commit_cleanup(char *error) {
    OpalErrorMeta *meta = opal_error_find_meta(error);
    if (!meta || !meta->pending) return;
    OpalPendingCleanup *pending = meta->pending;
    meta->pending = NULL;
    for (size_t i = 0; i < pending->count; ++i)
        opal_error_suppress_owned(error, pending->siblings[i]);
    if (pending->omitted) meta->truncation.suppressed_count = 1;
    free(pending);
}

/* Cancellation borrows the independent failures before retiring the slot. */
size_t opal_error_report_cleanup(const char *error, void (*report)(const char *)) {
    const OpalErrorMeta *meta = opal_error_find_meta(error);
    report(error);
    if (!meta || !meta->pending) return 0;
    for (size_t i = 0; i < meta->pending->count; ++i)
        report(meta->pending->siblings[i]);
    return meta->pending->omitted;
}

/* Generated labels already reserve space for the line and operation.
 * Defend the native-provider boundary too: never retain a partial scalar. */
static int opal_site_bytes(const char *site) {
    int bytes = 0;
    while (bytes < OPAL_ERROR_ORIGIN_BYTES && site[bytes]) ++bytes;
    while (bytes && ((unsigned char)site[bytes] & 0xc0) == 0x80) --bytes;
    return bytes;
}

static void opal_error_snapshot_origin(OpalErrorMeta *meta, const char *origin) {
    if (meta->observed_origin) return;
    if (!origin) origin = "runtime operation";
    size_t length = (size_t)opal_site_bytes(origin);
    meta->observed_origin = malloc(length + 1);
    if (!meta->observed_origin) opal_runtime_error("out of memory recording failure origin");
    memcpy(meta->observed_origin, origin, length);
    meta->observed_origin[length] = 0;
}

/* Only the observed share receives provenance. A guard can recover, pass
 * the error elsewhere or later propagate it; no sticky task label should
 * affect another error. Further relay hops reuse the first snapshot. */
char *opal_std_error_observed(char *error, const char *origin) {
    if (!error || !origin) return error;
    OpalErrorMeta *meta = opal_error_find_meta(error);
    if (meta && (meta->observed_origin || meta->supervision)) return error;
    char *owned = opal_error_clone_identity(error, &meta);
    if (!owned) opal_runtime_error("out of memory preserving failure origin");
    opal_error_snapshot_origin(meta, origin);
    opal_string_release(error);
    return owned;
}

/* Consume the application's original error share and return a private
 * identity with the same variant, cause and bounded suppression metadata. */
char *opal_error_supervised(char *error, const char *origin, const char *site, const char *wait) {
    OpalErrorMeta *meta = NULL;
    char *owned = opal_error_clone_identity(error, &meta);
    if (!owned) opal_runtime_error("out of memory annotating supervised error");
    opal_string_release(error);
    /* Origin follows the error. The interrupted wait and its supervisor
     * belong to this delivery only, never to an earlier owner. */
    opal_error_snapshot_origin(meta, origin);
    char report[OPAL_ERROR_SUPERVISION_BYTES];
    int length = snprintf(report, sizeof(report), "  Origin: %s\n  Supervised by: %.*s%s%.*s\n",
        meta->observed_origin, opal_site_bytes(site), site,
        wait ? "\n  Interrupted wait: " : "", wait ? opal_site_bytes(wait) : 0, wait ? wait : "");
    if (length < 0 || (size_t)length >= sizeof(report)) abort();
    free(meta->supervision);
    meta->supervision = malloc((size_t)length + 1);
    if (!meta->supervision) opal_runtime_error("out of memory recording failure context");
    memcpy(meta->supervision, report, (size_t)length + 1);
    return owned;
}

const char *opal_std_error_supervision_context(const char *error) {
    const OpalErrorMeta *meta = opal_error_find_meta(error);
    return meta ? meta->supervision : NULL;
}

/* Render borrowed identities in suppression order while the root still
 * owns the entire graph. A completed, unread child can itself have cleanup
 * failures. Bound the traversal independently of provider metadata. */
static void opal_report_suppressed(const char *name, int depth, size_t *remaining) {
    if (!*remaining) return;
    size_t bytes = strnlen(name, *remaining);
    size_t overhead = (size_t)depth * 2 + sizeof("Suppressed: ");
    if (depth > OPAL_ERROR_GRAPH_RECURSION_LIMIT || bytes + overhead > *remaining) {
        fputs("  [suppressed diagnostics truncated]\n", stderr);
        *remaining = 0;
        return;
    }
    *remaining -= bytes + overhead;
    fprintf(stderr, "%*sSuppressed: %s\n", depth * 2, "", name);
    const OpalErrorMeta *meta = opal_error_find_meta(name);
    if (!meta) return;
    for (int64_t i = 0; i < meta->suppressed_count; ++i)
        opal_report_suppressed(meta->suppressed[i], depth + 1, remaining);
}

static void opal_report_failure(const char* message) {
    fprintf(stderr, "%s\n", message != NULL ? message : "Runtime error");
    OpalErrorMeta *meta = message ? opal_error_find_meta(message) : NULL;
    if (meta && meta->supervision) fputs(meta->supervision, stderr);
    if (meta) {
        size_t remaining = OPAL_ERROR_MAX_BYTES;
        for (int64_t i = 0; i < meta->suppressed_count; ++i)
            opal_report_suppressed(meta->suppressed[i], 1, &remaining);
    }
}

/* Entry packets transfer ownership. Report before retirement so suppression
 * and provider context are still live, then return to the wrapper for module
 * teardown. Checked images must not exit the hosting process. */
int32_t opal_std_entry_status(char *message) {
    if (!message) return 0;
    opal_report_failure(message);
    opal_string_release(message);
    return 1;
}

void opal_runtime_error(const char *message) {
    opal_report_failure(message);
    exit(1);
}

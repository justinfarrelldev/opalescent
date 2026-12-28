#ifndef OPAL_ISOLATED_VALUE_H
#define OPAL_ISOLATED_VALUE_H
#include <stdint.h>

/* Payloads inside the isolated v1 envelope, independent of host ABI and RC. */
typedef enum {
    OPAL_ISOLATED_VOID = 1, OPAL_ISOLATED_BOOL = 2,
    OPAL_ISOLATED_I8 = 3, OPAL_ISOLATED_I16 = 4, OPAL_ISOLATED_I32 = 5, OPAL_ISOLATED_I64 = 6,
    OPAL_ISOLATED_U8 = 7, OPAL_ISOLATED_U16 = 8, OPAL_ISOLATED_U32 = 9, OPAL_ISOLATED_U64 = 10,
    OPAL_ISOLATED_F32 = 11, OPAL_ISOLATED_F64 = 12, OPAL_ISOLATED_TEXT = 13,
} OpalIsolatedValueType;

/* Encoders return 1 on success, or 0 with *size zero and no publishable
 * bytes. A NULL destination only measures, still respecting capacity. */
/* A tuple is exactly the ordered tags and values declared by its thunk.
 * Words contain zero-extended bits (including bitcast floats), or the byte
 * length of a text span. Text slots are read only for TEXT. For C strings,
 * the bounded length helper returns UINT64_MAX on NULL or oversize input. */
uint64_t opal_isolated_text_size(const char *text);
int32_t opal_isolated_values_encode(const uint8_t *types, const uint64_t *words,
    const char *const *texts, uint64_t count, uint8_t *bytes, uint64_t capacity, uint64_t *size);
/* For nonempty tuples provide all three arrays. Output arrays start zero;
 * success gives the receiver an owned share of each text, while failure
 * restores zero with nothing to release. Packet bytes are never retained. */
int32_t opal_isolated_values_decode(const uint8_t *bytes, uint64_t size,
    const uint8_t *types, uint64_t count, uint64_t *words, char **texts);

typedef struct {
    const char *family; /* Canonical source family, or NULL for an exact bare name. */
    const char *name;
} OpalIsolatedErrorType;

/* A thunk supplies exact primary family/name pairs, not display prefixes.
 * For a familyless legacy provider whose sole declared error is known,
 * instead supply that declaration as legacy_type on both sides and use an
 * empty exact table. The detail is retained verbatim, never used as a tag.
 * Causes and suppressed errors retain their own identities independently
 * of the primary declaration. Decoding returns an owned error or NULL. */
uint64_t opal_isolated_error_limit(void);
int32_t opal_isolated_error_encode(const char *error, const char *legacy_type,
    uint8_t *bytes, uint64_t capacity, uint64_t *size);
int32_t opal_isolated_error_decode(const uint8_t *bytes, uint64_t size,
    const OpalIsolatedErrorType *expected, uint64_t count, const char *legacy_type, char **error);
#endif

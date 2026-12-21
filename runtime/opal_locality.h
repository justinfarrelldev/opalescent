/* Scheduler-local, pre-authorized host snapshot. No platform callback, file,
 * location service or network request can run on the scheduler. Hosts must
 * clear the snapshot at revocation, expiry and the end of the current run. */
#ifndef OPAL_LOCALITY_H
#define OPAL_LOCALITY_H
#include "opal_locality_host.h"

extern uint64_t opal_std_root_generation;
static OPAL_THREAD_LOCAL uint64_t opal_locality_generation;
static OPAL_THREAD_LOCAL OpalLocalitySnapshot opal_locality;

void opal_std_install_locality(const OpalLocalitySnapshot *snapshot) {
    opal_locality_generation = opal_std_root_generation;
    opal_locality = (OpalLocalitySnapshot){0};
    if (!snapshot) return;
    switch (snapshot->status) {
    case OPAL_LOCALITY_READY:
        opal_locality = *snapshot;
        break;
    case OPAL_LOCALITY_UNAVAILABLE:
    case OPAL_LOCALITY_DENIED:
        opal_locality.status = snapshot->status;
        break;
    default:
        break;
    }
}

_Bool opal_std_locality_supported(void) {
    /* A repeatable image may run again on the same owner thread. */
    if (opal_locality_generation != opal_std_root_generation) opal_std_install_locality(NULL);
    return opal_locality.status != OPAL_LOCALITY_UNSUPPORTED;
}

/* Both fields together, including the optional comma, fit the weather
 * adapter's 96-scalar limit. Never truncate or interpret opaque host text. */
static int opal_locality_name(const char *field, size_t *remaining) {
    const char *end = memchr(field, 0, OPAL_LOCALITY_FIELD_BYTES);
    if (!end) return 0;
    int named = 0;
    while (field < end) {
        if (!*remaining) return 0;
        --*remaining;
        unsigned char first = (unsigned char)*field;
        if (first == ' ' || first == '-' || first == '.' || first == '\'') {
            ++field;
            continue;
        }
        size_t width = first < 0x80 ? 1 : first < 0xe0 ? 2 : first < 0xf0 ? 3 : 4;
        if ((size_t)(end - field) < width) return 0;
        char scalar[5] = {0};
        memcpy(scalar, field, width);
        if (!opal_std_string_is_unicode_letter(scalar)) return 0;
        named = 1;
        field += width;
    }
    return named;
}

OpalSplitResult opal_std_approximate_locality(_Bool consent) {
    if (!consent) return (OpalSplitResult){NULL, "LocalityDeniedError"};
    if (!opal_std_locality_supported())
        return (OpalSplitResult){NULL, "LocalityUnsupportedError"};
    if (opal_locality.status == OPAL_LOCALITY_DENIED)
        return (OpalSplitResult){NULL, "LocalityDeniedError"};
    int region = opal_locality.region[0] != 0;
    size_t remaining = region ? 95 : 96;
    if (opal_locality.status != OPAL_LOCALITY_READY ||
        !opal_locality_name(opal_locality.city, &remaining) ||
        (region && !opal_locality_name(opal_locality.region, &remaining)))
        return (OpalSplitResult){NULL, "LocalityUnavailableError"};

    size_t count = region ? 2 : 1;
    void *array = opal_array_alloc(sizeof(char *), _Alignof(char *), 0, count, drop_split_lines);
    if (!array) return (OpalSplitResult){NULL, "AllocationFailureError"};
    char **fields = opal_array_data(array, _Alignof(char *));
    for (size_t i = 0; i < count; ++i) {
        const char *name = i ? opal_locality.region : opal_locality.city;
        FsStringResult field = opal_text_copy(name, strlen(name));
        if (field.error) {
            opal_rc_dec(array);
            return (OpalSplitResult){NULL, field.error};
        }
        fields[i] = field.value;
        opal_array_set_len(array, i + 1);
    }
    return (OpalSplitResult){array, NULL};
}
#endif

#ifndef OPAL_LOCALITY_HOST_H
#define OPAL_LOCALITY_HOST_H

/* Host-only input: bounded UTF-8 city and optional region, no coordinates. */
enum { OPAL_LOCALITY_FIELD_BYTES = 96 * 4 + 1 };
typedef enum {
    OPAL_LOCALITY_UNSUPPORTED, OPAL_LOCALITY_DENIED,
    OPAL_LOCALITY_UNAVAILABLE, OPAL_LOCALITY_READY
} OpalLocalityStatus;
typedef struct {
    OpalLocalityStatus status;
    char city[OPAL_LOCALITY_FIELD_BYTES];
    char region[OPAL_LOCALITY_FIELD_BYTES];
} OpalLocalitySnapshot;
void opal_std_install_locality(const OpalLocalitySnapshot *snapshot);
_Bool opal_std_locality_supported(void);
#endif

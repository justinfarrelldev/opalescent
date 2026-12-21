/* No device APIs or internet. Model the owner thread of an embedding host. */
#include "../runtime/opal_string.c"
#include <assert.h>
#include <pthread.h>

static void failure(int consent, const char *expected) {
    OpalSplitResult result = opal_std_approximate_locality(consent);
    assert(!result.value && result.error && strcmp(result.error, expected) == 0);
}

static void *unrelated_owner(void *unused) {
    (void)unused;
    assert(!opal_std_locality_supported());
    failure(1, "LocalityUnsupportedError");
    return NULL;
}

static void invalid(const char *city, const char *region) {
    OpalLocalitySnapshot snapshot = {.status = OPAL_LOCALITY_READY};
    strcpy(snapshot.city, city);
    strcpy(snapshot.region, region);
    opal_std_install_locality(&snapshot);
    failure(1, "LocalityUnavailableError");
}

int main(void) {
    failure(0, "LocalityDeniedError");
    failure(1, "LocalityUnsupportedError");
    OpalLocalitySnapshot snapshot = {.status = OPAL_LOCALITY_DENIED};
    opal_std_install_locality(&snapshot);
    assert(opal_std_locality_supported());
    failure(1, "LocalityDeniedError");
    snapshot.status = OPAL_LOCALITY_UNAVAILABLE;
    opal_std_install_locality(&snapshot);
    failure(1, "LocalityUnavailableError");
    snapshot.status = OPAL_LOCALITY_READY;
    memset(snapshot.city, 'a', sizeof snapshot.city);
    opal_std_install_locality(&snapshot);
    failure(1, "LocalityUnavailableError");
    invalid("", "FL");
    invalid("....", "");
    invalid("Orlando", "FL\033[2J");
    invalid("２８.５４", "８１.３８");
    invalid("a\xc0\x80", "");
    invalid("a\xf0\x9f", "");
    invalid("a,b", "c");
    strcpy(snapshot.city, "São Paulo");
    strcpy(snapshot.region, "SP");
    opal_std_install_locality(&snapshot);
    pthread_t child;
    assert(!pthread_create(&child, NULL, unrelated_owner, NULL));
    assert(!pthread_join(child, NULL));
    failure(0, "LocalityDeniedError");
    opal_std_install_locality(&snapshot);
    strcpy(snapshot.city, "東京");
    snapshot.region[0] = 0;
    OpalSplitResult first = opal_std_approximate_locality(1);
    assert(!first.error && opal_array_len(first.value) == 2);
    char **fields = opal_array_data(first.value, _Alignof(char *));
    assert(!strcmp(fields[0], "São Paulo") && !strcmp(fields[1], "SP"));
    opal_std_install_locality(&snapshot);
    OpalSplitResult second = opal_std_approximate_locality(1);
    assert(!second.error && opal_array_len(second.value) == 1);
    opal_std_install_locality(NULL);
    assert(!opal_std_locality_supported());
    assert(!strcmp(fields[0], "São Paulo"));
    assert(!strcmp(*(char **)opal_array_data(second.value, _Alignof(char *)), "東京"));
    opal_rc_dec(first.value);
    opal_rc_dec(second.value);
    opal_std_install_locality(&snapshot);
    opal_rc_release_module_roots();
    failure(1, "LocalityUnsupportedError");
    assert(!registered_string_count);
    return 0;
}

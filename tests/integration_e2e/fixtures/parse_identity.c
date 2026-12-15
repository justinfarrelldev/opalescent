/* A single worker can have multiple completed parse failures awaiting
 * observation. Neither creating nor releasing a sibling may change a packet. */
#include "opal_runtime.h"
#include <assert.h>
#include <string.h>

int main(void) {
    ParseResultI64 first = string_to_int64("alpha");
    ParseResultI64 second = string_to_int64("17z");
    assert(first.error && second.error);
    assert(strcmp(first.error, "invalid digit 'a' in input") == 0);
    assert(strcmp(second.error, "invalid digit 'z' in input") == 0);
    opal_string_release((char *)second.error);
    assert(strcmp(first.error, "invalid digit 'a' in input") == 0);
    opal_string_release((char *)first.error);
    return 0;
}

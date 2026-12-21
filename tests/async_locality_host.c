/* Only linked into the isolated synthetic locality scenario. */
#include "../runtime/opal_locality_host.h"
__attribute__((constructor)) static void test_location_host(void) {
    const OpalLocalitySnapshot place = {
        .status = OPAL_LOCALITY_READY, .city = "Orlando", .region = "FL"
    };
    opal_std_install_locality(&place);
}

/* Deliberately bypass every language mock and adapter. Opening a socket
 * needs no address and sends no packets, even in a broken worker. */
#include "opal_testing_lifecycle.h"
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/socket.h>
#include <unistd.h>

static void require_denied(int family, int type) {
    int fd = socket(family, type, 0);
    if (fd >= 0) {
        close(fd);
        _Exit(83);
    }
    if (errno != EACCES) _Exit(84);
}

int __real_opal_test_run_case(const OpalTestCaseDescriptor *, OpalTestLifecycleResult *);
int __wrap_opal_test_run_case(const OpalTestCaseDescriptor *descriptor, OpalTestLifecycleResult *result) {
    require_denied(AF_INET, SOCK_STREAM);
    require_denied(AF_INET6, SOCK_STREAM);
    require_denied(AF_INET, SOCK_DGRAM);
    require_denied(AF_INET6, SOCK_DGRAM);
    FILE *log = fopen(getenv("OPAL_OFFLINE_AUDIT"), "a");
    if (!log || fputs("denied\n", log) < 0 || fclose(log)) _Exit(85);
    return __real_opal_test_run_case(descriptor, result);
}

/* Best effort only: readiness does not reserve space. Never change the
 * application's shared open-file flags or enter its stdio locks. The caller
 * blocks SIGPIPE before invoking this single-attempt writer. */
#ifndef OPAL_ASYNC_DIAGNOSTIC_SINK_H
#define OPAL_ASYNC_DIAGNOSTIC_SINK_H
#if defined(__linux__) || defined(__APPLE__)
#include <fcntl.h>
#include <signal.h>
#include <pthread.h>
#include <sys/stat.h>
#include <unistd.h>

static inline int opal_diagnostic_try_write(int stream, const char *bytes, size_t length) {
    struct stat sink, actual;
    if (fstat(stream, &sink) || (!S_ISFIFO(sink.st_mode) && !isatty(stream))) return 0;
#if defined(__APPLE__)
    /* /dev/fd on Darwin duplicates the open description. Reopen the terminal
     * by name instead; there is no independent nonblocking pipe view here. */
    char path[1024];
    if (!isatty(stream) || ttyname_r(stream, path, sizeof(path))) return 0;
#else
    const char *path = stream == STDERR_FILENO ? "/proc/self/fd/2" : "/proc/self/fd/1";
#endif
    int fd = open(path, O_WRONLY | O_CLOEXEC | O_NONBLOCK | O_NOCTTY);
    if (fd < 0) return 0;
    int same = !fstat(fd, &actual) && actual.st_dev == sink.st_dev && actual.st_ino == sink.st_ino;
    int sent = same && write(fd, bytes, length) == (ssize_t)length;
    close(fd);
    return sent;
}
#endif
#endif

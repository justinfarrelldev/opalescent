/* File actions run in the child, so concurrent opens by other host threads
 * cannot race an enumeration of the parent's descriptor table. */
#ifndef OPAL_ISOLATED_POSIX_H
#define OPAL_ISOLATED_POSIX_H

#include <stdint.h>
#define OPAL_ISOLATED_POSIX 0
#if defined(__linux__) && defined(__GLIBC__)
#if __GLIBC_PREREQ(2, 34)
#undef OPAL_ISOLATED_POSIX
#define OPAL_ISOLATED_POSIX 1
#endif
#endif

#define OPAL_ISOLATED_CHILD_ARGUMENT "--opal-isolated-child-v1"

#if OPAL_ISOLATED_POSIX
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <spawn.h>
#include <sys/socket.h>
#include <sys/wait.h>
#include <unistd.h>

enum { OPAL_ISOLATED_CHILD_DATA = 3, OPAL_ISOLATED_CHILD_DIAGNOSTICS = 4, OPAL_ISOLATED_CLOSE_FROM = 5 };

/* The offline native worker denies network send syscalls, even on local
 * socketpairs. Write only to our connected, nonblocking IPC endpoints. Keep
 * the sandbox unchanged and emulate MSG_NOSIGNAL without changing the host's
 * signal disposition or consuming an already pending SIGPIPE. */
static inline ssize_t opal_isolated_write_ipc(int fd, const void *bytes, size_t size) {
#ifdef OPAL_VIRTUAL_TEST_REPLAY
    sigset_t pipe, saved, pending;
    sigemptyset(&pipe);
    sigaddset(&pipe, SIGPIPE);
    int status = pthread_sigmask(SIG_BLOCK, &pipe, &saved);
    if (status) { errno = status; return -1; }
    ssize_t written = -1;
    if (!sigpending(&pending)) {
        written = write(fd, bytes, size);
        if (written < 0 && errno == EPIPE && !sigismember(&pending, SIGPIPE)) {
            struct timespec immediate = {0};
            while (sigtimedwait(&pipe, NULL, &immediate) < 0 && errno == EINTR) {}
            errno = EPIPE;
        }
    }
    int failure = errno;
    if (pthread_sigmask(SIG_SETMASK, &saved, NULL)) abort();
    errno = failure;
    return written;
#else
    return send(fd, bytes, size, MSG_DONTWAIT | MSG_NOSIGNAL);
#endif
}
typedef struct { pid_t pid; int data, diagnostics; } OpalIsolatedProcess;

static inline void opal_isolated_close(int *fd) {
    if (*fd >= 0) close(*fd);
    *fd = -1;
}

static inline int opal_isolated_launch_actions(posix_spawn_file_actions_t *actions,
                                               int data, int diagnostics) {
    int status;
    if ((status = posix_spawn_file_actions_addopen(actions, STDIN_FILENO, "/dev/null", O_RDWR | O_NOCTTY, 0)) ||
        (status = posix_spawn_file_actions_adddup2(actions, STDIN_FILENO, STDOUT_FILENO)) ||
        (status = posix_spawn_file_actions_adddup2(actions, STDIN_FILENO, STDERR_FILENO)) ||
        (status = posix_spawn_file_actions_adddup2(actions, data, OPAL_ISOLATED_CHILD_DATA)) ||
        (status = posix_spawn_file_actions_adddup2(actions, diagnostics, OPAL_ISOLATED_CHILD_DIAGNOSTICS)))
        return status;
    return posix_spawn_file_actions_addclosefrom_np(actions, OPAL_ISOLATED_CLOSE_FROM);
}

static inline int opal_isolated_exec(OpalIsolatedProcess *process, const char *image,
                                     int data, int diagnostics) {
    posix_spawn_file_actions_t actions;
    posix_spawnattr_t attributes;
    int status = posix_spawn_file_actions_init(&actions);
    if (status) return status;
    status = opal_isolated_launch_actions(&actions, data, diagnostics);
    if (!status && !(status = posix_spawnattr_init(&attributes))) {
        sigset_t mask, defaults;
        sigemptyset(&mask);
        sigfillset(&defaults);
        char *const args[] = {(char *)image, OPAL_ISOLATED_CHILD_ARGUMENT, NULL};
        char *const environment[] = {NULL};
        if (!(status = posix_spawnattr_setsigmask(&attributes, &mask)) &&
            !(status = posix_spawnattr_setsigdefault(&attributes, &defaults)) &&
            !(status = posix_spawnattr_setflags(&attributes, POSIX_SPAWN_SETSID |
                                               POSIX_SPAWN_SETSIGMASK | POSIX_SPAWN_SETSIGDEF)))
            status = posix_spawn(&process->pid, image, &actions, &attributes, args, environment);
        posix_spawnattr_destroy(&attributes);
    }
    posix_spawn_file_actions_destroy(&actions);
    return status;
}

static inline int opal_isolated_child_wait_policy(void) {
    struct sigaction child;
    if (sigaction(SIGCHLD, NULL, &child)) return errno;
    return child.sa_handler == SIG_DFL && !(child.sa_flags & SA_NOCLDWAIT) ? 0 : ENOTSUP;
}

static inline int opal_isolated_open_channel(int type, int fds[2]) {
    if (socketpair(AF_UNIX, type | SOCK_CLOEXEC | SOCK_NONBLOCK, 0, fds)) return errno;
    /* A host that raced the stdio check must not get a published channel. */
    return fds[0] > STDERR_FILENO && fds[1] > STDERR_FILENO ? 0 : EBADF;
}

static inline int opal_isolated_spawn(OpalIsolatedProcess *process, const char *image) {
    *process = (OpalIsolatedProcess){.data = -1, .diagnostics = -1};
    if (!image || image[0] != '/') return EINVAL;
    int status = opal_isolated_child_wait_policy();
    if (status) return status;
    /* The host must keep these occupied, not merely open them on demand. */
    for (int fd = STDIN_FILENO; fd <= STDERR_FILENO; ++fd)
        if (fcntl(fd, F_GETFD) < 0) return errno;

    int data[2] = {-1, -1}, diagnostics[2] = {-1, -1};
    int child_data = -1, child_diagnostics = -1, diagnostic_capacity = 8192;
    if ((status = opal_isolated_open_channel(SOCK_STREAM, data)) ||
        (status = opal_isolated_open_channel(SOCK_SEQPACKET, diagnostics)) ||
        setsockopt(diagnostics[1], SOL_SOCKET, SO_SNDBUF, &diagnostic_capacity, sizeof(diagnostic_capacity)) ||
        (child_data = fcntl(data[1], F_DUPFD_CLOEXEC, OPAL_ISOLATED_CLOSE_FROM)) < 0 ||
        (child_diagnostics = fcntl(diagnostics[1], F_DUPFD_CLOEXEC, OPAL_ISOLATED_CLOSE_FROM)) < 0) {
        if (!status) status = errno;
    } else {
        status = opal_isolated_exec(process, image, child_data, child_diagnostics);
    }
    opal_isolated_close(&child_data);
    opal_isolated_close(&child_diagnostics);
    opal_isolated_close(&data[1]);
    opal_isolated_close(&diagnostics[1]);
    if (status) {
        opal_isolated_close(&data[0]);
        opal_isolated_close(&diagnostics[0]);
    }
    process->data = data[0];
    process->diagnostics = diagnostics[0];
    return status;
}
#endif
#endif

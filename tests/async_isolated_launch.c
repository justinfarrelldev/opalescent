#define _GNU_SOURCE
#include "../runtime/opal_isolated_posix.h"
#include <assert.h>
#include <poll.h>
#include <stdbool.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>

#if !OPAL_ISOLATED_POSIX
#error launch probe needs the supported production launch platform
#endif

static int child(void) {
    struct stat null_input, sink;
    char byte;
    assert(getsid(0) == getpid());
    assert(read(STDIN_FILENO, &byte, 1) == 0);
    assert(fstat(STDIN_FILENO, &null_input) == 0 && S_ISCHR(null_input.st_mode));
    for (int fd = STDOUT_FILENO; fd <= STDERR_FILENO; ++fd) {
        assert(fstat(fd, &sink) == 0 && sink.st_rdev == null_input.st_rdev);
        assert(write(fd, "raw output", 10) == 10);
    }
    assert(fcntl(100, F_GETFD) == -1 && errno == EBADF);
    assert(fcntl(511, F_GETFD) == -1 && errno == EBADF);
    assert(getenv("OPAL_ISOLATED_PROBE_LEAK") == NULL);
    assert(send(OPAL_ISOLATED_CHILD_DATA, "D", 1, MSG_NOSIGNAL) == 1);
    assert(send(OPAL_ISOLATED_CHILD_DIAGNOSTICS, "G", 1, MSG_NOSIGNAL) == 1);
    return 0;
}

static void expect_byte(int fd, char expected) {
    struct pollfd ready = {fd, POLLIN, 0};
    char actual = 0;
    assert(poll(&ready, 1, 3000) == 1);
    assert(recv(fd, &actual, 1, 0) == 1 && actual == expected);
}

static void reject_closed_stdio(const char *image) {
    for (int fd = STDIN_FILENO; fd <= STDERR_FILENO; ++fd) {
        int saved = fcntl(fd, F_DUPFD_CLOEXEC, OPAL_ISOLATED_CLOSE_FROM);
        assert(saved >= OPAL_ISOLATED_CLOSE_FROM && close(fd) == 0);
        OpalIsolatedProcess process;
        int status = opal_isolated_spawn(&process, image);
        bool still_closed = fcntl(fd, F_GETFD) == -1 && errno == EBADF;
        if (!status) {
            assert(waitpid(process.pid, NULL, 0) == process.pid);
            opal_isolated_close(&process.data);
            opal_isolated_close(&process.diagnostics);
        }
        assert(dup2(saved, fd) == fd && close(saved) == 0);
        assert(status == EBADF && still_closed);
        assert(!process.pid && process.data == -1 && process.diagnostics == -1);
    }
}

int main(int argc, char **argv) {
    if (argc == 2 && !strcmp(argv[1], OPAL_ISOLATED_CHILD_ARGUMENT)) return child();
    assert(argc == 1);
    int unrelated[2];
    assert(socketpair(AF_UNIX, SOCK_STREAM, 0, unrelated) == 0);
    assert(dup2(unrelated[0], 100) == 100);
    assert(dup2(unrelated[1], 511) == 511);
    assert(setenv("OPAL_ISOLATED_PROBE_LEAK", "parent only", 1) == 0);

    OpalIsolatedProcess process;
    assert(opal_isolated_spawn(&process, "/no-such-opalescent-image") == ENOENT);
    assert(opal_isolated_spawn(&process, "./relative-image") == EINVAL);
    struct sigaction ignore = {.sa_handler = SIG_IGN}, original;
    assert(sigaction(SIGCHLD, &ignore, &original) == 0);
    assert(opal_isolated_spawn(&process, argv[0]) == ENOTSUP);
    struct sigaction no_wait = {.sa_handler = SIG_DFL, .sa_flags = SA_NOCLDWAIT};
    assert(sigaction(SIGCHLD, &no_wait, NULL) == 0);
    assert(opal_isolated_spawn(&process, argv[0]) == ENOTSUP);
    assert(sigaction(SIGCHLD, &original, NULL) == 0);
    reject_closed_stdio(argv[0]);

    assert(opal_isolated_spawn(&process, argv[0]) == 0);
    expect_byte(process.data, 'D');
    expect_byte(process.diagnostics, 'G');
    int status;
    assert(waitpid(process.pid, &status, 0) == process.pid);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);
    assert(waitpid(process.pid, &status, WNOHANG) == -1 && errno == ECHILD);
    close(process.data);
    close(process.diagnostics);
    close(100);
    close(511);
    close(unrelated[0]);
    close(unrelated[1]);
    return 0;
}

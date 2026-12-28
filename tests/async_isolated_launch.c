#define _GNU_SOURCE
#include "../runtime/opal_isolated_posix.h"
#include <assert.h>
#include <poll.h>
#include <pty.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/un.h>
#include <termios.h>

#if !OPAL_ISOLATED_POSIX
#error launch probe needs the supported production launch platform
#endif

enum { UNRELATED_LOW = 100, LISTENER = 101, PTY_MASTER = 102, PTY_SLAVE = 103, UNRELATED_HIGH = 511 };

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
    assert(fcntl(LISTENER, F_GETFD) == -1 && errno == EBADF);
    assert(fcntl(PTY_MASTER, F_GETFD) == -1 && errno == EBADF);
    assert(fcntl(PTY_SLAVE, F_GETFD) == -1 && errno == EBADF);
    assert(fcntl(UNRELATED_LOW, F_GETFD) == -1 && errno == EBADF);
    assert(fcntl(UNRELATED_HIGH, F_GETFD) == -1 && errno == EBADF);
    assert(getenv("OPAL_ISOLATED_PROBE_LEAK") == NULL);
    assert(send(OPAL_ISOLATED_CHILD_DATA, "D", 1, MSG_NOSIGNAL) == 1);
    assert(send(OPAL_ISOLATED_CHILD_DIAGNOSTICS, "\033", 1, MSG_NOSIGNAL) == 1);
    return 0;
}

static void expect_readable(int fd) {
    struct pollfd ready = {fd, POLLIN, 0};
    assert(poll(&ready, 1, 3000) == 1 && (ready.revents & POLLIN));
}

static void expect_byte(int fd, char expected) {
    char actual = 0;
    expect_readable(fd);
    assert(read(fd, &actual, 1) == 1);
    assert(actual == expected);
}

static void expose_inheritable(int source, int destination) {
    if (source != destination) {
        assert(dup2(source, destination) == destination && close(source) == 0);
    }
    /* A passing spawn must close the handle, not rely on close-on-exec. */
    assert(fcntl(destination, F_SETFD, 0) == 0);
}

static void open_private_listener(void) {
    int listener = socket(AF_UNIX, SOCK_STREAM, 0);
    assert(listener >= 0);
    /* Private abstract namespace: a real listener without a network device
     * or a socket file that survives an assertion failure. */
    struct sockaddr_un address = {.sun_family = AF_UNIX};
    int length = snprintf(address.sun_path + 1, sizeof(address.sun_path) - 1,
                          "opal-isolated-launch-%ld", (long)getpid());
    assert(length > 0 && (size_t)length < sizeof(address.sun_path) - 1);
    assert(bind(listener, (const struct sockaddr *)&address,
                (socklen_t)(offsetof(struct sockaddr_un, sun_path) + 1 + (size_t)length)) == 0);
    assert(listen(listener, 1) == 0);
    expose_inheritable(listener, LISTENER);
}

static void expect_live_listener(void) {
    int accepting = 0;
    socklen_t size = sizeof(accepting);
    assert(getsockopt(LISTENER, SOL_SOCKET, SO_ACCEPTCONN, &accepting, &size) == 0 && accepting == 1);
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

static void launch_with_live_resources(const char *image) {
    open_private_listener();
    expect_live_listener();
    int master, slave;
    assert(openpty(&master, &slave, NULL, NULL, NULL) == 0);
    /* Exercise the collision where installing the master would close the
     * original slave before it could be moved to its test descriptor. */
    if (master != PTY_MASTER && slave != PTY_MASTER) {
        expose_inheritable(slave, PTY_MASTER);
        slave = PTY_MASTER;
    }
    int safe_master = fcntl(master, F_DUPFD_CLOEXEC, PTY_SLAVE + 1);
    int safe_slave = fcntl(slave, F_DUPFD_CLOEXEC, PTY_SLAVE + 1);
    assert(safe_master >= 0 && safe_slave >= 0);
    assert(close(master) == 0 && close(slave) == 0);
    expose_inheritable(safe_master, PTY_MASTER);
    expose_inheritable(safe_slave, PTY_SLAVE);
    struct termios saved, raw, active;
    assert(tcgetattr(PTY_SLAVE, &saved) == 0);
    raw = saved;
    cfmakeraw(&raw);
    assert(tcsetattr(PTY_SLAVE, TCSANOW, &raw) == 0);
    assert(tcgetattr(PTY_SLAVE, &active) == 0 && !(active.c_lflag & (ICANON | ECHO)));
    assert(write(PTY_MASTER, "I", 1) == 1);
    expect_readable(PTY_SLAVE);

    /* Give the spawning host active PTY streams. The isolated image must
     * replace them and close both separately inherited terminal handles. */
    int original[STDERR_FILENO + 1];
    for (int fd = STDIN_FILENO; fd <= STDERR_FILENO; ++fd) {
        original[fd] = fcntl(fd, F_DUPFD_CLOEXEC, OPAL_ISOLATED_CLOSE_FROM);
        assert(original[fd] >= OPAL_ISOLATED_CLOSE_FROM && dup2(PTY_SLAVE, fd) == fd);
    }
    OpalIsolatedProcess process;
    int launched = opal_isolated_spawn(&process, image);
    for (int fd = STDIN_FILENO; fd <= STDERR_FILENO; ++fd) {
        assert(dup2(original[fd], fd) == fd && close(original[fd]) == 0);
    }
    assert(launched == 0);
    expect_byte(process.data, 'D');
    expect_byte(process.diagnostics, '\033');
    int status;
    assert(waitpid(process.pid, &status, 0) == process.pid);
    assert(WIFEXITED(status) && WEXITSTATUS(status) == 0);
    assert(waitpid(process.pid, &status, WNOHANG) == -1 && errno == ECHILD);
    opal_isolated_close(&process.data);
    opal_isolated_close(&process.diagnostics);

    /* The escape reached only the host diagnostic lane. Neither raw writes
     * nor that diagnostic may appear ahead of the host's own terminal byte. */
    expect_byte(PTY_SLAVE, 'I');
    assert(write(PTY_SLAVE, "P", 1) == 1);
    expect_byte(PTY_MASTER, 'P');
    struct pollfd output = {PTY_MASTER, POLLIN, 0};
    assert(poll(&output, 1, 0) == 0);
    expect_live_listener();
    assert(tcsetattr(PTY_SLAVE, TCSANOW, &saved) == 0);
    assert(close(PTY_SLAVE) == 0 && close(PTY_MASTER) == 0 && close(LISTENER) == 0);
}

int main(int argc, char **argv) {
    if (argc == 2 && !strcmp(argv[1], OPAL_ISOLATED_CHILD_ARGUMENT)) return child();
    assert(argc == 1);
    int unrelated[2];
    assert(socketpair(AF_UNIX, SOCK_STREAM, 0, unrelated) == 0);
    expose_inheritable(unrelated[0], UNRELATED_LOW);
    expose_inheritable(unrelated[1], UNRELATED_HIGH);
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

    launch_with_live_resources(argv[0]);
    assert(close(UNRELATED_LOW) == 0 && close(UNRELATED_HIGH) == 0);
    return 0;
}

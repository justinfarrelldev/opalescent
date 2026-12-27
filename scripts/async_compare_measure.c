#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <limits.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/resource.h>
#include <sys/wait.h>
#include <time.h>

static int64_t clock_ns(void) {
    struct timespec now;
    if (clock_gettime(CLOCK_MONOTONIC, &now) != 0) {
        perror("clock_gettime");
        exit(1);
    }
    return (int64_t)now.tv_sec * INT64_C(1000000000) + now.tv_nsec;
}

static int64_t cpu_ns(struct timeval cpu) {
    return (int64_t)cpu.tv_sec * INT64_C(1000000000) + (int64_t)cpu.tv_usec * 1000;
}

int main(int argc, char **argv) {
    if (argc < 3) {
        fputs("usage: async_compare_measure STATS_FD EXECUTABLE [ARG ...]\n", stderr);
        return 1;
    }
    char *end;
    errno = 0;
    long fd = strtol(argv[1], &end, 10);
    if (errno || end == argv[1] || *end || fd < 3 || fd > INT_MAX) {
        fputs("invalid benchmark stats descriptor\n", stderr);
        return 1;
    }
    if (fcntl((int)fd, F_SETFD, FD_CLOEXEC) == -1) {
        perror("benchmark stats descriptor");
        return 1;
    }

    // Linux can retain the spawning image's pre-exec RSS in wait4. Spawn from
    // this small executable, not the Python controller that launched it.
    extern char **environ;
    pid_t pid;
    int64_t started = clock_ns();
    int spawn_error = posix_spawn(&pid, argv[2], NULL, NULL, argv + 2, environ);
    if (spawn_error) {
        errno = spawn_error;
        perror("spawn benchmark");
        return 1;
    }
    int status;
    struct rusage usage;
    while (wait4(pid, &status, 0, &usage) == -1) {
        if (errno != EINTR) {
            perror("wait4 benchmark");
            return 1;
        }
    }
    int64_t wall = clock_ns() - started;
    int code = WIFEXITED(status) ? WEXITSTATUS(status) : -WTERMSIG(status);
    if (dprintf((int)fd, "%d %" PRId64 " %" PRId64 " %" PRId64 " %ld\n",
                code, wall, cpu_ns(usage.ru_utime), cpu_ns(usage.ru_stime), usage.ru_maxrss) < 0) {
        perror("write benchmark stats");
        return 1;
    }
    return 0;
}

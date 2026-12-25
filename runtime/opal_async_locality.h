/* The user grants permission in a desktop dialog. Only the validated city
 * and optional region cross back into the owner. No worker holds an RC value. */
#ifdef OPAL_DESKTOP_LOCATION
#include <spawn.h>
#include <sys/wait.h>
#include <fcntl.h>
#include <unistd.h>
extern char **environ;

typedef struct {
    OpalWorker worker;
    char recipient[254];
    char answer[2 * OPAL_LOCALITY_FIELD_BYTES + 8];
    int stop, done;
} OpalDevicePacket;

/* One dialog per owner; never pile up unanswered permission requests. */
static OPAL_THREAD_LOCAL int opal_device_busy;

static int opal_device_launch(OpalDevicePacket *packet, int pipes[2], pid_t *pid) {
    posix_spawnattr_t attr;
    posix_spawn_file_actions_t actions;
    if (posix_spawnattr_init(&attr)) return 0;
    if (posix_spawn_file_actions_init(&actions)) {
        posix_spawnattr_destroy(&attr);
        return 0;
    }
    char *args[] = {"/usr/bin/python3", "-I", "-S", "-B", "-c",
                    (char *)opal_device_program, packet->recipient, NULL};
    /* Use a private process group, a fixed executable and no shell. Neither
     * the provider nor its dialog may read or write the terminal frame. */
    sigset_t clear, defaults;
    int error = sigemptyset(&clear) || sigemptyset(&defaults) || sigaddset(&defaults, SIGTERM) ||
        posix_spawnattr_setsigmask(&attr, &clear) || posix_spawnattr_setsigdefault(&attr, &defaults) ||
        posix_spawnattr_setflags(&attr, POSIX_SPAWN_SETPGROUP | POSIX_SPAWN_SETSIGMASK |
                                       POSIX_SPAWN_SETSIGDEF) ||
        posix_spawnattr_setpgroup(&attr, 0) ||
        posix_spawn_file_actions_adddup2(&actions, pipes[1], STDOUT_FILENO) ||
        posix_spawn_file_actions_addopen(&actions, STDIN_FILENO, "/dev/null", O_RDONLY, 0) ||
        posix_spawn_file_actions_addopen(&actions, STDERR_FILENO, "/dev/null", O_WRONLY, 0) ||
        posix_spawn(pid, args[0], &actions, &attr, args, environ);
    posix_spawn_file_actions_destroy(&actions);
    posix_spawnattr_destroy(&attr);
    return !error;
}

static void opal_device_query(OpalDevicePacket *packet) {
    if (!opal_worker_can_reap()) {
        strcpy(packet->answer, "unsupported");
        return;
    }
    int pipes[2];
    if (pipe2(pipes, O_CLOEXEC | O_NONBLOCK)) return;
    pid_t pid;
    int started = opal_device_launch(packet, pipes, &pid);
    close(pipes[1]);
    if (!started) {
        close(pipes[0]);
        strcpy(packet->answer, "unsupported");
        return;
    }
    int status = 0, stopping = 0;
    int64_t began, now;
    int timed = opal_monotonic_time_ms(&began) == 0;
    for (;;) {
        pid_t finished = waitpid(pid, &status, WNOHANG);
        if (finished == pid) {
            if (!stopping && WIFEXITED(status) && WEXITSTATUS(status) == 0) {
                ssize_t count = read(pipes[0], packet->answer, sizeof(packet->answer));
                if (count <= 0 || (size_t)count == sizeof(packet->answer) ||
                    memchr(packet->answer, 0, (size_t)count)) packet->answer[0] = 0;
            }
            break;
        }
        if (finished < 0 && errno != EINTR) break;
        opal_worker_lock(&packet->worker);
        int stop = packet->stop;
        opal_worker_unlock(&packet->worker);
        if (!stopping && (stop || !timed || opal_monotonic_time_ms(&now) || now - began >= 15000)) {
            stopping = 1;
            /* The helper owns any dialog. Let it stop and reap the child
             * before acknowledging cancellation by exiting itself. */
            kill(pid, SIGTERM);
        }
        opal_sleep_ms(20);
    }
    close(pipes[0]);
}

static OPAL_WORKER_ENTRY opal_device_worker(void *data) {
    OpalDevicePacket *packet = data;
    opal_device_query(packet);
    opal_worker_lock(&packet->worker);
    packet->done = 1;
    opal_worker_unlock(&packet->worker);
    return 0;
}

static FsStringResult opal_device_decode(char *answer) {
    if (!strcmp(answer, "denied")) return (FsStringResult){NULL, "LocalityDeniedError"};
    if (!strcmp(answer, "unsupported")) return (FsStringResult){NULL, "LocalityUnsupportedError"};
    FsStringResult invalid = {NULL, "LocalityUnavailableError"};
    if (strncmp(answer, "ready\t", 6)) return invalid;
    char *city = answer + 6, *split = strchr(city, '\t');
    if (!split) return invalid;
    *split = 0;
    char *region = split + 1;
    OpalLocalitySnapshot snapshot = {0};
    size_t first = strlen(city), last = strlen(region);
    if (first >= sizeof(snapshot.city) || last >= sizeof(snapshot.region)) return invalid;
    memcpy(snapshot.city, city, first);
    memcpy(snapshot.region, region, last);
    size_t remaining = last ? 95 : 96;
    if (!opal_locality_name(snapshot.city, &remaining) ||
        (last && !opal_locality_name(snapshot.region, &remaining))) return invalid;
    if (last) *split = ',';
    return opal_text_copy(city, strlen(city));
}
#endif

typedef struct {
    OpalAsyncTimer poll;
    char recipient[254];
#ifdef OPAL_DESKTOP_LOCATION
    OpalDevicePacket *packet;
#endif
} OpalDeviceRequest;

static int32_t opal_device_step(void *data) {
    OpalDeviceRequest *request = data;
    OpalAsyncTimer *timer = &request->poll;
    int stop = opal_async_cancel_requested();
    timer->result.error = "LocalityUnsupportedError";
#ifdef OPAL_DESKTOP_LOCATION
    if (!request->packet && !stop && !opal_running_queue->virtual_time && request->recipient[0]) {
        if (opal_device_busy) timer->result.error = "LocalityUnavailableError";
        else {
            request->packet = calloc(1, sizeof(*request->packet));
            if (!request->packet) timer->result.error = "AllocationFailureError";
            else {
                opal_device_busy = 1;
                strcpy(request->packet->recipient, request->recipient);
                if (!opal_worker_try_start(&request->packet->worker, opal_device_worker, request->packet)) {
                    free(request->packet);
                    request->packet = NULL;
                    opal_device_busy = 0;
                    timer->result.error = "LocalityUnavailableError";
                }
            }
        }
    }
    OpalDevicePacket *packet = request->packet;
    if (packet) {
        opal_worker_lock(&packet->worker);
        packet->stop = stop;
        int done = packet->done;
        opal_worker_unlock(&packet->worker);
        if (!done) {
            timer->armed = 0;
            timer->drain_on_stop = 1;
            timer->duration = 20;
            return OPAL_ASYNC_TIMER;
        }
        opal_worker_join(&packet->worker);
        opal_device_busy = 0;
        if (!stop) {
            FsStringResult result = opal_device_decode(packet->answer);
            timer->result.value = result.value;
            timer->result.error = result.error;
        }
        free(packet);
        request->packet = NULL;
    }
#endif
    if (stop) return OPAL_ASYNC_CANCELLED;
    opal_async_publish(data, &timer->result);
    return OPAL_ASYNC_DONE;
}

OpalAsyncTask *opal_async_request_locality(const char *recipient) {
    OpalAsyncTask *task = opal_async_new(sizeof(OpalDeviceRequest), opal_device_step);
    OpalDeviceRequest *request = opal_async_frame(task);
    size_t n = 0;
    while (n < sizeof(request->recipient) && recipient[n]) {
        char c = recipient[n++];
        if (!(c >= 'a' && c <= 'z') && !(c >= 'A' && c <= 'Z') &&
            !(c >= '0' && c <= '9') && c != '.' && c != '-') return task;
    }
    if (n < sizeof(request->recipient)) memcpy(request->recipient, recipient, n + 1);
    return task;
}

/* One standard input reader. A separate raw packet belongs to the worker
 * until join. Never prefetch past newline: the next line may belong to a
 * different operation or to the host after this executor returns. */
enum { OPAL_INPUT_LIMIT = 65536 };
typedef struct {
    OpalWorker worker;
    size_t length;
    int stopped, done, status;
    unsigned char bytes[OPAL_INPUT_LIMIT];
} OpalInputPacket;

typedef struct {
    OpalAsyncTimer poll;
    OpalInputPacket *packet;
} OpalInputRequest;

/* The executor acquires and releases the lease, never the worker. Distinct
 * checked images share the process stdin FILE on POSIX. Its lock is recursive,
 * so also exclude another task on this same executor thread. */
static OPAL_THREAD_LOCAL int opal_input_active;
#if OPAL_WINDOWS
static OPAL_THREAD_LOCAL HANDLE opal_input_lease;
#endif
static int opal_input_claim(void) {
    if (opal_input_active) return 0;
#if OPAL_WINDOWS
    /* Images need not share a CRT. Use a process-specific kernel object. */
    char name[80];
    snprintf(name, sizeof(name), "Local\\OpalescentInput-%lu", (unsigned long)GetCurrentProcessId());
    HANDLE lease = CreateSemaphoreA(NULL, 1, 1, name);
    if (!lease) return 0;
    if (WaitForSingleObject(lease, 0) != WAIT_OBJECT_0) {
        CloseHandle(lease);
        return 0;
    }
    opal_input_lease = lease;
#else
    if (ftrylockfile(stdin)) return 0;
#endif
    opal_input_active = 1;
    return 1;
}

static void opal_input_release(void) {
#if OPAL_WINDOWS
    ReleaseSemaphore(opal_input_lease, 1, NULL);
    CloseHandle(opal_input_lease);
    opal_input_lease = NULL;
#else
    funlockfile(stdin);
#endif
    opal_input_active = 0;
}

#if !OPAL_WINDOWS
/* A readiness notification can go stale before read. Do not leave the
 * inherited open file description nonblocking while parked or on return. */
static ssize_t opal_input_byte(unsigned char *byte) {
    int flags = fcntl(STDIN_FILENO, F_GETFL);
    if (flags < 0) return -1;
    if (flags & O_NONBLOCK) return read(STDIN_FILENO, byte, 1);
    if (fcntl(STDIN_FILENO, F_SETFL, flags | O_NONBLOCK)) return -1;
    ssize_t count = read(STDIN_FILENO, byte, 1);
    int saved = errno;
    while (fcntl(STDIN_FILENO, F_SETFL, flags)) {
        if (errno != EINTR) return -1;
    }
    errno = saved;
    return count;
}
#endif

static int opal_input_read_line(OpalInputPacket *packet) {
    int invalid = 0;
    for (;;) {
        opal_worker_lock(&packet->worker);
        int stopped = packet->stopped;
        opal_worker_unlock(&packet->worker);
        if (stopped) return 0;
        unsigned char byte;
#if OPAL_WINDOWS
        int count = _read(0, &byte, 1);
#else
        struct pollfd descriptor = {STDIN_FILENO, POLLIN, 0};
        int ready = poll(&descriptor, 1, 10);
        if (!ready || (ready < 0 && errno == EINTR)) continue;
        if (ready < 0 || (descriptor.revents & (POLLERR | POLLNVAL))) return 0;
        ssize_t count = opal_input_byte(&byte);
#endif
        if (count < 0) {
            if (errno == EINTR || errno == EAGAIN) continue;
            return 0;
        }
        if (!count) {
            if (!packet->length && !invalid) return 0;
            break;
        }
        if (byte == '\n') {
            if (packet->length && packet->bytes[packet->length - 1] == '\r') --packet->length;
            break;
        }
        /* Drain a malformed line rather than interpreting its suffix as a
         * fresh command. This never increases the reserved storage. */
        if (!byte || packet->length == OPAL_INPUT_LIMIT) invalid = 1;
        else packet->bytes[packet->length++] = byte;
    }
    return !invalid && opal_validate_utf8(packet->bytes, packet->length, NULL) ? 1 : -1;
}

static OPAL_WORKER_ENTRY opal_input_worker(void *raw) {
    OpalInputPacket *packet = raw;
    packet->status = opal_input_read_line(packet);
    opal_worker_lock(&packet->worker);
    packet->done = 1;
    opal_worker_unlock(&packet->worker);
    return 0;
}

static void opal_input_stop(void *data) {
    OpalInputPacket *packet = ((OpalInputRequest *)data)->packet;
    opal_worker_lock(&packet->worker);
    packet->stopped = 1;
    opal_worker_unlock(&packet->worker);
#if OPAL_WINDOWS
    /* Repeat at each poll to cover a stop racing entry to the CRT read. */
    CancelSynchronousIo(packet->worker.worker);
#endif
}

static int32_t opal_input_step(void *data) {
    OpalInputRequest *request = data;
    OpalAsyncTimer *timer = &request->poll;
    int stop = opal_async_cancel_requested();
    if (!request->packet) {
        if (stop) return OPAL_ASYNC_CANCELLED;
        timer->result.error = "StandardInputReadError";
        if (opal_running_queue->virtual_time ||
            stdout_coordinator_error("StandardInputReadError", "TakeInput", 0, 0) ||
            !opal_input_claim()) {
            opal_async_publish(data, &timer->result);
            return OPAL_ASYNC_DONE;
        }
        request->packet = calloc(1, sizeof(*request->packet));
        if (!request->packet || !opal_worker_try_start(&request->packet->worker,
                                                        opal_input_worker, request->packet)) {
            free(request->packet);
            request->packet = NULL;
            opal_input_release();
            opal_async_publish(data, &timer->result);
            return OPAL_ASYNC_DONE;
        }
        opal_current_task->notify_worker_stop = opal_input_stop;
        timer->drain_on_stop = 1;
    }
    OpalInputPacket *packet = request->packet;
    if (stop) opal_input_stop(data);
    opal_worker_lock(&packet->worker);
    int done = packet->done;
    opal_worker_unlock(&packet->worker);
    if (!done) {
        timer->armed = 0;
        timer->duration = 5;
        return OPAL_ASYNC_TIMER;
    }
    opal_current_task->notify_worker_stop = NULL;
    opal_worker_join(&packet->worker);
    opal_input_release();
    if (packet->status < 0) timer->result.error = "InvalidInputLineError";
    if (packet->status > 0 && !stop) {
        char *text = opal_std_string_alloc_private(packet->length + 1);
        if (text) {
            memcpy(text, packet->bytes, packet->length);
            text[packet->length] = 0;
            timer->result = (OpalAsyncVoidResult){text, NULL};
        }
    }
    free(packet);
    request->packet = NULL;
    if (stop) return OPAL_ASYNC_CANCELLED;
    opal_async_publish(data, &timer->result);
    return OPAL_ASYNC_DONE;
}

OpalAsyncTask *opal_async_take_input_async(void) {
    return opal_async_new(sizeof(OpalInputRequest), opal_input_step);
}

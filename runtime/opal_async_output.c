/* Local stdout adapter. Capacity is one active packet. Waiters use their
 * existing task links, never a second unbounded queue of copied payloads.
 * Only the owner touches managed handles, frames and coordinator metadata.
 * The worker receives a raw byte buffer and publishes a scalar completion. */
#include "opal_async_worker.h"
#if !OPAL_WINDOWS
#include <signal.h>
#include <poll.h>
#include <fcntl.h>
#include <sys/stat.h>
#include <unistd.h>
#endif

typedef struct {
    OpalAsyncVoidResult result;
    OpalAsyncTask *previous; /* non-owning while queued, for constant-time unlink */
    OpalStdoutWriter *writer;
    uint64_t lease;
    char *bytes; /* NULL means flush */
    size_t length;
    int completed;
} OpalOutputFrame;

typedef enum { OUTPUT_IDLE, OUTPUT_WRITING, OUTPUT_DONE, OUTPUT_STOP } OpalOutputState;
typedef enum { OUTPUT_OK, OUTPUT_CLOSED, OUTPUT_FAILED } OpalOutputStatus;

typedef struct {
    OpalWorker worker;
    OpalOutputState state;
    OpalAsyncTicket ticket;
    const char *bytes;
    size_t length;
    OpalOutputStatus status;
    char diagnostic[OPAL_DIAGNOSTIC_BUFFER_CAP + 1];
} OpalOutputMailbox;

typedef struct OpalOutputService {
    OpalOutputMailbox mailbox;
    OpalAsyncTask *active;
    OpalAsyncTask *head;
    OpalAsyncTask *tail;
    int tracing;
} OpalOutputService;

/* Queue admission has a fixed byte bound, never takes a worker lock and
 * never starts I/O. Revalidate even after Free -> Opening -> Free. */
static void opal_diagnostic_sync(OpalAsyncQueue *q) {
    if (q->diagnostics.generation == opal_terminal_generation) return;
    q->diagnostics.generation = opal_terminal_generation;
    q->diagnostics.count = 0;
    q->diagnostics.first = 0;
}

void opal_async_diagnostic_string(const char *value) {
    OpalAsyncQueue *q = opal_running_queue;
    if (!q) return;
    opal_diagnostic_sync(q);
    if (!diagnostic_lane_allows()) return;
    if (q->diagnostics.count == OPAL_DIAGNOSTIC_CAPACITY) {
        ++q->diagnostics.dropped;
        return;
    }
    size_t index = (q->diagnostics.first + q->diagnostics.count++) % OPAL_DIAGNOSTIC_CAPACITY;
    char *line = q->diagnostics.lines[index];
    size_t n = diagnostic_sanitize(value, line);
    line[n++] = '\n';
    line[n] = 0;
}

void opal_async_diagnostic_bool(_Bool value) {
    opal_async_diagnostic_string(value ? "true" : "false");
}

static void opal_output_drop(void *data) {
    OpalOutputFrame *frame = data;
    if (frame->writer) opal_rc_dec(frame->writer);
    frame->writer = NULL;
    free(frame->bytes);
    frame->bytes = NULL;
}

static int32_t opal_output_resume(void *data) {
    OpalOutputFrame *frame = data;
    if (!frame->completed) {
        if (!opal_async_cancel_requested()) return OPAL_ASYNC_OUTPUT_WAIT;
        opal_output_drop(data);
        return OPAL_ASYNC_CANCELLED;
    }
    opal_output_drop(data);
    opal_async_publish(data, &frame->result);
    return OPAL_ASYNC_DONE;
}

static OpalAsyncTask *opal_output_new(OpalStdoutWriter *writer, const char *value, int newline) {
    OpalAsyncTask *task = opal_async_new(sizeof(OpalOutputFrame), opal_output_resume);
    OpalOutputFrame *frame = opal_async_frame(task);
    opal_async_set_cold_drop(task, opal_output_drop);
    if (writer) opal_rc_inc(writer);
    frame->writer = writer;
    frame->lease = writer ? writer->lease_epoch : OPAL_TERMINAL_LEASE_EPOCH;
    if (value) {
        size_t len = strlen(value);
        if (len > SIZE_MAX - 2) abort();
        frame->bytes = malloc(len + 2);
        if (!frame->bytes) abort();
        memcpy(frame->bytes, value, len);
        if (newline) frame->bytes[len++] = '\n';
        frame->bytes[len] = 0;
        frame->length = len;
    }
    return task;
}

OpalAsyncTask *opal_async_println_async(const char *text) {
    /* Match the synchronous print_string formatter, not its diagnostic
     * transport. The complete formatted line is still a checked write. */
    char line[OPAL_DIAGNOSTIC_BUFFER_CAP];
    (void)diagnostic_sanitize(text, line);
    return opal_output_new(NULL, line, 1);
}
OpalAsyncTask *opal_async_print_string(const char *text) {
    /* Generic print(string) uses puts, with no escaping or length cap. */
    return opal_output_new(NULL, text ? text : "", 1);
}
OpalAsyncTask *opal_async_print_bool(_Bool value) {
    return opal_async_print_string(value ? "true" : "false");
}

/* Six fractional digits match the existing synchronous runtime. Even DBL_MAX
 * in fixed notation fits in this scratch buffer; never silently truncate. */
#define OPAL_FORMAT_NUMBER(suffix, type, specifier) \
    OpalAsyncTask *opal_async_print_##suffix(type value) { \
        char text[384]; \
        int length = snprintf(text, sizeof(text), specifier, value); \
        if (length < 0 || (size_t)length >= sizeof(text)) abort(); \
        return opal_async_print_string(text); \
    } \
    void opal_async_diagnostic_##suffix(type value) { \
        char text[384]; \
        int length = snprintf(text, sizeof(text), specifier, value); \
        if (length >= 0 && (size_t)length < sizeof(text)) opal_async_diagnostic_string(text); \
    }
OPAL_FORMAT_NUMBER(i8, int8_t, "%" PRId8)
OPAL_FORMAT_NUMBER(i16, int16_t, "%" PRId16)
OPAL_FORMAT_NUMBER(i32, int32_t, "%" PRId32)
OPAL_FORMAT_NUMBER(i64, int64_t, "%" PRId64)
OPAL_FORMAT_NUMBER(u8, uint8_t, "%" PRIu8)
OPAL_FORMAT_NUMBER(f32, float, "%.6f")
OPAL_FORMAT_NUMBER(f64, double, "%.6f")
#undef OPAL_FORMAT_NUMBER

OpalAsyncTask *opal_async_print_text_async(const char *text) {
    return opal_output_new(NULL, text ? text : "", 0);
}
/* One complete frame, no terminal handles or intermediate writes. A full
 * 20,000-cell UTF-8 viewport fits well within the bounded construction cost.
 * An over-budget or unallocatable frame fails on activation, never at discard. */
OpalAsyncTask *opal_async_terminal_draw_grid_async(const char *grid) {
    OpalAsyncTask *task = opal_output_new(NULL, NULL, 0);
    OpalOutputFrame *frame = opal_async_frame(task);
    size_t length = 0, separators = 0;
    while (length < 128 * 1024 && grid[length]) {
        if (grid[length++] == '\n') ++separators;
    }
    if (grid[length]) goto failed;
    size_t capacity = 3 + length + 2 * separators;
    frame->bytes = malloc(capacity + 1);
    if (!frame->bytes) goto failed;
    OpalTerminalRows sink = {.cursor = frame->bytes, .available = capacity};
    if (terminal_row_span(&sink, "\x1b[H", 3).error) goto failed;
    const char *row = grid;
    for (;;) {
        const char *end = strchr(row, '\n');
        size_t size = (size_t)((end ? end : grid + length) - row);
        if (terminal_draw_row(&sink, row, size, end != NULL).error) goto failed;
        if (!end) break;
        row = end + 1;
    }
    *sink.cursor = 0;
    frame->length = capacity - sink.available;
    return task;
failed:
    frame->completed = 1;
    frame->result.error = OPAL_STDOUT_WRITE_FAILURE_ERROR;
    return task;
}

OpalAsyncTask *opal_async_flush_standard_output_async(void) {
    return opal_output_new(NULL, NULL, 0);
}
OpalAsyncTask *opal_async_writer_write_async(OpalStdoutWriter *writer, const char *text) {
    return opal_output_new(writer, text ? text : "", 0);
}
OpalAsyncTask *opal_async_writer_flush_async(OpalStdoutWriter *writer) {
    return opal_output_new(writer, NULL, 0);
}

/* Do not replay a partially accepted write. A small buffered write must also
 * detect a closed pipe before we report success. */
static OpalOutputStatus opal_output_write(const char *bytes, size_t length) {
    clearerr(stdout);
    errno = 0;
    size_t offset = 0;
#if OPAL_WINDOWS
    /* Preserve the CRT's text-mode translation. */
    while (offset < length) {
        size_t n = fwrite(bytes + offset, 1, length - offset, stdout);
        if (!n || ferror(stdout)) return errno == EPIPE ? OUTPUT_CLOSED : OUTPUT_FAILED;
        offset += n;
    }
    if (fflush(stdout)) return errno == EPIPE ? OUTPUT_CLOSED : OUTPUT_FAILED;
#else
    /* Order after preexisting synchronous output. Never stage this packet
     * through stdio: fflush cannot report what prefix reached a full pipe. */
    if (fflush(stdout)) return errno == EPIPE ? OUTPUT_CLOSED : OUTPUT_FAILED;
    while (offset < length) {
        size_t remaining = length - offset;
        ssize_t n = write(STDOUT_FILENO, bytes + offset, remaining > 65536 ? 65536 : remaining);
        if (n > 0) {
            offset += (size_t)n;
            continue;
        }
        if (n < 0 && errno == EINTR) continue;
        if (n < 0 && (errno == EAGAIN || errno == EWOULDBLOCK)) {
            struct pollfd sink = {STDOUT_FILENO, POLLOUT, 0};
            int ready;
            do { ready = poll(&sink, 1, -1); } while (ready < 0 && errno == EINTR);
            /* Retry on hangup as well: write translates it to EPIPE. */
            if (ready > 0) continue;
        }
        return n < 0 && errno == EPIPE ? OUTPUT_CLOSED : OUTPUT_FAILED;
    }
#endif
    return OUTPUT_OK;
}

/* A stalled pipe is not a reason to keep best-effort logs alive. The
 * diagnostic packet is smaller than PIPE_BUF and has no retry path. */
static OpalOutputStatus opal_output_trace(const char *bytes, size_t length) {
#if defined(__linux__) || defined(__APPLE__)
    /* A readiness probe does not reserve capacity. Reopen the same pipe
     * with an independent nonblocking file description; dup would change
     * the flags of the application's stdout. Never reopen regular files. */
    struct stat sink, actual;
    if (fstat(STDOUT_FILENO, &sink) || (!S_ISFIFO(sink.st_mode) && !isatty(STDOUT_FILENO)))
        return OUTPUT_FAILED;
#if defined(__APPLE__)
    /* /dev/fd on Darwin duplicates the open description. Reopen the
     * terminal by name instead; never change the application's flags. */
    char path[1024];
    if (!isatty(STDOUT_FILENO) || ttyname_r(STDOUT_FILENO, path, sizeof(path))) return OUTPUT_FAILED;
#else
    const char *path = "/proc/self/fd/1";
#endif
    int fd = open(path, O_WRONLY | O_CLOEXEC | O_NONBLOCK | O_NOCTTY);
    if (fd < 0) return OUTPUT_FAILED;
    int same = !fstat(fd, &actual) && actual.st_dev == sink.st_dev && actual.st_ino == sink.st_ino;
    int sent = same && write(fd, bytes, length) == (ssize_t)length;
    close(fd);
    return sent ? OUTPUT_OK : OUTPUT_FAILED;
#elif OPAL_WINDOWS
    /* Never issue a synchronous console write for a diagnostic. This raw
     * packet is NUL-terminated by the coordinator; use the debugger channel
     * on the output service thread, not the scheduler. */
    (void)length;
    if (!IsDebuggerPresent()) return OUTPUT_FAILED;
    OutputDebugStringA(bytes);
    return OUTPUT_OK;
#else
    /* Unsupported sinks drop diagnostics rather than blocking shutdown. */
    (void)bytes; (void)length;
    return OUTPUT_FAILED;
#endif
}

static OPAL_WORKER_ENTRY opal_output_worker(void *arg) {
    OpalOutputMailbox *box = arg;
#if !OPAL_WINDOWS
    /* A closed pipe is a checked sink error, not a process-wide signal policy. */
    sigset_t blocked;
    sigemptyset(&blocked);
    sigaddset(&blocked, SIGPIPE);
    if (pthread_sigmask(SIG_BLOCK, &blocked, NULL)) abort();
#endif
    opal_worker_lock(&box->worker);
    for (;;) {
        while (box->state != OUTPUT_WRITING && box->state != OUTPUT_STOP)
            opal_worker_wait(&box->worker, -1);
        if (box->state == OUTPUT_STOP) break;
        const char *bytes = box->bytes;
        size_t length = box->length;
        opal_worker_unlock(&box->worker);
        OpalOutputStatus status = bytes == box->diagnostic
            ? opal_output_trace(bytes, length) : opal_output_write(bytes, length);
        opal_worker_lock(&box->worker);
        box->bytes = NULL;
        box->status = status;
        box->state = OUTPUT_DONE;
        opal_worker_signal(&box->worker);
    }
    opal_worker_unlock(&box->worker);
    return 0;
}

static OpalOutputService *opal_output_start(void) {
    OpalOutputService *service = calloc(1, sizeof(*service));
    if (!service) abort();
    OpalOutputMailbox *box = &service->mailbox;
    opal_worker_start(&box->worker, opal_output_worker, box);
    return service;
}

static void opal_output_finish(OpalAsyncQueue *queue) {
    OpalOutputService *service = queue->output;
    if (!service) return;
    if (service->head || service->active || service->tracing) abort();
    OpalOutputMailbox *box = &service->mailbox;
    opal_worker_lock(&box->worker);
    box->state = OUTPUT_STOP;
    opal_worker_signal(&box->worker);
    opal_worker_unlock(&box->worker);
    opal_worker_join(&box->worker);
    free(service);
    queue->output = NULL;
}

static int opal_output_pending(OpalAsyncQueue *q) {
    return q->diagnostics.count || (q->output && (q->output->active || q->output->head || q->output->tracing));
}

static void opal_output_unlink(OpalOutputService *service, OpalAsyncTask *task) {
    OpalOutputFrame *frame = opal_async_frame(task);
    if (frame->previous) frame->previous->next = task->next;
    else service->head = task->next;
    if (task->next) {
        OpalOutputFrame *next = opal_async_frame(task->next);
        next->previous = frame->previous;
    } else service->tail = frame->previous;
    task->next = frame->previous = NULL;
}

static void opal_output_cancelled(OpalAsyncQueue *q, OpalAsyncTask *task) {
    if (opal_async_drain_ticket(q, task->registration) != task) abort();
    opal_output_drop(opal_async_frame(task));
    task->cancelled = 1;
    opal_async_complete(q, task);
}

static void opal_output_cancel(OpalAsyncQueue *q, OpalAsyncTask *task) {
    if (!opal_async_decide(q, task->registration, OPAL_EVENT_CANCELLED)) return;
    /* The mailbox borrows the active packet until worker acknowledgement.
     * An admitted write may already have effects; never retract or retry it. */
    if (task == q->output->active) return;
    opal_output_unlink(q->output, task);
    opal_output_cancelled(q, task);
}

/* Admit at most one packet per poll, even on a run of revoked leases. */
static void opal_output_admit(OpalAsyncQueue *q) {
    OpalOutputService *service = q->output;
    if (service->active || service->tracing) return;
    if (!service->head) {
        opal_diagnostic_sync(q);
        if (!q->diagnostics.count || !diagnostic_lane_allows()) return;
        OpalOutputMailbox *box = &service->mailbox;
        size_t index = q->diagnostics.first;
        q->diagnostics.first = (index + 1) % OPAL_DIAGNOSTIC_CAPACITY;
        --q->diagnostics.count;
        service->tracing = 1;
        opal_worker_lock(&box->worker);
        memcpy(box->diagnostic, q->diagnostics.lines[index], sizeof(box->diagnostic));
        box->bytes = box->diagnostic;
        box->length = strlen(box->diagnostic);
        box->state = OUTPUT_WRITING;
        opal_worker_signal(&box->worker);
        opal_worker_unlock(&box->worker);
        return;
    }
    OpalAsyncTask *task = service->head;
    opal_output_unlink(service, task);
    OpalOutputFrame *frame = opal_async_frame(task);
    /* The owner must revalidate both the session epoch and the live handle
     * after capacity becomes available. A queued lease is not admission. */
    if (OPAL_TERMINAL_STATE != OPAL_TERMINAL_FREE ||
        frame->lease != OPAL_TERMINAL_LEASE_EPOCH ||
        (frame->writer && frame->writer->lease_epoch != frame->lease)) {
        frame->completed = 1;
        frame->result.error = OPAL_STDOUT_SINK_CLOSED_ERROR;
        if (!opal_async_decide(q, task->registration, OPAL_EVENT_COMPLETED)) abort();
        if (opal_async_drain_ticket(q, task->registration) != task) abort();
        opal_async_schedule(q, task);
        return;
    }
    service->active = task;
    OpalOutputMailbox *box = &service->mailbox;
    opal_worker_lock(&box->worker);
    box->ticket = task->registration;
    box->bytes = frame->bytes;
    box->length = frame->length;
    box->state = OUTPUT_WRITING;
    opal_worker_signal(&box->worker);
    opal_worker_unlock(&box->worker);
}

static void opal_output_park(OpalAsyncQueue *q, OpalAsyncTask *task) {
    if (!q->output) q->output = opal_output_start();
    OpalOutputService *service = q->output;
    opal_async_arm(q, task);
    task->cancel_wait = opal_output_cancel;
    OpalOutputFrame *frame = opal_async_frame(task);
    frame->previous = service->tail;
    if (service->tail) service->tail->next = task;
    else service->head = task;
    service->tail = task;
    opal_output_admit(q);
}

/* Zero is a ready-queue budget poll. Only an idle worker may sleep, and only
 * until the next timer or a completion, whichever happens first. */
static void opal_output_poll(OpalAsyncQueue *q, int64_t timeout_ms) {
    if (!opal_output_pending(q)) return;
    opal_diagnostic_sync(q);
    if (!opal_output_pending(q)) return;
    if (!q->output) q->output = opal_output_start();
    OpalOutputService *service = q->output;
    if (!service->active && !service->tracing) {
        opal_output_admit(q);
        return;
    }
    OpalOutputMailbox *box = &service->mailbox;
    opal_worker_lock(&box->worker);
    if (box->state == OUTPUT_WRITING && timeout_ms != 0)
        opal_worker_wait(&box->worker, timeout_ms);
    if (box->state != OUTPUT_DONE) {
        opal_worker_unlock(&box->worker);
        return;
    }
    OpalOutputStatus status = box->status;
    OpalAsyncTicket token = box->ticket;
    box->state = OUTPUT_IDLE;
    opal_worker_unlock(&box->worker);
    if (service->tracing) {
        service->tracing = 0;
        if (status != OUTPUT_OK) ++q->diagnostics.dropped;
        opal_output_admit(q);
        return;
    }
    OpalAsyncRegistration *wait = opal_async_lookup(q, token);
    if (!wait || wait->owner != service->active) return;
    OpalAsyncTask *task = service->active;
    service->active = NULL;
    if (wait->decision == OPAL_EVENT_CANCELLED) {
        opal_output_cancelled(q, task);
        opal_output_admit(q);
        return;
    }
    if (!opal_async_decide(q, token, OPAL_EVENT_COMPLETED)) abort();
    if (opal_async_drain_ticket(q, token) != task) abort();
    OpalOutputFrame *frame = opal_async_frame(task);
    if (status == OUTPUT_CLOSED) frame->result.error = OPAL_STDOUT_SINK_CLOSED_ERROR;
    if (status == OUTPUT_FAILED) frame->result.error = frame->bytes ? OPAL_STDOUT_WRITE_FAILURE_ERROR : OPAL_STDOUT_FLUSH_FAILURE_ERROR;
    frame->completed = 1;
    opal_async_schedule(q, task);
    opal_output_admit(q);
}

/* Safe-point handoff for cleanup which may never suspend. With no
 * application write queued or active, the zero-wait poll can only retire
 * one trace and hand off one raw diagnostic. Never wake a writer here. */
static void opal_output_trace_poll(OpalAsyncQueue *queue) {
    OpalOutputService *service = queue->output;
    if (service && (service->head || service->active)) return;
    opal_output_poll(queue, 0);
}

/* A synchronous transition cannot join a stalled write: its reader might
 * be the next ready task. Refuse before any backend or epoch mutation.
 * Only this owner can admit another packet, between scheduler turns. */
static int opal_output_barrier(void) {
    OpalAsyncQueue *q = opal_running_queue;
    if (!q) return 1;
    if (q->output && (q->output->active || q->output->tracing)) return 0;
    q->diagnostics.count = 0;
    return 1;
}

/* Exercise the actual raw mailbox without depending on generated close code. */
static int fail_close;
FILE *__real_fdopen(int, const char *);
FILE *__wrap_fdopen(int fd, const char *mode) {
    FILE *stream = __real_fdopen(fd, mode);
    at_gate(OPEN_GATE);
    return stream;
}

int __real_fclose(FILE *);
int __wrap_fclose(FILE *stream) {
    int result = __real_fclose(stream);
    if (fail_close) {
        fail_close = 0;
        errno = EIO;
        return EOF;
    }
    return result;
}

static OpalAsyncVoidResult file_action(OpalAsyncTask *task, int gate_point) {
    OpalAsyncQueue queue = {0};
    opal_running_queue = &queue;
    opal_current_task = task;
    task->state = OPAL_RUNNING;
    blocked = gate_point;
    arrived = 0;
    int action;
    do {
        action = opal_scoped_file_step(opal_async_frame(task));
        if (blocked && action == OPAL_ASYNC_TIMER) {
            pthread_mutex_lock(&gate);
            while (!arrived) pthread_cond_wait(&event, &gate);
            opal_async_request_stop(task);
            assert(opal_file_active && !task->result);
            blocked = 0;
            pthread_cond_signal(&event);
            pthread_mutex_unlock(&gate);
        }
        sched_yield();
    } while (action == OPAL_ASYNC_TIMER || action == OPAL_ASYNC_YIELD);
    OpalAsyncVoidResult result = {0};
    if (gate_point) {
        assert(action == OPAL_ASYNC_CANCELLED && !task->result && !blocked);
        if (gate_point == OPEN_GATE) {
            assert(task->suppressed && task->suppressed->count == 1);
            assert(!strcmp(task->suppressed->names[0], "ReadFailureError"));
        }
        task->cancelled = 1;
    } else {
        assert(action == OPAL_ASYNC_DONE && task->result);
    }
    opal_current_task = NULL;
    opal_running_queue = NULL;
    task->state = OPAL_COMPLETE;
    if (!gate_point) memcpy(&result, opal_async_take(task), sizeof(result));
    opal_async_release(task);
    return result;
}

/* Simulate four in-flight operations. Waiting must neither acquire a
 * descriptor nor start an ordinary replacement, and cancellation must
 * unlink the waiter before another request can be admitted. */
static void wait_capacity(OpalAsyncTask *task, int scoped, int cancel) {
    OpalAsyncQueue queue = {0};
    opal_running_queue = &queue;
    opal_current_task = task;
    task->state = OPAL_RUNNING;
    opal_file_active = OPAL_FILE_LANES;
    int32_t (*step)(void *) = scoped ? opal_scoped_file_step : opal_file_step;
    int action = step(opal_async_frame(task));
    assert(action == OPAL_ASYNC_TIMER && !task->result && !task->notify_worker_stop);
    OpalFileRequest *waiting = opal_async_frame(task);
    assert(waiting->poll.drain_on_stop && waiting == opal_file_head && waiting == opal_file_tail);
    if (cancel) opal_async_request_stop(task);
    opal_file_active = 0;
    do {
        action = step(opal_async_frame(task));
        sched_yield();
    } while (action == OPAL_ASYNC_TIMER || action == OPAL_ASYNC_YIELD);
    opal_current_task = NULL;
    opal_running_queue = NULL;
    task->state = OPAL_COMPLETE;
    if (cancel) {
        assert(action == OPAL_ASYNC_CANCELLED && !task->result);
        task->cancelled = 1;
    } else {
        assert(action == OPAL_ASYNC_DONE);
        OpalAsyncVoidResult *result = opal_async_take(task);
        assert(!result->error);
        if (scoped) assert(!file_action(opal_std_file_close(result->value), 0).error);
    }
    opal_async_release(task);
    assert(!opal_file_active && !opal_file_head && !opal_file_tail && !opal_file_scopes);
}

static void unexpected_file_packet(void *data) {
    (void)data;
    abort();
}

static void admission_deadline(OpalAsyncTask *child) {
    opal_file_active = OPAL_FILE_LANES;
    OpalAsyncTask *bounded = opal_async_timeout(child, 1, 0,
        offsetof(OpalAsyncVoidResult, error), 1, unexpected_file_packet);
    opal_async_run_virtual(bounded);
    OpalAsyncVoidResult *result = opal_async_take(bounded);
    assert(result->error && !strcmp(result->error, "TimeoutError"));
    opal_async_release(bounded);
    assert(!opal_file_head && !opal_file_tail && !opal_file_scopes);
    assert(opal_file_active == OPAL_FILE_LANES);
    opal_file_active = 0;
}

static void admission_order(void) {
    OpalFileRequest first = {0}, middle = {0}, last = {0};
    opal_file_active = OPAL_FILE_LANES;
    assert(!opal_file_admit(&first) && !opal_file_admit(&middle) && !opal_file_admit(&last));
    opal_file_depart(&middle);
    --opal_file_active;
    assert(!opal_file_admit(&last));
    assert(opal_file_admit(&first) && !opal_file_admit(&last));
    opal_file_depart(&first);
    assert(opal_file_admit(&last));
    opal_file_depart(&last);
    assert(!opal_file_head && !opal_file_tail && opal_file_active == OPAL_FILE_LANES - 1);
    opal_file_active = 0;
}

static void file_scope(const char *source, const char *destination) {
    admission_order();
    admission_deadline(opal_async_open_writer(destination));
    admission_deadline(opal_async_write_text_atomic(destination, "cancelled"));
    wait_capacity(opal_async_open_writer(destination), 1, 1);
    wait_capacity(opal_async_write_text_atomic(destination, "no"), 0, 1);
    wait_capacity(opal_async_open_reader(source), 1, 0);
    wait_capacity(opal_async_write_text_atomic("admitted", "yes"), 0, 0);
    opal_async_drop_cold(opal_async_open_writer(destination));
    assert(!opal_file_active && access(destination, F_OK));
    fail_close = 1;
    file_action(opal_async_open_reader(source), OPEN_GATE);
    assert(!fail_close && !opal_file_active);
    OpalAsyncVoidResult readers[OPAL_FILE_SCOPES];
    for (unsigned i = 0; i < OPAL_FILE_SCOPES; ++i) {
        readers[i] = file_action(opal_async_open_reader(source), 0);
        assert(readers[i].value && !readers[i].error && opal_file_scopes == i + 1);
        assert(!opal_file_active);
    }
    OpalAsyncVoidResult full = file_action(opal_async_open_writer(destination), 0);
    assert(!full.value && !strcmp(full.error, "FileScopeLimitError") && access(destination, F_OK));
    file_action(opal_std_file_read_text(readers[0].value), READ_GATE);
    opal_file_active = OPAL_FILE_LANES;
    for (unsigned i = 0; i < OPAL_FILE_SCOPES; ++i) {
        fail_close = i == 0;
        const char *error = file_action(opal_std_file_close(readers[i].value), 0).error;
        if (!i) assert(error && !strcmp(error, "ReadFailureError"));
        else assert(!error);
    }
    assert(!opal_file_scopes && opal_file_active == OPAL_FILE_LANES);
    opal_file_active = 0;
    OpalAsyncVoidResult writer = file_action(opal_async_open_writer(destination), 0);
    assert(writer.value && !writer.error);
    opal_async_drop_cold(opal_std_file_write_text(writer.value, "discarded"));
    assert(!file_action(opal_std_file_write_text(writer.value, "abc"), 0).error);
    file_action(opal_std_file_write_text(writer.value, "d"), WRITE_GATE);
    assert(!file_action(opal_std_file_close(writer.value), 0).error);
    FILE *check = fopen(destination, "rb");
    char bytes[8] = {0};
    assert(check && fread(bytes, 1, sizeof(bytes), check) == 4 && !strcmp(bytes, "abcd"));
    assert(!fclose(check) && !opal_file_active && !opal_file_scopes);
    assert(!strcmp(file_action(opal_async_open_reader(""), 0).error, "InvalidPathError"));
    assert(!strcmp(file_action(opal_async_open_writer("."), 0).error, "IsADirectoryError"));
    assert(!opal_file_active);
}

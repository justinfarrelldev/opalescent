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

static void file_scope(const char *source, const char *destination) {
    opal_async_drop_cold(opal_async_open_writer(destination));
    assert(!opal_file_active && access(destination, F_OK));
    fail_close = 1;
    file_action(opal_async_open_reader(source), OPEN_GATE);
    assert(!fail_close && !opal_file_active);
    OpalAsyncVoidResult readers[OPAL_FILE_LANES];
    for (unsigned i = 0; i < OPAL_FILE_LANES; ++i) {
        readers[i] = file_action(opal_async_open_reader(source), 0);
        assert(readers[i].value && !readers[i].error && opal_file_active == i + 1);
    }
    OpalAsyncVoidResult full = file_action(opal_async_open_writer(destination), 0);
    assert(!full.value && !strcmp(full.error, "WriteFailureError") && access(destination, F_OK));
    file_action(opal_std_file_read_text(readers[0].value), READ_GATE);
    for (unsigned i = 0; i < OPAL_FILE_LANES; ++i) {
        fail_close = i == 0;
        const char *error = file_action(opal_std_file_close(readers[i].value), 0).error;
        if (!i) assert(error && !strcmp(error, "ReadFailureError"));
        else assert(!error);
    }
    assert(!opal_file_active);
    OpalAsyncVoidResult writer = file_action(opal_async_open_writer(destination), 0);
    assert(writer.value && !writer.error);
    opal_async_drop_cold(opal_std_file_write_text(writer.value, "discarded"));
    assert(!file_action(opal_std_file_write_text(writer.value, "abc"), 0).error);
    file_action(opal_std_file_write_text(writer.value, "d"), WRITE_GATE);
    assert(!file_action(opal_std_file_close(writer.value), 0).error);
    FILE *check = fopen(destination, "rb");
    char bytes[8] = {0};
    assert(check && fread(bytes, 1, sizeof(bytes), check) == 4 && !strcmp(bytes, "abcd"));
    assert(!fclose(check) && !opal_file_active);
    assert(!strcmp(file_action(opal_async_open_reader(""), 0).error, "InvalidPathError"));
    assert(!strcmp(file_action(opal_async_open_writer("."), 0).error, "IsADirectoryError"));
    assert(!opal_file_active);
}

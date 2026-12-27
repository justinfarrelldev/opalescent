/* Drive the production tasks against private loopback. Stop only after
 * observing a dispatched pull, without guessing the worker's timing. */
static OpalAsyncVoidResult download_action(OpalAsyncTask *task, int stop) {
    opal_current_task = task;
    task->state = OPAL_RUNNING;
    int action;
    do {
        action = task->resume(opal_async_frame(task));
        if (stop == 4 || stop == 5) {
            assert(action == OPAL_ASYNC_TIMER && !task->result);
            OpalDownloadAction *pull = opal_async_frame(task);
            OpalHttpWindow *window = pull->owner->transfer.packet->stream;
            OpalWorker *worker = &window->lane->worker;
            opal_worker_lock(worker);
            while (!window->length && !window->lane->packet->done) opal_worker_wait(worker, 10);
            pull->began = 1;
            window->published = pull->began + (stop == 4 ? 9999 : 10000);
            opal_worker_unlock(worker);
            stop = 0;
        } else if (stop == 3) {
            assert(action == OPAL_ASYNC_TIMER && !task->result);
            OpalDownloadAction *pull = opal_async_frame(task);
            assert(pull->requested);
            pull->began -= 10000;
            stop = 0;
        } else if (stop && !task->stop_requested) {
            assert(action == OPAL_ASYNC_TIMER && !task->result);
            if (stop == 2 || stop == 6 || stop == 7) {
                int gate = atoi(getenv("DOWNLOAD_GATE"));
                assert(write(gate, "H", 1) == 1);
                OpalDownloadOpen *open = opal_async_frame(task);
                OpalWorker *worker = &open->exchange.lane->worker;
                opal_worker_lock(worker);
                while (!open->exchange.packet->stream->headers_ready) opal_worker_wait(worker, -1);
                if (stop != 2) {
                    open->began = 1;
                    open->exchange.packet->stream->published = stop == 6 ? 10000 : 10001;
                    stop = 0;
                }
                opal_worker_unlock(worker);
            }
            if (stop) opal_async_request_stop(task);
        }
        sched_yield();
    } while (action == OPAL_ASYNC_TIMER);
    opal_current_task = NULL;
    task->state = OPAL_COMPLETE;
    OpalAsyncVoidResult result = {0};
    if (stop) {
        assert(action == OPAL_ASYNC_CANCELLED && !task->result);
        task->cancelled = 1;
    } else {
        assert(action == OPAL_ASYNC_DONE && task->result);
        memcpy(&result, opal_async_take(task), sizeof(result));
    }
    opal_async_release(task);
    return result;
}

/* The consumer can spend longer than the buffered GET timeout doing
 * unrelated work. Run actual scheduler timers, not the step harness. */
typedef struct {
    OpalAsyncTask *child;
    OpalDownload *owner;
    const char *url;
    size_t received;
    int phase;
} SlowDownload;

static int32_t slow_download(void *data) {
    SlowDownload *root = data;
    OpalAsyncVoidResult packet = {0};
    if (root->child) {
        memcpy(&packet, opal_async_take(root->child), sizeof(packet));
        opal_async_release(root->child);
        if (packet.error) fprintf(stderr, "consumer delay: %s\n", packet.error);
        assert(!packet.error);
    }
    switch (root->phase) {
        case 0: root->child = opal_async_get_stream(root->url); break;
        case 1:
            root->owner = opal_std_download_begin(packet.value);
            root->child = opal_async_sleep_ms(10100);
            break;
        case 2: root->child = opal_std_download_pull(root->owner); break;
        case 3:
            if (packet.value) {
                OpalBytes *chunk = packet.value;
                root->received += chunk->length;
                opal_rc_dec(chunk);
                root->child = opal_std_download_pull(root->owner);
                --root->phase;
            } else {
                assert(root->received == 2097152);
                root->child = opal_std_download_end(root->owner);
            }
            break;
        case 4: root->child = opal_std_download_close(root->owner); break;
        default: return OPAL_ASYNC_DONE;
    }
    ++root->phase;
    opal_async_wait(root, root->child);
    return OPAL_ASYNC_WAIT;
}

static void download_tasks(const char *base) {
    OpalAsyncQueue queue = {0};
    opal_running_queue = &queue;
    for (int mode = 0; mode < 6; ++mode) {
        char url[128];
        snprintf(url, sizeof(url), "%s/download/%d", base, mode);
        OpalAsyncVoidResult result = download_action(opal_async_get_stream(url), 0);
        assert(!result.error && result.value);
        OpalDownload *owner = result.value;
        assert(owner->response.status == (mode == 0 ? 404 : 200));
        assert(owner->response.headers && !owner->response.body);
        if (mode) {
            OpalDownload *iterator = opal_std_download_begin(owner);
            assert(iterator && !opal_std_download_begin(owner));
            size_t received = 0;
            for (;;) {
                result = download_action(opal_std_download_pull(iterator), mode == 1);
                if (!result.value) {
                    if (mode == 3) assert(result.error && !strcmp(result.error, "HttpProtocolError"));
                    else assert(!result.error);
                    break;
                }
                OpalBytes *bytes = result.value;
                assert(!result.error && bytes->length && bytes->length <= OPAL_DOWNLOAD_WINDOW);
                for (size_t i = 0; i < bytes->length; ++i)
                    assert(bytes->data[i] == (unsigned char)(received + i));
                received += bytes->length;
                opal_rc_dec(bytes);
                if (mode == 2) break;
            }
            if (mode <= 4) assert(received == (mode == 1 || mode == 4 ? 0 : 3));
            else assert(received == 2 * 1024 * 1024);
            assert(!download_action(opal_std_download_end(iterator), 0).error);
            assert(!queue.http->lanes[0].packet);
            result = download_action(opal_std_download_pull(opal_std_download_begin(owner)), 0);
            assert(!result.value && !strcmp(result.error, "HttpBodyConsumedError"));
            assert(!download_action(opal_std_download_end(NULL), 0).error);
        }
        assert(!download_action(opal_std_download_close(owner), 0).error);
        assert(queue.http->count == 1 && !queue.http->lanes[0].packet);
    }
    char late[128];
    snprintf(late, sizeof(late), "%s/download/6", base);
    download_action(opal_async_get_stream(late), 2);
    assert(queue.http->count == 1 && !queue.http->lanes[0].packet);
    OpalAsyncVoidResult timely = download_action(opal_async_get_stream(late), 6);
    assert(!timely.error && timely.value);
    assert(!download_action(opal_std_download_close(timely.value), 0).error);
    OpalAsyncVoidResult tardy = download_action(opal_async_get_stream(late), 7);
    assert(!tardy.value && tardy.error && !strcmp(tardy.error, "HttpDeadlineError"));
    snprintf(late, sizeof(late), "%s/download/7", base);
    OpalAsyncVoidResult opened_stream = download_action(opal_async_get_stream(late), 0);
    assert(!opened_stream.error);
    OpalDownload *owner = opal_std_download_begin(opened_stream.value);
    OpalAsyncVoidResult expired = download_action(opal_std_download_pull(owner), 3);
    assert(!expired.value && expired.error && !strcmp(expired.error, "HttpDeadlineError"));
    assert(!queue.http->lanes[0].packet);
    assert(!download_action(opal_std_download_end(owner), 0).error);
    assert(!download_action(opal_std_download_close(owner), 0).error);
    for (int edge = 4; edge <= 5; ++edge) {
        for (int empty = 0; empty <= 1; ++empty) {
            snprintf(late, sizeof(late), "%s/download/%d", base, empty ? 4 : 8);
            OpalAsyncVoidResult response = download_action(opal_async_get_stream(late), 0);
            assert(!response.error);
            OpalDownload *stream = opal_std_download_begin(response.value);
            OpalAsyncVoidResult delivered = download_action(opal_std_download_pull(stream), edge);
            if (edge == 4) {
                assert(!delivered.error && !!delivered.value == !empty);
                if (delivered.value) opal_rc_dec(delivered.value);
            } else assert(!delivered.value && delivered.error && !strcmp(delivered.error, "HttpDeadlineError"));
            assert(!download_action(opal_std_download_end(stream), 0).error);
            assert(!download_action(opal_std_download_close(stream), 0).error);
        }
    }
    queue.finish_http(queue.http);
    opal_running_queue = NULL;
    fputs("six downloads released a single lane\n", stderr);
    snprintf(late, sizeof(late), "%s/download/5", base);
    OpalAsyncTask *slow = opal_async_new(sizeof(SlowDownload), slow_download);
    ((SlowDownload *)opal_async_frame(slow))->url = late;
    opal_async_run(slow);
    opal_async_release(slow);
    fputs("consumer delay excluded from network timeout\n", stderr);
}

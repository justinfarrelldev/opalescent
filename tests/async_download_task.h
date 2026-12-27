/* Drive the production tasks against private loopback. Stop only after
 * observing a dispatched pull, without guessing the worker's timing. */
static OpalAsyncVoidResult download_action(OpalAsyncTask *task, int stop) {
    opal_current_task = task;
    task->state = OPAL_RUNNING;
    int action;
    do {
        action = task->resume(opal_async_frame(task));
        if (stop && !task->stop_requested) {
            assert(action == OPAL_ASYNC_TIMER && !task->result);
            if (stop == 2) {
                OpalDownloadOpen *open = opal_async_frame(task);
                OpalWorker *worker = &open->exchange.lane->worker;
                opal_worker_lock(worker);
                while (!open->exchange.packet->stream->headers_ready) opal_worker_wait(worker, -1);
                opal_worker_unlock(worker);
            }
            opal_async_request_stop(task);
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
    snprintf(late, sizeof(late), "%s/download/0", base);
    download_action(opal_async_get_stream(late), 2);
    assert(queue.http->count == 1 && !queue.http->lanes[0].packet);
    queue.finish_http(queue.http);
    opal_running_queue = NULL;
    fputs("six downloads released a single lane\n", stderr);
}

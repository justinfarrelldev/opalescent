/* A cancelled service member may keep its cleanup-owned timer alive. Both
 * stop requests must precede either cleanup, even with a one-turn budget. */
typedef struct { OpalAsyncTask *wait; int cleaning; } ServiceJob;

/* Cross two deadlines inside one turn. Cancelling only the job would
 * leave its parent and siblings outside the manager running indefinitely. */
static int32_t grace;
static int32_t overrun(void *data) {
    (void)data;
    if (!opal_running_queue->service_owner) return OPAL_ASYNC_YIELD;
    OpalAsyncTask *parent = opal_current_task->owner->owner;
    assert(parent->expires_at == 7 && opal_running_queue->service_deadline == grace);
    opal_running_queue->virtual_time = 0;
    clock_samples = 0;
    probe_clock = 1;
    assert(!opal_async_loop_stop()); /* One sample at 4ms, neither is due. */
    assert(clock_samples == 1 && !parent->stop_requested);
    assert(opal_async_loop_stop()); /* Next sample at 11ms, both are due. */
    probe_clock = 0;
    opal_running_queue->virtual_time = 1;
    opal_running_queue->virtual_ms = 11;
    assert(parent->stop_requested);
    opal_async_shield_enter();
    assert(!opal_async_loop_stop());
    opal_async_shield_leave();
    return OPAL_ASYNC_CANCELLED;
}

static int32_t enclosing(void *data) {
    Parent *parent = data;
    if (!parent->phase++) {
        parent->group = opal_std_group_open(1);
        return wait_for(parent, opal_std_group_submit(parent->group, opal_async_new(1, overrun), dispose));
    }
    if (parent->phase == 2) {
        assert(!((OpalAsyncVoidResult *)opal_async_take(parent->request))->error);
        opal_async_release(parent->request);
        return wait_for(parent, opal_std_group_shutdown_gracefully(parent->group, grace, 20));
    }
    assert(parent->request->cancelled);
    opal_async_dispose(parent->request);
    if (parent->phase == 3) {
        opal_async_shield_enter();
        return wait_for(parent, opal_std_group_close(parent->group, 1));
    }
    opal_async_shield_leave();
    return OPAL_ASYNC_CANCELLED;
}

static void simultaneous_deadlines(void) {
    for (grace = 5; grace <= 9; grace += 2) {
        OpalAsyncTask *task = opal_async_new(sizeof(Parent), enclosing);
        OpalAsyncTask *root = opal_async_timeout(task, 7, 0, sizeof(void *), 0, dispose);
        opal_async_run_virtual(root);
        OpalAsyncVoidResult *result = opal_async_take(root);
        assert(!strcmp(result->error, "TimeoutError"));
        opal_async_release(root);
    }
}
static int stopping, cleaned;
static void service_stop(void *data) {
    assert(!((ServiceJob *)data)->cleaning);
    ++stopping;
}
static int32_t service_job(void *data) {
    ServiceJob *job = data;
    if (!job->wait) {
        opal_current_task->notify_worker_stop = service_stop;
        job->wait = opal_async_sleep_ms(10000);
    } else if (!job->cleaning) {
        assert(job->wait->cancelled && stopping == 2 && opal_running_queue->virtual_ms == 10);
        opal_async_release(job->wait);
        job->cleaning = 1;
        opal_async_shield_enter();
        job->wait = opal_async_sleep_ms(5);
    } else {
        assert(!job->wait->cancelled && opal_running_queue->virtual_ms == 15);
        opal_async_take(job->wait);
        opal_async_release(job->wait);
        opal_async_shield_leave();
        ++cleaned;
        return OPAL_ASYNC_CANCELLED;
    }
    opal_async_wait(data, job->wait);
    return OPAL_ASYNC_WAIT;
}
static int32_t service_parent(void *data) {
    Parent *parent = data;
    if (parent->request) {
        OpalAsyncVoidResult *result = opal_async_take(parent->request);
        assert(!result->error);
        opal_async_release(parent->request);
    } else {
        parent->group = opal_std_group_open(2);
        opal_async_drop_cold(opal_std_group_shutdown_gracefully(parent->group, 0, 1));
    }
    if (parent->phase++ < 2) {
        OpalAsyncTask *job = opal_async_new(sizeof(ServiceJob), service_job);
        return wait_for(parent, opal_std_group_submit(parent->group, job, dispose));
    }
    if (parent->phase == 3)
        return wait_for(parent, opal_std_group_shutdown_gracefully(parent->group, 10, 20));
    assert(cleaned == 2 && opal_running_queue->timer_count == 0);
    if (parent->phase == 4) return wait_for(parent, opal_std_group_close(parent->group, 0));
    return OPAL_ASYNC_DONE;
}

/* A cancelled service member may keep its cleanup-owned timer alive. Both
 * stop requests must precede either cleanup, even with a one-turn budget. */
typedef struct { OpalAsyncTask *wait; int cleaning; } ServiceJob;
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

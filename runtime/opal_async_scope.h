/* Local structured ownership. A child belongs to one ordered membership
 * list until joined. Ready, provider and waiter links are independent and
 * non-owning. Completing an unobserved job keeps its packet in the child;
 * no parent continuation runs just because a sibling succeeded. */
#ifndef OPAL_ASYNC_SCOPE_H
#define OPAL_ASYNC_SCOPE_H

static void opal_scope_attach(OpalAsyncTask *parent, OpalAsyncTask *child) {
    if (!parent || parent == child || parent->state != OPAL_RUNNING ||
        child->state != OPAL_COLD || child->owner || child->waiter) abort();
    if (parent->admitted == UINT64_MAX) abort();
    child->admission = ++parent->admitted;
    child->owner = parent;
    if (!child->creation_site)
        child->creation_site = parent->wait_site ? parent->wait_site : parent->creation_site;
    if (!parent->shield_depth) {
        child->deadline_owner = parent->deadline_owner;
        child->expires_at = parent->expires_at;
    }
    child->previous_sibling = parent->last_child;
    if (parent->last_child) parent->last_child->next_sibling = child;
    else parent->first_child = child;
    parent->last_child = child;
}

/* A bounded mapper observes completion of any active member, without a
 * direct wait edge. Both observation modes retire membership identically. */
static void opal_scope_detach(OpalAsyncTask *child) {
    OpalAsyncTask *parent = child->owner;
    if (!parent || child->state != OPAL_COMPLETE) abort();
    if (child->previous_sibling) child->previous_sibling->next_sibling = child->next_sibling;
    else parent->first_child = child->next_sibling;
    if (child->next_sibling) child->next_sibling->previous_sibling = child->previous_sibling;
    else parent->last_child = child->previous_sibling;
    child->previous_sibling = child->next_sibling = NULL;
    child->owner = child->deadline_owner = NULL;
}

/* A lexical owner shields the join itself, not the already running work.
 * Unlike a fresh cleanup operation, that work may already be cancelled. */
static int opal_lexical_join(OpalAsyncTask *child) {
    return child->stream_producer == OPAL_STREAM_JOINING || opal_group_closing(child);
}

static void opal_scope_unlink(OpalAsyncTask *child) {
    OpalAsyncTask *parent = child->owner;
    if (!parent || parent->child != child || child->waiter != parent) abort();
    if (parent->shield_depth && child->cancelled && !opal_lexical_join(child)) abort();
    opal_scope_detach(child);
    child->waiter = parent->child = NULL;
}

/* Registration and cleanup mask delivery, never the stop bit itself.
 * Synchronous-only callers may share generated cleanup with helpers. */
void opal_async_shield_enter(void) {
    OpalAsyncTask *owner = opal_current_task;
    if (!owner) return;
    if (owner->state != OPAL_RUNNING || owner->child || owner->shield_depth == UINT32_MAX) abort();
    ++owner->shield_depth;
}

void opal_async_shield_leave(void) {
    OpalAsyncTask *owner = opal_current_task;
    if (!owner) return;
    if (owner->state != OPAL_RUNNING || owner->child || !owner->shield_depth) abort();
    --owner->shield_depth;
}

/* Iterative preorder avoids native recursion even when every child is
 * suspended on a deeper direct await. Compute the next link BEFORE a
 * cancellation callback: timer disarm may immediately unlink the leaf. */
static OpalAsyncTask *opal_scope_next(OpalAsyncTask *root, OpalAsyncTask *node, int descend) {
    if (descend && node->first_child) return node->first_child;
    while (node != root) {
        if (node->next_sibling) return node->next_sibling;
        node = node->owner;
    }
    return NULL;
}

void opal_async_request_stop(OpalAsyncTask *root) {
    for (OpalAsyncTask *node = root, *next; node; node = next) {
        /* Skip only the cleanup wait subtree. Existing siblings must still
         * stop, and a cleanup-local timeout may stop its own child. */
        /* A group close shields the join, not the jobs admitted before
         * cleanup. Their own cleanup waits remain protected as usual. */
        int protected_wait = node != root && node->owner->shield_depth &&
            node->owner->child == node && !opal_lexical_join(node);
        next = opal_scope_next(root, node, !protected_wait);
        if (protected_wait || node->state == OPAL_COMPLETE || node->stop_requested) continue;
        node->stop_requested = 1;
        if (node->notify_worker_stop) node->notify_worker_stop(node->frame);
        if (!node->activated && node->stop_before_dispatch) node->stop_before_dispatch(node->frame);
        if (node->cancel_wait) {
            if (!node->wait_queue || node->child) abort();
            node->cancel_wait(node->wait_queue, node);
        }
    }
}

static void opal_async_schedule(OpalAsyncQueue *, OpalAsyncTask *);

/* Scheduling is not a suspension. Only the dispatcher enters a child. */
void opal_async_start(OpalAsyncTask *child) {
    OpalAsyncTask *parent = opal_current_task;
    if (!opal_running_queue || !parent || parent->joining || parent->shield_depth) abort();
    opal_scope_attach(parent, child);
    if (parent->stop_requested) opal_async_request_stop(child);
    opal_async_schedule(opal_running_queue, child);
}

/* The result layout belongs to the start site, which can be in a different
 * module from both the cold factory and the task's resume/drop functions. */
void opal_async_start_owned(OpalAsyncTask *child, void (*dispose)(void *)) {
    if (!dispose || child->dispose_result) abort();
    opal_async_pin_callable(child, (const void *)dispose);
    child->dispose_result = dispose;
    opal_async_start(child);
}

/* LLVM computes the offset from the concrete packet type, including all
 * target padding. A successful non-void packet has the same prefix as the
 * infallible observation ABI. A void packet has no prefix to consume. */
void opal_async_supervise(OpalAsyncTask *task, uint64_t offset, int32_t is_void, const char *site) {
    if (task->state != OPAL_COLD || task->supervision_site || !site || offset > SIZE_MAX) abort();
    task->error_offset = (size_t)offset;
    task->supervised_void = is_void;
    task->supervision_site = site;
}

void opal_async_origin(const char *site) {
    if (!opal_current_task) abort();
    opal_current_task->origin = site;
}

void opal_async_wait_site(const char *site) {
    if (!opal_current_task) abort();
    opal_current_task->wait_site = site;
}

/* Only the owner thread decides. Transfer the one error share before
 * requesting stop: disarming the interrupted provider may wake its waiter.
 * If another decision already won, leave the packet intact for the typed
 * disposal visitor in creation order. Never inspect a cancelled packet. */
static void opal_scope_decide(OpalAsyncTask *task) {
    if (!task->supervision_site || !task->result) return;
    char *error = NULL;
    memcpy(&error, (const unsigned char *)task->result + task->error_offset, sizeof(error));
    if (!error) {
        if (task->supervised_void) task->result = NULL;
        return;
    }
    OpalAsyncTask *owner = task->owner;
    if (!owner) abort();
    if (owner->stop_requested || owner->joining) return;
    /* A protected cleanup runs to completion. Only name a wait that this
     * decision will actually interrupt. */
    const char *wait = !owner->shield_depth && owner->child && owner->child != task
        ? owner->wait_site : NULL;
#ifdef OPAL_ERROR_MAX_SUPPRESSED
    error = opal_error_supervised(error, task->origin, task->supervision_site, wait);
#else
    /* Standalone scheduler tests use only permanent fixture identities. */
    (void)wait;
#endif
    owner->supervised_error = error;
    task->result = NULL;
    task->cancelled = 1; /* No application result remains for the observer. */
    opal_async_request_stop(owner);
}

/* Group managers remain in the stop tree, but their lexical using slots
 * are the sole join authority. They must not be disposed as bare starts. */
static OpalAsyncTask *opal_scope_unjoined_start(OpalAsyncTask *owner) {
    OpalAsyncTask *child = owner->first_child;
    while (child && (child->resume == opal_group_step || child->stream_producer))
        child = child->next_sibling;
    return child;
}

/* This is called only on the owner's generated unwind path, after joining
 * every outstanding child. The result moves directly into the outgoing ABI. */
char *opal_async_take_supervised(void) {
    OpalAsyncTask *owner = opal_current_task;
    if (!owner || opal_scope_unjoined_start(owner) || owner->child) abort();
    char *error = owner->supervised_error;
    owner->supervised_error = NULL;
    return error;
}

/* Generated exceptional exits repeatedly park on this head. All siblings
 * receive the stop request before any join, including parked providers. The
 * caller is propagating an error, not necessarily itself cancelled. */
OpalAsyncTask *opal_async_join_next(void) {
    OpalAsyncTask *parent = opal_current_task;
    if (!parent || parent->state != OPAL_RUNNING || parent->child) abort();
    if (!parent->joining) {
        parent->joining = 1;
        for (OpalAsyncTask *child = parent->first_child; child; child = child->next_sibling)
            if (child->resume != opal_group_step) opal_async_request_stop(child);
    }
    return opal_scope_unjoined_start(parent);
}

/* Both a direct await and an observation of already started work end the
 * current turn. Even a completed result must respect the ready budget. */
static void opal_scope_park(OpalAsyncQueue *queue, OpalAsyncTask *parent) {
    OpalAsyncTask *child = parent->child;
    if (!child || child->owner != parent || child->waiter != parent) abort();
    parent->state = OPAL_WAITING;
    if (child->state == OPAL_COLD) opal_async_schedule(queue, child);
    else if (child->state == OPAL_COMPLETE) {
        opal_scope_unlink(child);
        opal_async_schedule(queue, parent);
    }
}
#endif

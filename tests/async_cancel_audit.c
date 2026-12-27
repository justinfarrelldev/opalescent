/* Included in a test-only linker wrapper, not in production or in Opal
 * sources. Inject at a numbered compiler-emitted yield resumption. */
#include <assert.h>
static int selected_edge;
static int visited_edges;
static OpalAsyncTask *selected_root;

/* The root frame never owns the C wrapper's module registrations. Even an
 * entry without globals must execute the epilogue once on a cancelled exit. */
static unsigned teardowns;
void __wrap_opal_rc_release_module_roots(void) {
    assert(++teardowns == 1);
    opal_rc_release_module_roots();
}
__attribute__((destructor)) static void check_entry_teardown(void) {
    assert(teardowns == 1);
}

int32_t __wrap_opal_async_child_cancelled(OpalAsyncTask *child) {
#ifdef CHECK_TCP_ACQUISITION
    /* Count the listen result before registration, then the endpoint and
     * output results. The fourth edge is the ordinary yield in endpoint.
     * A cancelled child waking its parent is not another success edge. */
    if (!child->cancelled && !selected_root->stop_requested) {
        assert(child->state == OPAL_COMPLETE && !child->waiter);
        if (!visited_edges) assert(child->resume == opal_tcp_listen_step && child->result);
        if (++visited_edges == selected_edge) opal_async_request_stop(selected_root);
    }
#endif
    /* Request parent stop after each committed pull (two items and EOF).
     * The child remains successful: transfer into the iteration binding
     * precedes stop delivery, so these cases audit post-transfer cleanup. */
    if (getenv("OPAL_TEST_PULL") && opal_current_task == selected_root && child->resume == opal_channel_step) {
        assert(child->state == OPAL_COMPLETE && !child->waiter && child->result);
        OpalAsyncVoidResult *item = child->result;
        assert(!item->error && !!item->value == (visited_edges < 2));
        if (++visited_edges == selected_edge) opal_async_request_stop(selected_root);
    }
    /* A stop injected into a yielding child also resumes its parent. That
     * unwind is not another candidate for the same injection. */
    if (getenv("OPAL_TEST_AFTER_WAIT") && visited_edges < selected_edge &&
        ++visited_edges == selected_edge) {
        assert(child->state == OPAL_COMPLETE && !child->waiter);
        assert(opal_current_task == selected_root && !selected_root->child);
        opal_async_request_stop(selected_root);
    }
    return opal_async_child_cancelled(child);
}

/* Caller-side iteration and callee-side entry are separate legal stop
 * points. Do not count the runtime's internal deadline checks as calls. */
static void inject_checkpoint(void) {
    if (getenv("OPAL_TEST_CHECKPOINT") && ++visited_edges == selected_edge)
        opal_async_request_stop(selected_root);
}

int32_t __wrap_opal_async_loop_stop(void) {
    inject_checkpoint();
    return opal_async_loop_stop();
}

int32_t __wrap_opal_async_helper_poll(void) {
    inject_checkpoint();
    return opal_async_helper_poll();
}

int32_t __wrap_opal_async_cancel_requested(void) {
#ifdef CHECK_CAPTURE_TRANSFER
    /* The only yielding child in cancel-prefix is delayed(text: string).
     * Its input prefix is not a second owner after parameter publication. */
    struct { int32_t pc; void *text; } prefix;
    assert(opal_current_task != selected_root);
    memcpy(&prefix, opal_async_frame(opal_current_task), sizeof(prefix));
    assert(prefix.pc && !prefix.text);
#endif
    if (++visited_edges == selected_edge) opal_async_request_stop(selected_root);
    else if (selected_edge && visited_edges > selected_edge) {
        assert(getenv("OPAL_TEST_MAPPER") && opal_current_task->stop_requested);
        assert(opal_current_task->owner && opal_current_task->owner->resume == opal_map_step);
    }
    return opal_async_cancel_requested();
}

#ifdef CHECK_TEXT_CHARGE
/* Transfer has already retained the array. Stop at the last instant before
 * charging, while the reply wrapper still lives in the operand scope. */
void *__wrap_opal_std_channel_product(OpalChannelOwner *owner, void *value, size_t size,
                                      const size_t *offsets, size_t count) {
    size_t rank_offset = visited_edges >= 3 ? 2 : 0;
    assert(count == 1 && offsets[1] == OPAL_FIELD_TEXT_ARRAY + rank_offset);
    assert(owner->endpoint->channel->reply == (visited_edges != 0 && visited_edges != 3));
    int stopped = ++visited_edges == selected_edge;
    if (stopped) opal_async_request_stop(selected_root);
    void *outcome = opal_std_channel_product(owner, value, size, offsets, count);
    if (stopped) assert(!outcome && opal_async_helper_stopped());
    return outcome;
}
#endif

/* Run immediately after the target parks, before the next delivery poll.
 * Inspect only the owner-side handle; the provider may already be done. */
static int32_t stop_parked(void *data) {
    (void)data;
    OpalAsyncTask *leaf = selected_root;
    while (leaf->child) leaf = leaf->child;
    assert(leaf->state != OPAL_COMPLETE);
    if (!leaf->registration.generation) return OPAL_ASYNC_YIELD;
    if (selected_edge == 2 && leaf->resume == opal_timer_step) {
        ++opal_running_queue->virtual_ms;
        return OPAL_ASYNC_YIELD;
    }
    assert(leaf->resume == (selected_edge == 1 ? opal_timer_step : opal_output_resume));
    visited_edges = selected_edge;
    opal_async_request_stop(selected_root);
    return OPAL_ASYNC_DONE;
}

#ifdef CHECK_REGISTRATION
static int closed_sets;
void __wrap___opal_using_cleanup_system_wait_set_drop(void *handle) {
    OpalSystemWaitSet *set = handle;
    assert(set && set->count == 2);
    /* Ordinary entries remain registered until removal or set teardown. */
    assert(set->entries[1].active == (selected_edge == closed_sets * 2 + 1));
    assert((set->entries[1].source != NULL) == set->entries[1].active);
    assert(!set->entries[0].active && !set->entries[0].source);
    ++closed_sets;
    system_wait_set_drop(set);
}
#endif

void __wrap_opal_async_run(OpalAsyncTask *root) {
    selected_root = root;
    const char *edge = getenv("OPAL_TEST_CANCEL_EDGE");
    selected_edge = edge ? atoi(edge) : 0;
    if (selected_edge && getenv("OPAL_TEST_ENTRY")) {
        /* Before activation the wrapper is the sole owner of argv. */
        if (++visited_edges == selected_edge) opal_async_request_stop(root);
    }
    if (selected_edge && getenv("OPAL_TEST_PARKED")) {
        OpalAsyncQueue q = {0};
        q.virtual_time = 1;
        OpalAsyncTask *peer = opal_async_new(1, stop_parked);
        opal_async_schedule(&q, root);
        opal_async_schedule(&q, peer);
        opal_async_drain(&q);
        opal_async_release(peer);
    } else opal_async_drive(root, 0);
#ifdef CHECK_REGISTRATION
    assert(closed_sets == (selected_edge == 1 || selected_edge == 2 ? 1 : 2));
#if !OPAL_WINDOWS
    assert(!OPAL_PROCESS_CONTROL_BACKEND_ACTIVE);
#endif
#endif
    if (!selected_edge) {
#ifdef CHECK_TCP_ACQUISITION
        assert(visited_edges == 4);
#endif
#ifdef CHECK_TEXT_CHARGE
        assert(visited_edges == 5);
#endif
        if (getenv("OPAL_TEST_CHECKPOINT") || getenv("OPAL_TEST_PULL")) {
            const char *expected = getenv("OPAL_TEST_EXPECT_EDGES");
            if (expected && visited_edges != atoi(expected))
                fprintf(stderr, "expected %s checkpoints, visited %d\n", expected, visited_edges);
            assert(expected && visited_edges == atoi(expected));
        }
        assert(!root->cancelled);
        return;
    }
    /* Both slots in the first wave may already have yielded. A stopped
     * sibling must resume once to retire its live activation. */
    int sibling = getenv("OPAL_TEST_MAPPER") && (selected_edge == 1 || selected_edge == 4);
    assert(visited_edges == selected_edge + sibling);
    assert(root->cancelled && !root->result && !root->child && !root->waiter);
    /* Return normally. Only generated driver code may consume the root. */
    selected_root = NULL;
    fputs("cancel drained\n", stderr);
}

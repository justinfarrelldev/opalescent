/* Exercise both destruction orders across wait-entry storage growth. */
#include <assert.h>

static void tokens_outlive_request_authority(void) {
    for (int requested = 0; requested <= 1; ++requested) {
        void *source = cancellation_source_new().value;
        OpalCancellationToken *first = cancellation_token(source);
        OpalCancellationToken *last = cancellation_token(source);
        if (requested) cancellation_request(source);
        cancellation_source_drop(source);
        assert(first->source->requested == requested);
        opal_rc_dec(first);
        void *replacement = cancellation_source_new().value;
        cancellation_request(replacement);
        assert(last->source != replacement && last->source->requested == requested);
        assert(last->generation == last->source->generation);
        cancellation_source_drop(replacement);
        opal_rc_dec(last);
    }
}

int main(void) {
    tokens_outlive_request_authority();
    OpalSystemWaitSet *set = system_wait_set_new().value;
    OpalMonotonicTimer *timer = monotonic_timer_new().value;
    assert(set && timer);
    void *source = monotonic_timer_readiness_source(timer);
    OpalSystemOwnedWaitRegistration *handles[32];
    for (size_t i = 0; i < 32; ++i) {
        handles[i] = system_wait_set_register_owned(set, source).value;
        assert(handles[i]);
    }
    for (size_t i = 0; i < 32; i += 2) {
        if (i % 4 == 0) assert(!system_owned_wait_registration_remove(handles[i]).error);
        __opal_using_cleanup_system_owned_wait_registration_drop(handles[i]);
        assert(!set->entries[i].active && !set->entries[i].source);
    }
    OpalSystemWaitRegistration *ordinary = system_wait_set_register(set, source).value;
    assert(ordinary && !system_owned_wait_registration_remove(handles[1]).error);
    assert(!system_owned_wait_registration_remove(handles[1]).error);
    assert(!system_owned_wait_registration_retarget(handles[3], source).error);
    __opal_using_cleanup_system_wait_set_drop(set);
    assert(!ordinary->wait_set);
    free(ordinary);
    for (size_t i = 1; i < 32; i += 2) {
        const char *invalid = "SystemWaitSetError.RegistrationLifetimeInvalid";
        assert(!strcmp(system_owned_wait_registration_retarget(handles[i], source).error, invalid));
        assert(!strcmp(system_owned_wait_registration_remove(handles[i]).error, invalid));
        __opal_using_cleanup_system_owned_wait_registration_drop(handles[i]);
    }
    set = system_wait_set_new().value;
    handles[0] = system_wait_set_register_owned(set, source).value;
    assert(handles[0]);
    monotonic_timer_drop(timer);
    assert(!opal_readiness_source_is_ready(set->entries[0].source));
    assert(system_wait_set_register_owned(set, source).error);
    assert(system_owned_wait_registration_retarget(handles[0], source).error);
    assert(set->count == 1 && set->entries[0].active);
    __opal_using_cleanup_system_owned_wait_registration_drop(handles[0]);
    assert(system_wait_set_register_owned(set, source).error);
    assert(system_wait_set_register(set, source).error);
    assert(!opal_readiness_source_is_ready(source));
    opal_rc_dec(source);
    system_wait_set_drop(set);
    return 0;
}

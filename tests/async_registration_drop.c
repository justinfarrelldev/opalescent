/* Exercise both destruction orders across wait-entry storage growth. */
#include <assert.h>

/* Deliberately keep both RC shares on the owner thread. The request
 * publishes the payload, not the subsequent join or a second mutex. */
typedef struct Observation {
    OpalCancellationToken *token;
    int payload;
} Observation;

static void *observe_request(void *data) {
    Observation *observation = data;
    while (!opal_token_requested(observation->token)) sched_yield();
    assert(observation->payload == 42);
    assert(opal_token_requested(observation->token));
    return NULL;
}

static void publish_request(void) {
    void *source = cancellation_source_new().value;
    Observation observation = {cancellation_token(source), 0};
    pthread_t worker;
    assert(!opal_token_requested(observation.token));
    assert(!pthread_create(&worker, NULL, observe_request, &observation));
    observation.payload = 42;
    cancellation_request(source);
    cancellation_source_drop(source);
    assert(!pthread_join(worker, NULL));
    opal_rc_dec(observation.token);
}

static void request_generation_is_sticky(void) {
    void *source = cancellation_source_new().value;
    OpalCancellationToken *before = cancellation_token(source);
    OpalCancellationToken stale = *before;
    ++stale.generation;
    cancellation_request(source);
    cancellation_request(source);
    OpalCancellationToken *after = cancellation_token(source);
    cancellation_source_drop(source);
    assert(terminal_session_read_event_sync(NULL, NULL, &stale).error);
    for (int i = 0; i < 2; ++i) {
        OpalCancellationToken *token = i ? after : before;
        FsHandleResult result = terminal_session_read_event_sync(NULL, NULL, token);
        assert(!result.error && opal_terminal_tag_of(result.value) == 12);
        free(result.value);
        opal_rc_dec(token);
    }
}

static void tokens_outlive_request_authority(void) {
    for (int requested = 0; requested <= 1; ++requested) {
        void *source = cancellation_source_new().value;
        OpalCancellationToken *first = cancellation_token(source);
        OpalCancellationToken *last = cancellation_token(source);
        if (requested) cancellation_request(source);
        cancellation_source_drop(source);
        assert(opal_token_requested(first) == requested);
        opal_rc_dec(first);
        void *replacement = cancellation_source_new().value;
        cancellation_request(replacement);
        assert(last->source != replacement && opal_token_requested(last) == requested);
        assert(last->generation == last->source->generation);
        cancellation_source_drop(replacement);
        opal_rc_dec(last);
    }
}

int main(void) {
    publish_request();
    request_generation_is_sticky();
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
    OpalSystemWaitSet *other = system_wait_set_new().value;
    assert(!strcmp(system_wait_set_remove(other, ordinary).error, "SystemWaitSetError.WrongSet"));
    OpalSystemWaitRegistration copy = *ordinary;
    assert(!strcmp(system_wait_set_remove(set, &copy).error, "SystemWaitSetError.UnauthenticatedRegistration"));
    assert(set->entries[32].active && set->entries[32].source == source);
    OpalSystemWaitRegistration *discarded = system_wait_set_register(set, source).value;
    opal_rc_dec(discarded);
    assert(!set->entries[33].authority && set->entries[33].active);
    size_t old_capacity = set->capacity;
    while (set->capacity == old_capacity) {
        OpalSystemWaitRegistration *next = system_wait_set_register(set, source).value;
        assert(next);
        opal_rc_dec(next);
    }
    assert(!system_wait_set_remove(set, ordinary).error);
    assert(!system_wait_set_remove(set, ordinary).error);
    assert(!set->entries[32].active && set->entries[33].active);
    assert(ordinary && !system_owned_wait_registration_remove(handles[1]).error);
    assert(!system_owned_wait_registration_remove(handles[1]).error);
    assert(!system_owned_wait_registration_retarget(handles[3], source).error);
    __opal_using_cleanup_system_wait_set_drop(set);
    assert(!ordinary->wait_set);
    assert(!strcmp(system_wait_set_remove(other, ordinary).error, "SystemWaitSetError.RegistrationLifetimeInvalid"));
    opal_rc_dec(ordinary);
    system_wait_set_drop(other);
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

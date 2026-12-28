/* Owner-only bridge. Include after the scheduler, error and diagnostic
 * definitions; the process service receives only the encoded reservation. */
#ifndef OPAL_ISOLATED_TASK_H
#define OPAL_ISOLATED_TASK_H
#include "opal_isolated_service.h"
#include "opal_isolated_value.h"

typedef struct OpalIsolatedTaskRequest OpalIsolatedTaskRequest;
typedef struct {
    uint64_t first_task;
    size_t omitted;
#ifdef OPAL_ASYNC_OUTPUT
    char first_site[OPAL_DIAGNOSTIC_BUFFER_CAP];
#endif
} OpalIsolatedStopReport;

/* Enter before scheduling a root and leave after its queue drains. A
 * nested executor cannot borrow or tear down another root's budget. */
typedef struct OpalIsolatedTaskScope {
    struct OpalIsolatedTaskScope *previous;
    OpalIsolatedService *service;
    OpalIsolatedTaskRequest *first_waiter, *last_waiter;
    OpalIsolatedStopReport stop_report;
    int launch_error;
} OpalIsolatedTaskScope;
static OPAL_THREAD_LOCAL OpalIsolatedTaskScope *opal_isolated_task_scope;

static void opal_isolated_task_enter(OpalIsolatedTaskScope *scope) {
    *scope = (OpalIsolatedTaskScope){.previous = opal_isolated_task_scope};
    opal_isolated_task_scope = scope;
}

static void opal_isolated_task_report_stop(OpalIsolatedTaskScope *scope) {
    const OpalIsolatedStopReport *report = &scope->stop_report;
    if (!report->first_task) return;
    if (scope->previous) {
        OpalIsolatedStopReport *outer = &scope->previous->stop_report;
        if (!outer->first_task) *outer = *report;
        else if (SIZE_MAX - outer->omitted <= report->omitted) outer->omitted = SIZE_MAX;
        else outer->omitted += 1 + report->omitted;
        return;
    }
    /* Like the scheduler's stop report, use stderr only after the outer
     * scheduler and its output coordinator have drained. Never replay
     * child output through a new terminal lease or occupy its queue. */
    const char *site = "";
#ifdef OPAL_ASYNC_OUTPUT
    site = report->first_site;
#endif
    fprintf(stderr, "Opalescent: isolated stop report\n"
        "  Isolated process outcome unknown for task %" PRIu64 "%s%s; external effects may have occurred.\n",
        report->first_task, site[0] ? " at " : "", site);
    if (report->omitted) fprintf(stderr, "  %s%zu more unknown outcomes\n",
        report->omitted == SIZE_MAX ? "at least " : "", report->omitted);
}

static void opal_isolated_task_leave(OpalIsolatedTaskScope *scope) {
    if (opal_isolated_task_scope != scope || scope->first_waiter || scope->last_waiter) abort();
    opal_isolated_service_drop(scope->service);
    opal_isolated_task_scope = scope->previous;
    opal_isolated_task_report_stop(scope);
}

enum { OPAL_PROCESS_WORKERS = 2, OPAL_PROCESS_JOBS = 6,
       OPAL_PROCESS_BYTES = 64 * 1024 * 1024, OPAL_PROCESS_GRACE_MS = 100 };

struct OpalIsolatedTaskRequest {
    OpalAsyncTimer poll; /* Must be first: the scheduler parks this timer. */
    OpalIsolatedServiceJob *job;
    OpalIsolatedTaskScope *waiting_scope;
    OpalIsolatedTaskRequest *previous_waiter, *next_waiter;
    uint32_t entry, count;
    uint8_t tag;
    uint8_t *types;
    uint64_t *words;
    const char **texts;
    char *legacy;
    OpalIsolatedErrorType *exact_errors;
    size_t exact_count, exact_bytes;
    uint64_t input_size;
    bool invalid, measured, unknown_outcome;
#ifdef OPAL_ASYNC_OUTPUT
    uint64_t diagnostic_generation;
#endif
};

static void opal_isolated_task_unlink_waiter(OpalIsolatedTaskRequest *request) {
    OpalIsolatedTaskScope *scope = request->waiting_scope;
    if (!scope) return;
    if (request->previous_waiter) request->previous_waiter->next_waiter = request->next_waiter;
    else scope->first_waiter = request->next_waiter;
    if (request->next_waiter) request->next_waiter->previous_waiter = request->previous_waiter;
    else scope->last_waiter = request->previous_waiter;
    request->previous_waiter = request->next_waiter = NULL;
    request->waiting_scope = NULL;
    opal_async_owner(request)->notify_worker_stop = NULL;
}

static void opal_isolated_task_drop_inputs(OpalIsolatedTaskRequest *request) {
    if (request->texts)
        for (uint32_t i = 0; i < request->count; ++i) opal_string_release((char *)request->texts[i]);
    free(request->texts);
    free(request->words);
    free(request->types);
    request->texts = NULL;
    request->words = NULL;
    request->types = NULL;
}

static void opal_isolated_task_drop(void *frame) {
    OpalIsolatedTaskRequest *request = frame;
    if (request->job) abort();
    opal_isolated_task_unlink_waiter(request);
    opal_isolated_task_drop_inputs(request);
    free(request->legacy);
    request->legacy = NULL;
    for (size_t i = 0; i < request->exact_count; ++i) {
        free((char *)request->exact_errors[i].family);
        free((char *)request->exact_errors[i].name);
    }
    free(request->exact_errors);
    request->exact_errors = NULL;
    request->exact_count = 0;
}

static bool opal_isolated_task_measure(OpalIsolatedTaskRequest *request) {
    if (request->invalid) return false;
    size_t left = OPAL_ISOLATED_PACKET_LIMIT;
    for (uint32_t i = 0; i < request->count; ++i) {
        if (request->types[i] != OPAL_ISOLATED_TEXT) continue;
        const char *text = request->texts[i];
        if (!text) return false;
        size_t length = strnlen(text, left + 1);
        if (length > left) return false;
        request->words[i] = length;
        left -= length;
    }
    return opal_isolated_values_encode(request->types, request->words, request->texts, request->count,
        NULL, OPAL_ISOLATED_PACKET_LIMIT, &request->input_size);
}

static void opal_isolated_task_stop(void *frame) {
    OpalIsolatedTaskRequest *request = frame;
    if (request->job) opal_isolated_service_cancel(request->job);
    else opal_isolated_task_unlink_waiter(request);
}

static void opal_isolated_task_enqueue(OpalIsolatedTaskScope *scope, OpalIsolatedTaskRequest *request) {
    request->waiting_scope = scope;
    request->previous_waiter = scope->last_waiter;
    if (scope->last_waiter) scope->last_waiter->next_waiter = request;
    else scope->first_waiter = request;
    scope->last_waiter = request;
    opal_async_owner(request)->notify_worker_stop = opal_isolated_task_stop;
}

#ifdef OPAL_ASYNC_OUTPUT
static void opal_isolated_task_note(void *context, const uint8_t *bytes, size_t size) {
    const OpalIsolatedTaskRequest *request = context;
    /* A buffered subprocess diagnostic has no independent lease on a new
     * terminal generation. Discard it rather than replaying across one. */
    if (request->diagnostic_generation != opal_terminal_generation ||
        size > OPAL_ISOLATED_DIAGNOSTIC_LIMIT || memchr(bytes, 0, size)) return;
    char text[OPAL_ISOLATED_DIAGNOSTIC_LIMIT + 1];
    memcpy(text, bytes, size);
    text[size] = 0;
    opal_async_diagnostic_string(text);
}
#endif

static void opal_isolated_task_note_unknown_outcome(OpalIsolatedTaskRequest *request, bool stopping) {
    if (!stopping) {
#ifdef OPAL_ASYNC_OUTPUT
        const uint8_t unknown[] = "Isolated process outcome unknown; external effects may have occurred.";
        opal_isolated_task_note(request, unknown, sizeof(unknown) - 1);
#else
        (void)request;
#endif
        return;
    }
    OpalIsolatedStopReport *report = &opal_isolated_task_scope->stop_report;
    if (!report->first_task) {
        const OpalAsyncTask *task = opal_current_task;
        report->first_task = task->diagnostic_id;
#ifdef OPAL_ASYNC_OUTPUT
        diagnostic_sanitize(task->construction_site ? task->construction_site : task->creation_site,
            report->first_site);
#endif
    } else if (report->omitted < SIZE_MAX) ++report->omitted;
}

static char *opal_isolated_task_failure(OpalIsolatedStatus status, int os_error, int exit_code,
    int signal, bool unknown, char *application) {
    const char *name;
    switch (status) {
    case OPAL_ISOLATED_LAUNCH_FAILURE: name = "ProcessLaunchError"; break;
    case OPAL_ISOLATED_TRANSFER_FAILURE: name = "ProcessTransferError"; break;
    case OPAL_ISOLATED_COMMUNICATION_FAILURE: name = "ProcessCommunicationError"; break;
    case OPAL_ISOLATED_UNEXPECTED_EXIT: name = "ProcessUnexpectedExitError"; break;
    default: abort();
    }
    char *error = opal_error_new(name);
    if (os_error || exit_code || signal || unknown || application) {
        OpalErrorMeta *meta = opal_error_alloc_meta(error);
        if (!meta) abort();
        if (os_error || exit_code || signal || unknown) {
            char details[160];
            snprintf(details, sizeof(details), "Isolated process: OS error %d, exit code %d, signal %d%s",
                os_error, exit_code, signal, unknown ? "; outcome unknown (external effects may have occurred)" : "");
            meta->cause = opal_error_new(details);
        }
        if (application) opal_error_suppress_owned(error, application);
    }
    return error;
}

static char *opal_isolated_task_transfer_failure(void) { return opal_error_new("ProcessTransferError"); }

/* Return one native success slot plus the checked error, even for void.
 * Store narrow bit patterns at the field's own address on either endianness. */
static bool opal_isolated_task_success(OpalIsolatedTaskRequest *request, const OpalIsolatedOutcome *outcome) {
    uint64_t word = 0;
    char *text = NULL;
    if (!opal_isolated_values_decode(outcome->bytes, outcome->size, &request->tag, 1, &word, &text)) return false;
    void **slot = &request->poll.result.value;
    switch (request->tag) {
    case OPAL_ISOLATED_VOID: break;
    case OPAL_ISOLATED_TEXT: *slot = text; break;
    case OPAL_ISOLATED_BOOL: case OPAL_ISOLATED_I8: case OPAL_ISOLATED_U8: {
        uint8_t value = (uint8_t)word;
        memcpy(slot, &value, sizeof(value));
        break;
    }
    case OPAL_ISOLATED_I16: case OPAL_ISOLATED_U16: {
        uint16_t value = (uint16_t)word;
        memcpy(slot, &value, sizeof(value));
        break;
    }
    case OPAL_ISOLATED_I32: case OPAL_ISOLATED_U32: case OPAL_ISOLATED_F32: {
        uint32_t value = (uint32_t)word;
        memcpy(slot, &value, sizeof(value));
        break;
    }
    default:
        _Static_assert(sizeof(*slot) == sizeof(word), "isolated checked word ABI");
        memcpy(slot, &word, sizeof(word));
        break;
    }
    return true;
}

/* Poll exposes the finished packet only after the child has been reaped.
 * Validate the whole list before staging any part of it on this task. */
static bool opal_isolated_task_import_notes(const OpalIsolatedOutcome *outcome) {
    OpalIsolatedStopNotes notes;
    if (!opal_isolated_stop_notes_decode(outcome->bytes, outcome->size, &notes)) return false;
    for (size_t i = 0; i < notes.count; ++i) {
        opal_async_suppress(notes.names[i]);
        opal_string_release(notes.names[i]);
    }
    if (notes.omitted) opal_notes_add_omitted(opal_async_notes_for(opal_current_task), notes.omitted);
    return true;
}

static int32_t opal_isolated_task_finish(OpalIsolatedTaskRequest *request, char *error) {
    /* Recheck after import. A deadline reached during decode still wins. An
     * explicit cancellation, unlike inherited stop, may observe real errors. */
    bool stopping = opal_async_loop_stop();
    bool stop = stopping && (!error || opal_async_cleanup_stop());
    if (request->unknown_outcome) opal_isolated_task_note_unknown_outcome(request, stopping);
    if (stop) {
        if (error) {
            opal_async_suppress(error);
            opal_string_release(error);
        } else if (request->tag == OPAL_ISOLATED_TEXT) opal_string_release(request->poll.result.value);
        request->poll.result.value = NULL;
    }
    opal_isolated_task_drop(request);
    if (stop) return OPAL_ASYNC_CANCELLED;
    request->poll.result.error = error;
    opal_async_publish(request, &request->poll.result);
    return OPAL_ASYNC_DONE;
}

static void opal_isolated_task_release_job(OpalIsolatedTaskRequest *request) {
    opal_current_task->notify_worker_stop = NULL;
    opal_isolated_service_release(request->job);
    request->job = NULL;
}

static int32_t opal_isolated_task_admit(OpalIsolatedTaskRequest *request) {
    if (!request->measured) {
        if (!opal_isolated_task_measure(request))
            return opal_isolated_task_finish(request, opal_isolated_task_transfer_failure());
        request->measured = true;
    }
    if (opal_async_loop_stop()) return opal_isolated_task_finish(request, NULL);
    OpalIsolatedTaskScope *scope = opal_isolated_task_scope;
    if (!scope) abort();
    if (!request->waiting_scope) opal_isolated_task_enqueue(scope, request);
    /* Even a smaller later request must not take the free fragment the
     * head needs to combine with future releases. */
    if (scope->first_waiter != request) return OPAL_ASYNC_TIMER;
    if (!scope->service && !scope->launch_error)
        scope->service = opal_isolated_service_new("/proc/self/exe", OPAL_PROCESS_WORKERS, OPAL_PROCESS_JOBS,
            OPAL_PROCESS_BYTES, OPAL_PROCESS_GRACE_MS, &scope->launch_error);
    if (!scope->service) return opal_isolated_task_finish(request,
        opal_isolated_task_failure(OPAL_ISOLATED_LAUNCH_FAILURE, scope->launch_error, 0, 0, false, NULL));
    /* Stop notes are not checked application results and may carry descendant
     * failures even when this entry has no declared application errors. */
    size_t limit = request->tag == OPAL_ISOLATED_TEXT ? OPAL_ISOLATED_PACKET_LIMIT :
        (size_t)opal_isolated_error_limit();
    uint8_t *input;
    OpalIsolatedStatus status = opal_isolated_service_reserve(scope->service, request->entry,
        (size_t)request->input_size, limit, &request->job, &input);
    if (status == OPAL_ISOLATED_WAIT) return OPAL_ASYNC_TIMER;
    if (status != OPAL_ISOLATED_OK) return opal_isolated_task_finish(request, opal_isolated_task_transfer_failure());
    opal_isolated_task_unlink_waiter(request);
    uint64_t wrote;
    bool encoded = opal_isolated_values_encode(request->types, request->words, request->texts,
        request->count, input, request->input_size, &wrote) && wrote == request->input_size;
    opal_isolated_task_drop_inputs(request);
    if (!encoded || opal_async_loop_stop()) {
        opal_isolated_service_cancel(request->job);
        if (!opal_isolated_service_poll(request->job, NULL, NULL)) abort();
        opal_isolated_task_release_job(request);
        return opal_isolated_task_finish(request, encoded ? NULL : opal_isolated_task_transfer_failure());
    }
#ifdef OPAL_ASYNC_OUTPUT
    request->diagnostic_generation = opal_terminal_generation;
#endif
    opal_current_task->notify_worker_stop = opal_isolated_task_stop;
    opal_isolated_service_submit(request->job);
    return OPAL_ASYNC_TIMER;
}

static int32_t opal_isolated_task_step(void *frame) {
    OpalIsolatedTaskRequest *request = frame;
    int stop = opal_async_loop_stop();
    request->poll.armed = 0;
    if (!request->job) return stop ? opal_isolated_task_finish(request, NULL) : opal_isolated_task_admit(request);
    if (stop) opal_isolated_task_stop(frame);
    OpalIsolatedDiagnostic diagnostic = NULL;
#ifdef OPAL_ASYNC_OUTPUT
    diagnostic = opal_isolated_task_note;
#endif
    const OpalIsolatedOutcome *outcome = opal_isolated_service_poll(request->job, diagnostic, request);
    if (!outcome) return OPAL_ASYNC_TIMER;
    stop = opal_async_loop_stop();
    char *error = NULL;
    if (outcome->kind == OPAL_ISOLATED_APPLICATION_ERROR && (request->legacy || request->exact_count))
        (void)opal_isolated_error_decode(outcome->bytes, outcome->size, request->exact_errors,
            request->exact_count, request->legacy, &error);
    bool invalid_notes = outcome->kind == OPAL_ISOLATED_STOPPED && !opal_isolated_task_import_notes(outcome);
    if (outcome->status != OPAL_ISOLATED_OK) {
        error = opal_isolated_task_failure(outcome->status, outcome->os_error, outcome->exit_code,
            outcome->signal, outcome->unknown_outcome, error);
    } else if (outcome->kind == OPAL_ISOLATED_APPLICATION_ERROR) {
        if (!error) error = opal_isolated_task_transfer_failure();
    } else if (invalid_notes) {
        error = opal_isolated_task_transfer_failure();
    } else if (!stop) {
        if (outcome->kind != OPAL_ISOLATED_SUCCESS) error = opal_error_new("ProcessUnexpectedExitError");
        else if (!opal_isolated_task_success(request, outcome)) error = opal_isolated_task_transfer_failure();
    }
    request->unknown_outcome = outcome->unknown_outcome;
    opal_isolated_task_release_job(request);
    return opal_isolated_task_finish(request, error);
}

static char *opal_isolated_task_copy_identity(const char *text, size_t length) {
    char *copy = malloc(length + 1);
    if (!copy) abort();
    memcpy(copy, text, length + 1);
    return copy;
}

void *opal_std_process_new(uint32_t entry, const uint8_t *input_tags, uint32_t count,
    uint32_t result_tag, const char *legacy_type) {
    OpalAsyncTask *task = opal_async_new(sizeof(OpalIsolatedTaskRequest), opal_isolated_task_step);
    OpalIsolatedTaskRequest *request = opal_async_frame(task);
    request->entry = entry;
    request->tag = (uint8_t)result_tag;
    request->count = count;
    request->invalid = !entry || result_tag < OPAL_ISOLATED_VOID || result_tag > OPAL_ISOLATED_TEXT ||
        count > OPAL_ISOLATED_PACKET_LIMIT || (count && !input_tags);
    if (!request->invalid && legacy_type) {
        size_t length = strnlen(legacy_type, OPAL_ERROR_IDENTITY_BYTES);
        if (!length || length == OPAL_ERROR_IDENTITY_BYTES) request->invalid = true;
        else request->legacy = opal_isolated_task_copy_identity(legacy_type, length);
    }
    if (!request->invalid && count) {
        request->types = malloc(count);
        request->words = calloc(count, sizeof(*request->words));
        request->texts = calloc(count, sizeof(*request->texts));
        if (!request->types || !request->words || !request->texts) abort();
        memcpy(request->types, input_tags, count);
    }
    request->poll.duration = OPAL_ISOLATED_SERVICE_POLL_MS;
    request->poll.drain_on_stop = 1;
    opal_async_set_cold_drop(task, opal_isolated_task_drop);
    return task;
}

/* Add one exact declared error before scheduling. A NULL family matches a
 * bare name. Exact declarations and the legacy adapter are alternatives. */
void opal_std_process_error(void *task, const char *family, const char *name) {
    OpalAsyncTask *owner = task;
    if (owner->state != OPAL_COLD) abort();
    OpalIsolatedTaskRequest *request = opal_async_frame(owner);
    if (request->invalid) return;
    size_t name_length = name ? strnlen(name, OPAL_ERROR_IDENTITY_BYTES) : 0;
    size_t family_length = family ? strnlen(family, OPAL_ERROR_IDENTITY_BYTES) : 0;
    size_t bytes = sizeof(*request->exact_errors) + name_length + 1 + (family ? family_length + 1 : 0);
    if (request->legacy || !name_length || name_length == OPAL_ERROR_IDENTITY_BYTES ||
        (family && (!family_length || family_length == OPAL_ERROR_IDENTITY_BYTES)) ||
        bytes > OPAL_ISOLATED_PACKET_LIMIT - request->exact_bytes) {
        request->invalid = true;
        return;
    }
    OpalIsolatedErrorType *errors = realloc(request->exact_errors, (request->exact_count + 1) * sizeof(*errors));
    if (!errors) abort();
    request->exact_errors = errors;
    errors[request->exact_count++] = (OpalIsolatedErrorType){
        family ? opal_isolated_task_copy_identity(family, family_length) : NULL,
        opal_isolated_task_copy_identity(name, name_length)};
    request->exact_bytes += bytes;
}

static OpalIsolatedTaskRequest *opal_isolated_task_capture(OpalAsyncTask *task, uint32_t index) {
    OpalIsolatedTaskRequest *request = opal_async_frame(task);
    if (task->state != OPAL_COLD || index >= request->count) abort();
    return request;
}

void opal_std_process_word(void *task, uint32_t index, uint64_t value) {
    OpalIsolatedTaskRequest *request = opal_isolated_task_capture(task, index);
    if (request->invalid) return;
    if (request->types[index] == OPAL_ISOLATED_TEXT) abort();
    request->words[index] = value;
}

void opal_std_process_text(void *task, uint32_t index, const char *text) {
    OpalIsolatedTaskRequest *request = opal_isolated_task_capture(task, index);
    if (request->invalid) return;
    if (request->types[index] != OPAL_ISOLATED_TEXT || request->texts[index]) abort();
    opal_async_pin_string(task, text);
    request->texts[index] = opal_string_retain((char *)text);
}
#endif

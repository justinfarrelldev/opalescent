/* One reusable native artifact, one fresh process per selected case attempt. */
#include "opal_testing_worker.h"
#include "opal_testing_offline.h"
#include "opal_async_observer.h"
#include "opal_rc.h"
#include "opal_testing_doubles.h"
#include "opal_testing_attachments.h"
#include <errno.h>
#include <inttypes.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef struct {
    FILE *stream;
    int failed;
    uint64_t callback_index;
} OpalTestTransport;

static void json_content(FILE *stream, const char *text) {
    const unsigned char *cursor = (const unsigned char *)(text ? text : "");
    for (; *cursor; ++cursor) {
        if (*cursor == '"' || *cursor == '\\') {
            fputc('\\', stream); fputc(*cursor, stream);
        } else if (*cursor < 32) {
            fprintf(stream, "\\u%04x", (unsigned int)*cursor);
        } else {
            fputc(*cursor, stream);
        }
    }
}

static void json_text(FILE *stream, const char *text) {
    fputc('"', stream);
    json_content(stream, text);
    fputc('"', stream);
}

static void phase_event(OpalTestPhase phase, void *context) {
    OpalTestTransport *transport = (OpalTestTransport *)context;
    if (fprintf(transport->stream, "{\"event\":\"phase\",\"phase\":%d}\n", (int)phase) < 0 ||
        fflush(transport->stream)) transport->failed = 1;
}

static void callback_event(int finished, const OpalTestCallback *callback,
    OpalTestPhase phase, const char *world, int status, int passed, uint64_t duration_ms, void *context) {
    OpalTestTransport *transport = context;
    if (!finished) ++transport->callback_index;
    FILE *stream = transport->stream;
    fprintf(stream, "{\"event\":\"callback\",\"stage\":\"%s\",\"index\":%" PRIu64 ",\"phase\":%d,\"world\":",
        finished ? "finish" : "start", transport->callback_index, (int)phase);
    json_text(stream, world);
    fputs(",\"file\":", stream); json_text(stream, callback->file);
    fprintf(stream, ",\"offset\":%" PRIu64 ",\"length\":%" PRIu64 ",\"status\":%d,\"passed\":%s,\"duration_ms\":%" PRIu64 "}\n",
        callback->offset, callback->length, status, passed ? "true" : "false", duration_ms);
    if (ferror(stream) || fflush(stream)) transport->failed = 1;
}

static void double_event(const OpalTestDoubleDescriptor *descriptor, int active, void *context) {
    OpalTestTransport *transport = context;
    FILE *stream = transport->stream;
    fputs("{\"event\":\"double\",\"identity\":", stream); json_text(stream, descriptor->identity);
    fputs(",\"edge\":", stream); json_text(stream, descriptor->edge);
    fprintf(stream, ",\"active\":%s}\n", active ? "true" : "false");
    if (ferror(stream) || fflush(stream)) transport->failed = 1;
}

static void attachment_event(const OpalTestAttachment *attachment, void *context) {
    OpalTestTransport *transport = context;
    FILE *stream = transport->stream;
    fputs("{\"event\":\"attachment\",\"name\":", stream); json_text(stream, attachment->name);
    fputs(",\"mime\":\"text/plain; charset=utf-8\",\"text\":", stream); json_text(stream, attachment->text);
    fputs("}\n", stream);
    if (ferror(stream) || fflush(stream)) transport->failed = 1;
}

/* The worker captures stderr to a regular file, which the best-effort
 * diagnostic sink intentionally rejects. Send one bounded report instead. */
static void slow_turn_event(uint64_t count, int64_t longest_ms, void *context) {
    char message[192];
    snprintf(message, sizeof(message),
        OPAL_SLOW_TURN_MESSAGE " (slow turns: %" PRIu64 ")",
        longest_ms, count);
    const OpalTestAttachment warning = {"async scheduler warning", message};
    attachment_event(&warning, context);
}

static void failure_record(FILE *stream, const OpalTestFailure *failure) {
    fprintf(stream, "{\"id\":%" PRIu64 ",\"primary_failure_id\":%" PRIu64
        ",\"parent_failure_id\":%" PRIu64 ",\"kind\":%d,\"phase\":%d,\"message\":",
        failure->id, failure->primary_failure_id, failure->parent_failure_id,
        (int)failure->kind, (int)failure->phase);
    json_text(stream, failure->message);
    fputs(",\"file\":", stream); json_text(stream, failure->file);
    fprintf(stream, ",\"offset\":%" PRIu64 ",\"length\":%" PRIu64 "}",
        failure->offset, failure->length);
}

static int finish_result(OpalTestTransport *transport, int failed,
    const OpalTestLifecycleResult *result) {
    FILE *stream = transport->stream;
    fputs("{\"event\":\"result\",\"case_id\":", stream);
    json_text(stream, opal_test_case_id());
    fprintf(stream, ",\"attempt\":%" PRIu64 ",\"status\":\"%s\",\"primary_failure_id\":%" PRIu64
        ",\"body_started\":%s,\"body_passed\":%s,\"initialized_worlds\":%zu,\"entered_scopes\":%zu,\"failures\":[",
        opal_test_attempt_number(), failed ? "failed" : "passed", opal_test_primary_failure_id(),
        result->body_started ? "true" : "false", result->body_passed ? "true" : "false",
        result->initialized_worlds, result->entered_scopes);
    for (size_t index = 0; index < opal_test_failure_count(); ++index) {
        if (index) fputc(',', stream);
        failure_record(stream, opal_test_failure_at(index));
    }
    fputs("]}\n", stream);
    if (ferror(stream) || fflush(stream)) transport->failed = 1;
    return transport->failed ? 2 : (failed ? 1 : 0);
}

static int infrastructure_failures(FILE *stream, const char *first, const char *second) {
    fputs("{\"event\":\"infrastructure\",\"message\":\"", stream);
    if (first) json_content(stream, first);
    if (first && second) fputs("; ", stream);
    if (second) json_content(stream, second);
    fputs("\"}\n", stream);
    (void)fclose(stream);
    return 2;
}

static int infrastructure_failure(FILE *stream, const char *message) {
    return infrastructure_failures(stream, message, NULL);
}

/* The graph cannot be safely unwound. Flush only this worker's protocol
 * record; avoid running teardown or exit handlers on inconsistent owners. */
static void async_leak(const char *kind, uint64_t owner, const char *site, void *context) {
    OpalTestTransport *transport = context;
    FILE *stream = transport->stream;
    fprintf(stream, "{\"event\":\"infrastructure\",\"message\":\"live %s, owner task #%" PRIu64 ", created at ",
            kind, owner);
    json_content(stream, site);
    fputs("\"}\n", stream);
    (void)fclose(stream);
    _Exit(2);
}

typedef struct {
    const char *http;
    const char *tcp;
} OpalTestScriptFailures;

static int scripted_transport_needs_verification(void) {
    extern int opal_testing_http_has_script(void);
#if !OPAL_WINDOWS
    extern int opal_testing_tcp_has_script(void);
    if (opal_testing_tcp_has_script()) return 1;
#endif
    return opal_testing_http_has_script();
}

static void verify_scripted_transport(void *context) {
    extern const char *opal_testing_http_verify(void);
    OpalTestScriptFailures failures = {.http = opal_testing_http_verify()};
#if !OPAL_WINDOWS
    extern const char *opal_testing_tcp_verify(void);
    failures.tcp = opal_testing_tcp_verify();
#endif
    /* A standalone infrastructure event would discard the ordinary result. */
    if (opal_test_attempt_failed()) {
        if (failures.http)
            opal_test_record_failure(OPAL_TEST_FAILURE_INFRASTRUCTURE, failures.http, "", 0, 0);
        if (failures.tcp)
            opal_test_record_failure(OPAL_TEST_FAILURE_INFRASTRUCTURE, failures.tcp, "", 0, 0);
    } else {
        OpalTestScriptFailures *standalone = context;
        *standalone = failures;
    }
}

int main(int argc, char **argv) {
    if (argc != 4) return 2;
    /* Exclusive creation prevents accidentally reporting a stale prior attempt. */
    FILE *stream = fopen(argv[3], "wx");
    if (!stream) return 2;
#if defined(__linux__)
    if (!opal_test_offline()) return infrastructure_failure(stream, "could not deny network access in offline worker");
#endif
    errno = 0;
    char *end = NULL;
    unsigned long long parsed = strtoull(argv[2], &end, 10);
    if (errno || !argv[2][0] || argv[2][0] == '-' || !end || *end ||
        !parsed || parsed > INT64_MAX) return infrastructure_failure(stream, "invalid native attempt number");
    const OpalTestCaseDescriptor *descriptor = NULL;
    for (size_t index = 0; index < opal_test_compiled_case_count; ++index) {
        if (!strcmp(argv[1], opal_test_compiled_cases[index].identity)) {
            descriptor = opal_test_compiled_cases[index].descriptor; break;
        }
    }
    if (!descriptor) return infrastructure_failure(stream, "unknown native case identity");
    if (!opal_test_attempt_begin(argv[1], (uint64_t)parsed))
        return infrastructure_failure(stream, "native worker could not begin its attempt");
    OpalTestTransport transport = {stream, 0, 0};
    opal_test_set_callback_observer(callback_event, &transport);
    opal_test_set_attachment_observer(attachment_event, &transport);
    opal_test_set_double_observer(double_event, &transport);
    opal_test_set_phase_observer(phase_event, &transport);
    phase_event(OPAL_TEST_PHASE_STARTUP, &transport);
    OpalTestLifecycleResult result;
    OpalTestScriptFailures standalone = {0};
    opal_test_set_fixture_verifier(scripted_transport_needs_verification,
        verify_scripted_transport, &standalone);
    opal_std_async_set_leak_observer(async_leak, &transport);
    opal_async_set_turn_observer(slow_turn_event, &transport);
    int failed = opal_test_run_case(descriptor, &result);
    opal_async_set_turn_observer(NULL, NULL);
    opal_std_async_set_leak_observer(NULL, NULL);
    opal_test_set_fixture_verifier(NULL, NULL, NULL);
    int script_failed = standalone.http || standalone.tcp;
    int status = script_failed ? 2 : finish_result(&transport, failed, &result);
    opal_test_set_phase_observer(NULL, NULL);
    opal_test_set_callback_observer(NULL, NULL);
    opal_test_set_attachment_observer(NULL, NULL);
    opal_test_set_double_observer(NULL, NULL);
    opal_test_attachments_end();
    opal_test_doubles_end();
    opal_test_attempt_end();
    opal_rc_release_module_roots();
    if (script_failed) return infrastructure_failures(stream, standalone.http, standalone.tcp);
    if (fclose(stream)) return 2;
    return status;
}

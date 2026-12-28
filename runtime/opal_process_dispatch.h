/* Included after the worker thunk ABI and isolated child/value codecs. */
#ifndef OPAL_PROCESS_DISPATCH_H
#define OPAL_PROCESS_DISPATCH_H
#include "opal_isolated_posix.h"

#if OPAL_ISOLATED_POSIX && !defined(OPAL_CHECKED_IMAGE)
/* Generated LLVM stores pointers to this constant layout in the ELF section. */
typedef struct {
    void (*invoke)(OpalWorkView *);
    const uint8_t *tags;
    const char *legacy_type;
    uint32_t count;
    uint32_t result_tag;
} OpalProcessEntry;

extern const OpalProcessEntry *const __start_opal_process_entries[] __attribute__((weak));
extern const OpalProcessEntry *const __stop_opal_process_entries[] __attribute__((weak));

static uint32_t opal_process_entry_count(void) {
    uintptr_t start = (uintptr_t)__start_opal_process_entries;
    uintptr_t end = (uintptr_t)__stop_opal_process_entries;
    size_t stride = sizeof(*__start_opal_process_entries);
    if (!start || end < start || (end - start) % stride) return 0;
    uintptr_t count = (end - start) / stride;
    return count <= UINT32_MAX ? (uint32_t)count : 0;
}

uint32_t opal_std_process_entry(const void *descriptor) {
    uint32_t count = opal_process_entry_count();
    for (uint32_t i = 0; descriptor && i < count; ++i)
        if (__start_opal_process_entries[i] == descriptor) return i + 1;
    return 0;
}

/* Generated calls reference the section slot itself so link-time collection
 * cannot remove the registration. Do not dereference an unlisted address. */
uint32_t opal_std_process_slot(const void *slot) {
    uintptr_t start = (uintptr_t)__start_opal_process_entries;
    uintptr_t address = (uintptr_t)slot;
    if (address < start) return 0;
    uintptr_t offset = address - start;
    size_t stride = sizeof(*__start_opal_process_entries);
    if (offset % stride || offset / stride >= opal_process_entry_count()) return 0;
    return opal_std_process_entry(__start_opal_process_entries[offset / stride]);
}

typedef struct {
    uint8_t *bytes;
    uint64_t size;
    OpalIsolatedPacketKind kind;
} OpalProcessReply;

static bool opal_process_encode_reply(const OpalProcessEntry *entry, const OpalWorkSlot *output,
    const OpalWorkLocalResult *local, uint64_t limit, OpalProcessReply *reply) {
    uint8_t tag = (uint8_t)entry->result_tag;
    const char *text = local->text, *error = local->error;
    if (output->binary) return false;
    if (error) {
        if (!entry->legacy_type || text) return false;
    } else if ((tag == OPAL_ISOLATED_TEXT) != (text != NULL)) return false;
    uint64_t word = text ? opal_isolated_text_size(text) : output->word;
    reply->kind = error ? OPAL_ISOLATED_APPLICATION_ERROR : OPAL_ISOLATED_SUCCESS;
    /* Measure against the owner's reply limit before allocating. */
    bool encoded = false;
    for (unsigned pass = 0; pass < 2; ++pass) {
        encoded = error ? opal_isolated_error_encode(error, entry->legacy_type, reply->bytes, limit, &reply->size)
            : opal_isolated_values_encode(&tag, &word, &text, 1, reply->bytes, limit, &reply->size);
        if (!encoded || pass) break;
        limit = reply->size;
        reply->bytes = malloc((size_t)limit);
        if (!reply->bytes) {
            encoded = false;
            break;
        }
    }
    return encoded;
}

/* A STOPPED packet carries only diagnostics; it never becomes a checked
 * application failure even when a defer propagated an error in the child. */
static bool opal_process_encode_stop(const OpalAsyncSuppressed *notes, size_t limit,
    OpalProcessReply *reply) {
    reply->kind = OPAL_ISOLATED_STOPPED;
    if (!opal_isolated_stop_notes_encode(notes->names, notes->count, notes->omitted, NULL, limit, &reply->size))
        return false;
    reply->bytes = malloc((size_t)reply->size);
    return reply->bytes && opal_isolated_stop_notes_encode(notes->names, notes->count, notes->omitted,
        reply->bytes, (size_t)reply->size, &reply->size);
}

static void opal_process_dispatch(OpalIsolatedChild *child, uint32_t id, const uint8_t *input, size_t size) {
    const OpalProcessEntry *entry = id && id <= opal_process_entry_count() ? __start_opal_process_entries[id - 1] : NULL;
    if (!entry || !entry->invoke || entry->count > size || entry->count > INT32_MAX ||
        entry->count > (SIZE_MAX - sizeof(OpalWorkPacket)) / sizeof(OpalWorkSlot) ||
        entry->result_tag < OPAL_ISOLATED_VOID || entry->result_tag > OPAL_ISOLATED_TEXT) {
        opal_isolated_child_transfer_failure(child);
        return;
    }

    size_t count = entry->count;
    OpalWorkPacket *packet = calloc(1, sizeof(*packet) + count * sizeof(OpalWorkSlot));
    uint64_t *words = count ? calloc(count, sizeof(*words)) : NULL;
    char **texts = count ? calloc(count, sizeof(*texts)) : NULL;
    void **locals = count ? calloc(count, sizeof(*locals)) : NULL;
    OpalWorkLocalResult result = {0};
    OpalProcessReply reply = {0};
    bool stopped = false, encoded = false;
    if (!packet || (count && (!words || !texts || !locals)) ||
        !opal_isolated_values_decode(input, size, entry->tags, count, words, texts)) goto retire;
    for (size_t i = 0; i < count; ++i) {
        packet->inputs[i].word = words[i];
        locals[i] = texts[i];
    }
    packet->count = (int32_t)count;
    stopped = opal_isolated_child_stopping(child);
    if (!stopped) {
        OpalWorkView view = {.packet = packet, .locals = locals, .local_result = &result};
        /* Same synchronous unwind sentinel as a threaded thunk, but no
         * scheduler or in-process worker owns this execution domain. */
        OpalAsyncTask local = {.state = OPAL_RUNNING};
        if (opal_current_task || opal_running_queue || opal_process_active_child) abort();
        opal_current_task = &local;
        opal_process_active_child = child;
        entry->invoke(&view);
        opal_process_active_child = NULL;
        opal_current_task = NULL;
        if (local.first_child || local.shield_depth) abort();
        /* Only a stop observed by the thunk displaces its success. A
         * published checked error still belongs to the owner. */
        stopped = !result.error && local.stop_requested;
        if (!stopped) encoded = opal_process_encode_reply(entry, &packet->output, &result, child->output_limit, &reply);
        else if (local.suppressed && (local.suppressed->count || local.suppressed->omitted))
            encoded = opal_process_encode_stop(local.suppressed, child->output_limit, &reply);
        opal_async_drop_notes(&local);
    }
retire:
    if (texts) for (size_t i = count; i > 0; --i) opal_string_release(texts[i - 1]);
    free(locals);
    free(texts);
    free(words);
    free(packet);
    opal_string_release(result.error);
    opal_string_release(result.text);
    opal_rc_release_domain_roots();
    if (opal_runtime_live_heap_bytes()) abort();
    if (encoded) opal_isolated_child_reply(child, reply.kind, reply.bytes, (size_t)reply.size);
    else if (!stopped || reply.kind == OPAL_ISOLATED_STOPPED) opal_isolated_child_transfer_failure(child);
    free(reply.bytes);
}

/* glibc passes the original argument vector to executable constructors. */
__attribute__((constructor)) static void opal_process_child_start(int argc, char **argv) {
    if (opal_process_entry_count() && opal_isolated_child_requested(argc, argv))
        _Exit(opal_isolated_child_main(opal_process_dispatch));
}
#else
uint32_t opal_std_process_entry(const void *descriptor) {
    (void)descriptor;
    return 0;
}
uint32_t opal_std_process_slot(const void *slot) {
    (void)slot;
    return 0;
}
#endif
#endif

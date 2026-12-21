/* Range operations for scheduler and poll-free callback thunks. Inputs remain borrowed from the caller;
 * a stopped operation returns an empty packet and no share crosses the ABI.
 * The poll never suspends or runs other tasks inside a string mutation. */
#ifndef OPAL_STRING_RANGES_H
#define OPAL_STRING_RANGES_H

typedef int32_t (*OpalRangePoll)(void);

static int opal_range_copy(char *out, const char *src, size_t n, OpalRangePoll poll) {
    while (n) {
        if (poll && poll()) return 0;
        size_t chunk = n < OPAL_SCALAR_SCAN_BYTES ? n : OPAL_SCALAR_SCAN_BYTES;
        memcpy(out, src, chunk);
        out += chunk;
        src += chunk;
        n -= chunk;
    }
    return 1;
}

/* NULL replacement extracts [first, last); an empty replacement deletes it.
 * An insertion replaces an empty interval. An explicit output pointer avoids
 * platform-dependent small-aggregate return conventions. */
void opal_std_string_range_chunked(FsStringResult *out, const char *text,
                                   int64_t first, int64_t last,
                                   const char *replacement, OpalRangePoll poll) {
    *out = (FsStringResult){NULL, NULL};
    if (first < 0 || last < 0) {
        out->error = "StringRangeOutOfBoundsError";
        return;
    }
    if (last < first) {
        out->error = "StringRangeOrderError";
        return;
    }
    size_t start = 0, end = 0, length = 0;
    int64_t seen = 0;
    while (text[length]) {
        if (poll && length % OPAL_SCALAR_SCAN_BYTES == 0 && poll()) return;
        if (opal_utf8_is_scalar_start((unsigned char)text[length])) {
            if (seen == first) start = length;
            if (seen == last) {
                end = length;
                if (!replacement) break;
            }
            ++seen;
        }
        ++length;
    }
    if (seen < last) {
        out->error = "StringRangeOutOfBoundsError";
        return;
    }
    if (seen == first) start = length;
    if (seen == last) end = length;

    /* As in opal_string_scalar_boundary, offset zero precedes even stray
     * continuation bytes (e.g. unvalidated process arguments). */
    if (!first) start = 0;
    if (!last) end = 0;
    size_t prefix = replacement ? start : 0;
    size_t suffix = replacement ? length - end : 0;
    size_t middle = 0;
    if (replacement) {
        while (replacement[middle]) {
            if (poll && middle % OPAL_SCALAR_SCAN_BYTES == 0 && poll()) return;
            ++middle;
        }
    } else {
        replacement = text + start;
        middle = end - start;
    }
    /* The two disjoint source spans together fit inside the input. */
    if (middle > SIZE_MAX - prefix - suffix - 1u) {
        out->error = "AllocationFailureError";
        return;
    }
    size_t total = prefix + middle + suffix;
    /* Never perform a second, unpolled pass to clear the output. The private
     * buffer is fully initialized below or unlinked without reading it. */
    char *result = opal_string_allocate(total + 1u, 0);
    if (!result) {
        out->error = "AllocationFailureError";
        return;
    }
    if (!opal_range_copy(result, text, prefix, poll)
        || !opal_range_copy(result + prefix, replacement, middle, poll)
        || !opal_range_copy(result + prefix + middle, text + end, suffix, poll)) {
        opal_string_release(result);
        return;
    }
    result[total] = '\0';
    out->value = result;
}
#endif

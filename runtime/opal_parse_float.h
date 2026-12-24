/* Private to opal_parse.c. Keep libc's rounding, signed zero, diagnostics
 * and range checks, but never pass an input-sized token to strtof/strtod. */
#ifndef OPAL_PARSE_FLOAT_H
#define OPAL_PARSE_FLOAT_H
#if OPAL_WINDOWS
#include <locale.h>
#else
#include <langinfo.h>
#endif

/* Every binary32/64 value and every midpoint is a multiple of 2^-1075.
 * Even the largest finite value has at most 309 integer decimal places.
 * Keeping 1400 significant digits therefore puts any omitted tail strictly
 * between adjacent rounding boundaries (or exactly on one if all zero).
 * Hexadecimal needs fewer places. A single sticky digit distinguishes the
 * two cases, including at subnormal and overflow boundaries. */
enum { OPAL_FLOAT_DIGITS = 1400, OPAL_FLOAT_BUFFER = OPAL_FLOAT_DIGITS + 48 };

typedef struct {
    const char *next;
    int32_t (*poll)(void);
    unsigned remaining;
    int stopped;
} OpalFloatInput;

/* Peek only at the current byte. Stopping makes every scanner see EOF;
 * callers never publish or parse a stopped prefix. */
static char opal_float_peek(OpalFloatInput *in) {
    if (in->stopped) return 0;
    if (!in->remaining) {
        if (in->poll()) {
            in->stopped = 1;
            return 0;
        }
        in->remaining = 32;
    }
    return *in->next;
}

static char opal_float_advance(OpalFloatInput *in) {
    --in->remaining;
    ++in->next;
    return opal_float_peek(in);
}

static char opal_float_space(OpalFloatInput *in) {
    char c = opal_float_peek(in);
    while (c == ' ' || (c >= '\t' && c <= '\r')) c = opal_float_advance(in);
    return c;
}

static int opal_float_digit(char c, int hex) {
    return (c >= '0' && c <= '9') ||
           (hex && ((c >= 'a' && c <= 'f') || (c >= 'A' && c <= 'F')));
}

/* Preserve the first invalid byte, including a digit following whitespace.
 * An explicit separator prevents it from extending the normalized token. */
static void opal_float_end(OpalFloatInput *in, char *out) {
    char c = opal_float_space(in);
    if (c) {
        *out++ = ' ';
        *out++ = c;
    }
    *out = 0;
}

/* Infinity is bounded. NaN can contain an unbounded identifier or a
 * base-zero integer payload. Preserve short payloads verbatim; for long
 * integers retain the radix and enough digits to preserve overflow. */
static void opal_float_special(OpalFloatInput *in, char *out) {
    char *start = out;
    char c = opal_float_peek(in);
    while (out - start < 9 && ((c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z'))) {
        *out++ = c;
        c = opal_float_advance(in);
    }
    if (c == '(' && out - start == 3 && (start[0] == 'n' || start[0] == 'N') &&
        (start[1] == 'a' || start[1] == 'A') && (start[2] == 'n' || start[2] == 'N')) {
        *out++ = '(';
        char *payload = out;
        c = opal_float_advance(in);
        int radix = 10;
        if (c == '0') {
            *out++ = c;
            c = opal_float_advance(in);
            radix = 8;
            if (c == 'x' || c == 'X') {
                *out++ = c;
                c = opal_float_advance(in);
                radix = 16;
            }
            while (c == '0') c = opal_float_advance(in);
        }
        int numeric = 1;
        while (opal_float_digit(c, 0) || c == '_' || (c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z')) {
            if (!opal_float_digit(c, radix == 16) || (radix == 8 && c > '7')) numeric = 0;
            if (out - payload < 32) *out++ = c;
            c = opal_float_advance(in);
        }
        if (!numeric) {
            out = payload;
            *out++ = '_';
        }
        if (c == ')') {
            *out++ = ')';
            opal_float_advance(in);
        } else {
            /* An incomplete payload leaves '(' as the first invalid byte. */
            *out = 0;
            return;
        }
    }
    opal_float_end(in, out);
}

/* An exponent larger than the entire addressable mantissa cannot be
 * cancelled by its scale. Saturate before multiplying, never after. */
static int64_t opal_float_exponent(OpalFloatInput *in, int hex, char *invalid) {
    char marker = opal_float_peek(in);
    if (hex ? (marker != 'p' && marker != 'P') : (marker != 'e' && marker != 'E')) return 0;
    char c = opal_float_advance(in);
    int negative = c == '-';
    if (negative || c == '+') c = opal_float_advance(in);
    if (!opal_float_digit(c, 0)) *invalid = marker;
    int64_t magnitude = 0;
    while (opal_float_digit(c, 0)) {
        int digit = c - '0';
        if (magnitude > (INT64_MAX - digit) / 10) magnitude = INT64_MAX;
        else magnitude = magnitude * 10 + digit;
        c = opal_float_advance(in);
    }
    return negative ? -magnitude : magnitude;
}

/* Use the calling thread's active numeric locale, like strtod. A partial
 * multibyte radix is not a point: leave its first byte for error reporting.
 * Keep any poll budget spent on a mismatch and never undo a stop. */
static int opal_float_point(OpalFloatInput *in, char c, const char *radix) {
    if (!c || c != *radix) return 0;
    const char *start = in->next;
    while (*++radix) {
        if (opal_float_advance(in) != *radix) {
            in->next = start;
            return 0;
        }
    }
    return 1;
}

static int opal_float_compact(char *out, const char *text, int32_t (*poll)(void)) {
    OpalFloatInput in = {text, poll, 32, 0};
    char c = opal_float_space(&in);
    if (c == '+' || c == '-') {
        *out++ = c;
        c = opal_float_advance(&in);
    }
    if (c == 'i' || c == 'I' || c == 'n' || c == 'N') {
        opal_float_special(&in, out);
        return !in.stopped;
    }
    int hex = 0, point = 0, seen = 0, sticky = 0;
    if (c == '0') {
        c = opal_float_advance(&in);
        if (c == 'x' || c == 'X') {
            *out++ = '0';
            *out++ = c;
            hex = 1;
            c = opal_float_advance(&in);
        } else seen = 1;
    }
    int64_t scale = 0;
    unsigned kept = 0;
#if OPAL_WINDOWS
    /* UCRT's narrow strtof/strtod consume only decimal_point[0], even
     * when a user-defined separator contains multiple bytes. */
    const char radix[] = {localeconv()->decimal_point[0], 0};
#else
    const char *radix = nl_langinfo(RADIXCHAR);
#endif
    while (opal_float_digit(c, hex) || (!point && opal_float_point(&in, c, radix))) {
        if (c == *radix) point = 1;
        else {
            seen = 1;
            if (point) --scale;
            if (kept == OPAL_FLOAT_DIGITS) {
                ++scale;
                sticky |= c != '0';
            } else if (kept || c != '0') {
                *out++ = c;
                ++kept;
            }
        }
        c = opal_float_advance(&in);
    }
    if (!seen) {
        if (point) *out++ = *radix;
        else if (c) *out++ = c;
        *out = 0;
        return !in.stopped;
    }
    if (!kept) *out++ = '0';
    if (sticky) {
        *out++ = '1';
        --scale;
    }
    char invalid = 0;
    int64_t exponent = opal_float_exponent(&in, hex, &invalid);
    if (in.stopped) return 0;
    if (hex) scale = scale > INT64_MAX / 4 ? INT64_MAX :
                     scale < INT64_MIN / 4 ? INT64_MIN : scale * 4;
    if (scale > 0 && exponent > INT64_MAX - scale) exponent = INT64_MAX;
    else if (scale < 0 && exponent < INT64_MIN - scale) exponent = INT64_MIN;
    else exponent += scale;
    /* Even 1401 hex digits cannot offset a binary exponent of -10000. */
    int bounded = exponent > 10000 ? 10000 : exponent < -10000 ? -10000 : (int)exponent;
    out += snprintf(out, 16, "%c%d", hex ? 'p' : 'e', bounded);
    if (invalid) {
        *out++ = invalid;
        *out = 0;
    } else opal_float_end(&in, out);
    return !in.stopped;
}

#define OPAL_FLOAT_ADAPTER(name, type) \
void opal_std_##name##_chunked(type *out, const char *input, int32_t (*poll)(void)) { \
    char compact[OPAL_FLOAT_BUFFER]; \
    if (!poll || !input) *out = name(input); \
    else if (opal_float_compact(compact, input, poll)) *out = name(compact); \
    else *out = (type){0, NULL}; \
}
OPAL_FLOAT_ADAPTER(string_to_float32, ParseResultF32)
OPAL_FLOAT_ADAPTER(string_to_float64, ParseResultF64)
#undef OPAL_FLOAT_ADAPTER
#endif

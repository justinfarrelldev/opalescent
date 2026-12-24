/* Compare scheduled numeric packets against the ordinary runtime, including
 * every possible interrupted prefix. No error may be minted on interruption. */
#include <assert.h>
#include "../runtime/opal_parse.c"

static unsigned polls, stop_at, errors;
static char messages[2][64];
char *opal_error_new(const char *message) {
    assert(errors < 2);
    char *copy = messages[errors++];
    snprintf(copy, 64, "%s", message);
    return copy;
}

static int32_t poll_parse(void) { return ++polls == stop_at; }

#define CHECK(name, type) do { \
    errors = polls = stop_at = 0; \
    type expected = name(input), actual; \
    opal_std_##name##_chunked(&actual, input, poll_parse); \
    assert(actual.value == expected.value); \
    assert((!actual.error && !expected.error) || \
           (actual.error && expected.error && !strcmp(actual.error, expected.error))); \
    unsigned count = polls; \
    assert(count >= minimum); \
    for (stop_at = 1; stop_at <= count; ++stop_at) { \
        polls = errors = 0; \
        actual = (type){1, "not initialized"}; \
        opal_std_##name##_chunked(&actual, input, poll_parse); \
        assert(!actual.error && !actual.value && !errors && polls == stop_at); \
    } \
} while (0)

static void check(const char *input, unsigned minimum) {
    CHECK(string_to_int8, ParseResultI8);
    CHECK(string_to_int16, ParseResultI16);
    CHECK(string_to_int32, ParseResultI32);
    CHECK(string_to_int64, ParseResultI64);
    CHECK(string_to_uint8, ParseResultU8);
    CHECK(string_to_uint16, ParseResultU16);
    CHECK(string_to_uint32, ParseResultU32);
    CHECK(string_to_uint64, ParseResultU64);
}

int main(void) {
    const char *cases[] = {NULL, "", "\n\t ", "+", "- ", "-0", "-000000000000001", "1 2", "0X", "+ a", "42\n!", "-128", "127", "255", "256", "65536", "-2147483648", "4294967296", "-9223372036854775808", "9223372036854775808", "18446744073709551615", "18446744073709551616?", "1000000000000000000000"};
    for (size_t i = 0; i < sizeof(cases) / sizeof(*cases); ++i) check(cases[i], 0);
    char text[2048];
    memset(text, ' ', 512);
    text[512] = '+';
    memset(text + 513, '0', 512);
    memcpy(text + 1025, "42", 2);
    memset(text + 1027, '\t', 512);
    strcpy(text + 1539, "8");
    check(text, 48);
    text[1539] = 0;
    check(text, 48);
    return 0;
}

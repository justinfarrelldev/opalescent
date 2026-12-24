/* Compare scheduled numeric packets against the ordinary runtime, including
 * every possible interrupted prefix. No error may be minted on interruption. */
#include <assert.h>
#include <locale.h>
#include "../runtime/opal_portability.h"
#if OPAL_WINDOWS
/* Leave the CRT in its ordinary dot locale; give the scanner a second
 * radix byte. UCRT's narrow conversion sees only the first one. */
static int extra_radix_byte;
static struct lconv *scanner_locale(void) {
    if (!extra_radix_byte) return localeconv();
    static struct lconv numeric;
    numeric.decimal_point = ".:";
    return &numeric;
}
#define localeconv scanner_locale
#endif
#include "../runtime/opal_parse.c"
#if OPAL_WINDOWS
#undef localeconv
#endif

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
    assert(!memcmp(&actual.value, &expected.value, sizeof(actual.value))); \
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

static void check_float(const char *input, unsigned minimum) {
    CHECK(string_to_float32, ParseResultF32);
    CHECK(string_to_float64, ParseResultF64);
}

static void check(const char *input, unsigned minimum) {
    check_float(input, minimum);
    CHECK(string_to_int8, ParseResultI8);
    CHECK(string_to_int16, ParseResultI16);
    CHECK(string_to_int32, ParseResultI32);
    CHECK(string_to_int64, ParseResultI64);
    CHECK(string_to_uint8, ParseResultU8);
    CHECK(string_to_uint16, ParseResultU16);
    CHECK(string_to_uint32, ParseResultU32);
    CHECK(string_to_uint64, ParseResultU64);
}

int main(int argc, char **argv) {
#if OPAL_WINDOWS
    extra_radix_byte = 1;
    check_float("1.:25", 0);
    check_float("1.25", 0);
    check_float("0000000000000000000000000000001.25", 1);
    extra_radix_byte = 0;
    if (argc == 2 && !strcmp(argv[1], "windows-radix")) return 0;
#endif
    if (argc == 2) {
        assert(setlocale(LC_NUMERIC, argv[1]));
        const char *radix = localeconv()->decimal_point;
        char number[160];
        snprintf(number, sizeof(number), "%064d%s25", 1, radix);
        check_float(number, 2);
        snprintf(number, sizeof(number), "%031d%s25", 1, radix);
        check_float(number, 1);
        if (radix[1]) {
            number[32] = 0;
            check_float(number, 1);
        }
        snprintf(number, sizeof(number), "0x1%s8p+2", radix);
        check_float(number, 0);
        check_float("1.25", 0);
        check_float("1,25", 0);
        check_float(radix, 0);
        puts(argv[1]);
        return 0;
    }
    const char *cases[] = {NULL, "", "\n\t ", "+", "- ", "-0", "-000000000000001", "1 2", "0X", "+ a", "42\n!", "-128", "127", "255", "256", "65536", "-2147483648", "4294967296", "-9223372036854775808", "9223372036854775808", "18446744073709551615", "18446744073709551616?", "1000000000000000000000"};
    for (size_t i = 0; i < sizeof(cases) / sizeof(*cases); ++i) check(cases[i], 0);
    char text[2048];
    memset(text, '0', sizeof(text));
    text[0] = '-';
    text[sizeof(text) - 1] = 0;
    const char *input = text;
    unsigned minimum = 0;
    CHECK(string_to_uint8, ParseResultU8);
    assert(!polls);
    CHECK(string_to_uint16, ParseResultU16);
    assert(!polls);
    CHECK(string_to_uint32, ParseResultU32);
    assert(!polls);
    CHECK(string_to_uint64, ParseResultU64);
    assert(!polls);
    memset(text, ' ', 512);
    text[512] = '+';
    memset(text + 513, '0', 512);
    memcpy(text + 1025, "42", 2);
    memset(text + 1027, '\t', 512);
    strcpy(text + 1539, "8");
    check(text, 48);
    text[1539] = 0;
    check(text, 48);
    const char *floats[] = {"+.", "0x.", "-.2e", "-00.e+12", "  +infinity!", "-nan(0x42)",
                            "nan(unclosed", "nan(payload)", "0x1.8p+2", "0xAp", "1e+", "1e+2?", "123..",
                            "0x1p-1074", "4.9406564584124654e-324", "0x1.fffffep+127"};
    for (size_t i = 0; i < sizeof(floats) / sizeof(*floats); ++i) check_float(floats[i], 0);
    /* Exact halfway at 1.0, followed by a distant nonzero sticky digit. */
    const char *midpoint = "1.00000000000000011102230246251565404236316680908203125";
    strcpy(text, midpoint);
    memset(text + strlen(midpoint), '0', 1800);
    strcpy(text + strlen(midpoint) + 1800, "1");
    check_float(text, 56);
    text[strlen(midpoint) + 1800] = 0;
    check_float(text, 56);
    memset(text, '9', 1800);
    strcpy(text + 1800, "e-1800");
    check_float(text, 56);
    strcpy(text, "0x0.");
    memset(text + 4, '0', 1800);
    strcpy(text + 1804, "fp7200");
    check_float(text, 56);
    strcpy(text, "1e-");
    memset(text + 3, '0', 1800);
    strcpy(text + 1803, "20");
    check_float(text, 56);
    memset(text + 3, '9', 1800);
    check_float(text, 56);
    text[2] = '+';
    check_float(text, 56);
    text[0] = '0';
    check_float(text, 56);
    strcpy(text, "nan(");
    memset(text + 4, '0', 1800);
    strcpy(text + 1804, "17)");
    check_float(text, 56);
    return 0;
}

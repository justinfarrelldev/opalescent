/* Private storage may contain uninitialized bytes. An interrupted copy must
 * release the header without exposing or traversing its partial payload. */
#include <assert.h>
#include "../runtime/opal_bytes.c"

void opal_runtime_error(const char *message) { (void)message; abort(); }
static int polls, stop;
static int32_t checkpoint(void) { return ++polls == stop; }

int main(void) {
    uint8_t data[97];
    for (size_t i = 0; i < sizeof(data); ++i) data[i] = (uint8_t)(i * 31);
    OpalBytes input = {sizeof(data), data}, empty = {0, NULL};
    OpalBytes *expected = bytes_concatenate(&input, &input);
    OpalBytes *actual = opal_std_bytes_concatenate_chunked(&input, &input, checkpoint);
    assert(actual && actual->length == 194 && !memcmp(expected->data, actual->data, 194));
    int count = polls;
    assert(count >= 7);
    opal_rc_dec(actual);
    for (stop = 1; stop <= count; ++stop) {
        polls = 0;
        assert(!opal_std_bytes_concatenate_chunked(&input, &input, checkpoint));
        assert(polls == stop);
    }
    stop = polls = 0;
    BytesResult slice;
    opal_std_bytes_slice_chunked(&slice, expected, 65, 162, checkpoint);
    assert(!slice.error && slice.value && slice.value->length == 97);
    assert(!memcmp(slice.value->data, expected->data + 65, 97));
    opal_rc_dec(slice.value);
    count = polls;
    assert(count >= 4);
    for (stop = 1; stop <= count; ++stop) {
        polls = 0;
        slice = (BytesResult){&input, "uninitialized"};
        opal_std_bytes_slice_chunked(&slice, expected, 65, 162, checkpoint);
        assert(!slice.error && !slice.value && polls == stop);
    }
    polls = 0;
    stop = 1;
    int bounds[][2] = {{-1, 1}, {2, -1}, {2, 1}, {0, 98}};
    for (size_t i = 0; i < sizeof(bounds) / sizeof(*bounds); ++i) {
        BytesResult ordinary = bytes_slice(&input, bounds[i][0], bounds[i][1]);
        opal_std_bytes_slice_chunked(&slice, &input, bounds[i][0], bounds[i][1], checkpoint);
        assert(!slice.value && !strcmp(slice.error, ordinary.error) && !polls);
    }
    opal_std_bytes_slice_chunked(&slice, &empty, 0, 0, checkpoint);
    assert(!slice.error && slice.value && !slice.value->data && !polls);
    opal_rc_dec(slice.value);
    actual = opal_std_bytes_concatenate_chunked(&empty, &empty, checkpoint);
    assert(actual && !actual->length && !actual->data && !polls);
    opal_rc_dec(actual);
    opal_rc_dec(expected);
    return 0;
}

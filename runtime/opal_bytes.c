/*
 * opal_bytes.c - Runtime implementation of the `Bytes` stdlib surface.
 *
 * Mirrors the Rust-side immutable Bytes API at `src/stdlib/bytes.rs` so that
 * Opalescent programs calling `bytes_*` builtins observe identical behaviour
 * regardless of which backend invokes them.
 *
 * Representation
 * --------------
 * `Bytes` values passed across the FFI boundary are owned heap pointers to
 * `OpalBytes { size_t length; uint8_t* data; }`. `data` is always either a
 * non-null heap buffer of exactly `length` bytes, or NULL when `length == 0`.
 * Constructors always allocate the header; the language treats the header
 * pointer as opaque (`i8*`).
 *
 * Error model
 * -----------
 * Fallible helpers return `{ OpalBytes*, const char* }` where a non-null
 * second field carries a static error string and the first field is NULL.
 * This matches the `ParseResult*` convention used by `opal_parse.c` and
 * integrates transparently with `guard` / `propagate` in the front-end.
 */

#include "opal_portability.h"
#include "opal_rc.h"
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#if defined(OPAL_ENABLE_INTERNAL_TESTING)
#include "opal_test_alloc.h"
#endif

extern char* opal_std_string_alloc_private(uint64_t size);
extern void opal_string_release(char *value);

typedef struct OpalBytes {
  size_t length;
  uint8_t *data;
} OpalBytes;
#define OPAL_BYTES_TYPE_DEFINED 1

typedef struct {
  OpalBytes *value;
  const char *error;
} BytesResult;

void opal_runtime_error(const char *message);

/* ------------------------------------------------------------------------
 * Internal helpers
 * ------------------------------------------------------------------------ */

static OpalBytes *opal_bytes_try_storage(size_t length, int private_buffer) {
  OpalBytes *header = NULL;
  if (length <= SIZE_MAX - sizeof(OpalBytes)) {
    size_t size = sizeof(OpalBytes) + length;
    header = private_buffer ? opal_std_rc_alloc_bytes_buffer(size)
                            : opal_rc_alloc_tracked(size, NULL, OPAL_RC_DEBUG_COUNTER_BYTES);
  }
  if (header == NULL) return NULL;
  header->length = length;
  header->data = length ? (uint8_t *)(header + 1) : NULL;
  return header;
}

static OpalBytes *opal_bytes_storage(size_t length, int private_buffer) {
  OpalBytes *bytes = opal_bytes_try_storage(length, private_buffer);
  if (!bytes) opal_runtime_error("out of memory: failed to allocate Bytes header");
  return bytes;
}

static OpalBytes *opal_bytes_allocate(size_t length) {
  return opal_bytes_storage(length, 0);
}

/* The standalone filesystem C interface transfers a malloc-owned pair. */
OpalBytes *opal_adopt_file_bytes(OpalBytes *raw) {
  if (!raw) return NULL;
  OpalBytes *value = opal_bytes_allocate(raw->length);
  if (raw->length) memcpy(value->data, raw->data, raw->length);
  free(raw->data);
  free(raw);
  opal_rc_debug_note_free(OPAL_RC_DEBUG_COUNTER_BYTES);
  return value;
}

static int opal_bytes_hex_char_to_nibble(char c, uint8_t *out_nibble) {
  if (c >= '0' && c <= '9') {
    *out_nibble = (uint8_t)(c - '0');
    return 1;
  }
  if (c >= 'a' && c <= 'f') {
    *out_nibble = (uint8_t)(10 + (c - 'a'));
    return 1;
  }
  if (c >= 'A' && c <= 'F') {
    *out_nibble = (uint8_t)(10 + (c - 'A'));
    return 1;
  }
  return 0;
}

static char opal_bytes_nibble_to_hex_char(uint8_t nibble) {
  static const char *lut = "0123456789abcdef";
  return lut[nibble & 0x0F];
}

/* ------------------------------------------------------------------------
 * Constructors and accessors
 * ------------------------------------------------------------------------ */

OpalBytes *bytes_new(void) { return opal_bytes_allocate(0); }

typedef int32_t (*OpalBytePoll)(void);

/* Language strings already contain UTF-8. Do not send the trailing NUL.
 * Keep the allocation private until every byte has been initialized. */
void opal_std_bytes_encode_utf8_chunked(BytesResult *out, const char *text, OpalBytePoll poll) {
  enum { CHUNK = 32 };
  *out = (BytesResult){NULL, NULL};
  size_t length = 0;
  while (1) {
    if (poll && length % CHUNK == 0 && poll()) return;
    if (!text[length]) break;
    if (length == INT32_MAX) {
      out->error = "AllocationFailureError";
      return;
    }
    ++length;
  }
  OpalBytes *bytes = opal_bytes_try_storage(length, 1);
  if (!bytes) {
    out->error = "AllocationFailureError";
    return;
  }
  for (size_t i = 0; i < length;) {
    if (poll && poll()) {
      opal_rc_dec(bytes);
      return;
    }
    size_t n = length - i;
    if (poll && n > CHUNK) n = CHUNK;
    memcpy(bytes->data + i, text + i, n);
    i += n;
  }
  out->value = bytes;
}

BytesResult opal_std_bytes_encode_utf8(const char *text) {
  BytesResult result;
  opal_std_bytes_encode_utf8_chunked(&result, text, NULL);
  return result;
}

int64_t opal_std_bytes_count_chunked(const OpalBytes *bytes, uint8_t value, OpalBytePoll poll) {
  if (!bytes || bytes->length > INT64_MAX) {
    opal_runtime_error("bytes_count requires a valid buffer with int64 length");
  }
  int64_t count = 0;
  for (size_t i = 0; i < bytes->length; ++i) {
    if (poll && i % 32 == 0 && poll()) return 0;
    count += bytes->data[i] == value;
  }
  return count;
}

int64_t bytes_count(OpalBytes *bytes, uint8_t value) {
  return opal_std_bytes_count_chunked(bytes, value, NULL);
}

// Managed payloads fit in 56 bits. Never narrow through bytes_length here.
int64_t opal_std_bytes_find_index_or(const OpalBytes *buffer, uint8_t value, int64_t fallback) {
  if (!buffer->length) return fallback;
  const uint8_t *found = memchr(buffer->data, value, buffer->length);
  return found ? (int64_t)(found - buffer->data) : fallback;
}

int64_t opal_std_bytes_find_index_or_chunked(const OpalBytes *buffer, uint8_t value,
                                             int64_t fallback, OpalBytePoll poll) {
  if (!poll) return opal_std_bytes_find_index_or(buffer, value, fallback);
  for (size_t i = 0; i < buffer->length; ++i) {
    if (i % 32 == 0 && poll()) return fallback;
    if (buffer->data[i] == value) return (int64_t)i;
  }
  return fallback;
}

int64_t opal_std_bytes_find_last_index_or_chunked(const OpalBytes *buffer, uint8_t value,
                                                  int64_t fallback, OpalBytePoll poll) {
  for (size_t i = buffer->length; i > 0; --i) {
    if (poll && (buffer->length - i) % 32 == 0 && poll()) return fallback;
    if (buffer->data[i - 1] == value) return (int64_t)(i - 1);
  }
  return fallback;
}

int64_t opal_std_bytes_find_last_index_or(const OpalBytes *buffer, uint8_t value, int64_t fallback) {
  return opal_std_bytes_find_last_index_or_chunked(buffer, value, fallback, NULL);
}

_Bool opal_std_bytes_contains(const OpalBytes *buffer, uint8_t value) {
  return opal_std_bytes_find_index_or(buffer, value, -1) >= 0;
}

_Bool opal_std_bytes_contains_chunked(const OpalBytes *buffer, uint8_t value, OpalBytePoll poll) {
  return opal_std_bytes_find_index_or_chunked(buffer, value, -1, poll) >= 0;
}

static _Bool opal_bytes_match(const OpalBytes *buffer, const OpalBytes *part,
                              size_t offset, OpalBytePoll poll) {
  if (!part->length) return 1;
  const uint8_t *start = buffer->data + offset;
  for (size_t i = 0; i < part->length;) {
    if (poll && poll()) return 0;
    size_t length = part->length - i;
    if (poll && length > 32) length = 32;
    if (memcmp(start + i, part->data + i, length)) return 0;
    i += length;
  }
  return 1;
}

_Bool opal_std_bytes_starts_with_chunked(const OpalBytes *buffer, const OpalBytes *part, OpalBytePoll poll) {
  return part->length <= buffer->length && opal_bytes_match(buffer, part, 0, poll);
}

_Bool opal_std_bytes_ends_with_chunked(const OpalBytes *buffer, const OpalBytes *part, OpalBytePoll poll) {
  return part->length <= buffer->length && opal_bytes_match(buffer, part, buffer->length - part->length, poll);
}

_Bool opal_std_bytes_equals_chunked(const OpalBytes *left, const OpalBytes *right, OpalBytePoll poll) {
  return left->length == right->length && opal_bytes_match(left, right, 0, poll);
}

_Bool opal_std_bytes_starts_with(const OpalBytes *buffer, const OpalBytes *prefix) {
  return opal_std_bytes_starts_with_chunked(buffer, prefix, NULL);
}

_Bool opal_std_bytes_ends_with(const OpalBytes *buffer, const OpalBytes *suffix) {
  return opal_std_bytes_ends_with_chunked(buffer, suffix, NULL);
}

_Bool opal_std_bytes_equals(const OpalBytes *left, const OpalBytes *right) {
  return opal_std_bytes_equals_chunked(left, right, NULL);
}

typedef struct { uint8_t value; const char *error; } OpalByteResult;

OpalByteResult opal_std_bytes_at(const OpalBytes *buffer, int64_t index) {
  if (index < 0 || (uint64_t)index >= buffer->length)
    return (OpalByteResult){0, "IndexOutOfBoundsError"};
  return (OpalByteResult){buffer->data[index], NULL};
}

int32_t bytes_length(OpalBytes *bytes) {
  if (bytes == NULL) {
    opal_runtime_error("bytes_length called on NULL Bytes pointer");
    return 0;
  }
  if (bytes->length > (size_t)INT32_MAX) {
    opal_runtime_error("bytes_length overflow: buffer exceeds int32 range");
    return 0;
  }
  return (int32_t)bytes->length;
}

/* ------------------------------------------------------------------------
 * Combinators
 * ------------------------------------------------------------------------ */

/* Both inputs remain borrowed until the caller checks for a stop. The
 * destination is private, so a failed copy owns no nested references. */
static int opal_bytes_copy_span(OpalBytes *out, size_t target, const OpalBytes *source,
                                size_t start, size_t length, OpalBytePoll poll) {
  while (length) {
    if (poll && poll()) return 0;
    size_t step = poll && length > 32 ? 32 : length;
    if (source->data) memcpy(out->data + target, source->data + start, step);
    else memset(out->data + target, 0, step);
    length -= step;
    target += step;
    start += step;
  }
  return 1;
}

OpalBytes *opal_std_bytes_concatenate_chunked(OpalBytes *left, OpalBytes *right, OpalBytePoll poll) {
  if (left == NULL || right == NULL) {
    opal_runtime_error("bytes_concatenate called with NULL Bytes pointer");
    return NULL;
  }
  size_t total = left->length + right->length;
  if (total < left->length) {
    opal_runtime_error(
        "bytes_concatenate overflow: combined length exceeds size_t");
    return NULL;
  }
  OpalBytes *combined = opal_bytes_storage(total, poll != NULL);
  if (!combined) return NULL;
  if (!opal_bytes_copy_span(combined, 0, left, 0, left->length, poll) ||
      !opal_bytes_copy_span(combined, left->length, right, 0, right->length, poll)) {
    opal_rc_dec(combined);
    return NULL;
  }
  return combined;
}

OpalBytes *bytes_concatenate(OpalBytes *left, OpalBytes *right) {
  return opal_std_bytes_concatenate_chunked(left, right, NULL);
}

static BytesResult opal_bytes_slice_impl(OpalBytes *source, int32_t start, int32_t end,
                                         OpalBytePoll poll) {
  BytesResult result = {NULL, NULL};
  if (source == NULL) {
    result.error = "bytes_slice called with NULL Bytes pointer";
    return result;
  }
  if (start < 0 || end < 0) {
    result.error = "bytes_slice range must not contain negative bounds";
    return result;
  }
  if (start > end) {
    result.error = "bytes_slice range start must not exceed end";
    return result;
  }
  size_t start_unsigned = (size_t)start;
  size_t end_unsigned = (size_t)end;
  if (end_unsigned > source->length) {
    result.error = "bytes_slice range end exceeds buffer length";
    return result;
  }
  size_t span = end_unsigned - start_unsigned;
  OpalBytes *sub = opal_bytes_storage(span, poll != NULL);
  if (!sub) return result;
  if (!opal_bytes_copy_span(sub, 0, source, start_unsigned, span, poll)) {
    opal_rc_dec(sub);
    return result;
  }
  result.value = sub;
  return result;
}

BytesResult bytes_slice(OpalBytes *source, int32_t start, int32_t end) {
  return opal_bytes_slice_impl(source, start, end, NULL);
}

void opal_std_bytes_slice_chunked(BytesResult *out, OpalBytes *source, int32_t start,
                                  int32_t end, OpalBytePoll poll) {
  *out = opal_bytes_slice_impl(source, start, end, poll);
}

/* ------------------------------------------------------------------------
 * Hex encoding
 * ------------------------------------------------------------------------ */

char *opal_std_bytes_to_hex_chunked(OpalBytes *bytes, int32_t (*poll)(void)) {
  if (bytes == NULL) {
    opal_runtime_error("bytes_to_hex called with NULL Bytes pointer");
    return NULL;
  }
  /* Each byte becomes two hex chars; plus terminating NUL. */
  if (bytes->length > (SIZE_MAX - 1) / 2) {
    opal_runtime_error("bytes_to_hex overflow: encoded length exceeds size_t");
    return NULL;
  }
  size_t encoded_length = (bytes->length * 2) + 1;
  char *buffer = opal_std_string_alloc_private(encoded_length);
  if (buffer == NULL) {
    opal_runtime_error("out of memory: failed to allocate hex encoding buffer");
    return NULL;
  }
  for (size_t index = 0; index < bytes->length; ++index) {
    /* Charge both output digits; the buffer stays private until terminated. */
    if (poll && index % 16 == 0 && poll()) {
      opal_string_release(buffer);
      return NULL;
    }
    uint8_t byte = bytes->data[index];
    buffer[(index * 2) + 0] =
        opal_bytes_nibble_to_hex_char((uint8_t)(byte >> 4));
    buffer[(index * 2) + 1] =
        opal_bytes_nibble_to_hex_char((uint8_t)(byte & 0x0F));
  }
  buffer[bytes->length * 2] = '\0';
  return buffer;
}

char *bytes_to_hex(OpalBytes *bytes) {
  return opal_std_bytes_to_hex_chunked(bytes, NULL);
}

static BytesResult opal_decode_hex(const char *hex, int32_t (*poll)(void)) {
  BytesResult result = {NULL, NULL};
  if (hex == NULL) {
    result.error = "bytes_from_hex called with NULL string pointer";
    return result;
  }
  /* Determine parity before inspecting digits, including malformed input.
   * The string may be a literal with no managed length header. */
  size_t hex_length = 0;
  if (!poll) {
    hex_length = strlen(hex);
  } else {
    while (hex[hex_length]) {
      if (hex_length % 32 == 0 && poll()) return result;
      ++hex_length;
    }
  }
  if ((hex_length & 1U) != 0) {
    result.error = "bytes_from_hex requires an even-length hexadecimal input";
    return result;
  }
  size_t decoded_length = hex_length / 2;
  /* Until the last pair is written only this function owns the buffer.
   * Its flat destructor does not inspect an uninitialized tail. */
  OpalBytes *decoded = opal_bytes_storage(decoded_length, 1);
  if (decoded == NULL) {
    return result;
  }
  for (size_t pair_index = 0; pair_index < decoded_length; ++pair_index) {
    if (poll && pair_index % 16 == 0 && poll()) {
      opal_rc_dec(decoded);
      return result;
    }
    uint8_t high_nibble = 0;
    uint8_t low_nibble = 0;
    if (!opal_bytes_hex_char_to_nibble(hex[pair_index * 2], &high_nibble)) {
      opal_rc_dec(decoded);
      result.error =
          "bytes_from_hex encountered an invalid hexadecimal character";
      return result;
    }
    if (!opal_bytes_hex_char_to_nibble(hex[(pair_index * 2) + 1],
                                       &low_nibble)) {
      opal_rc_dec(decoded);
      result.error =
          "bytes_from_hex encountered an invalid hexadecimal character";
      return result;
    }
    decoded->data[pair_index] = (uint8_t)((high_nibble << 4) | low_nibble);
  }
  result.value = decoded;
  return result;
}

BytesResult bytes_from_hex(const char *hex) {
  return opal_decode_hex(hex, NULL);
}

void opal_std_bytes_from_hex_chunked(BytesResult *out, const char *hex,
                                     int32_t (*poll)(void)) {
  *out = opal_decode_hex(hex, poll);
}

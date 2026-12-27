/* Use curl for HTTP framing, but require a complete gzip member ourselves:
 * a clean HTTP EOF does not establish that curl's decoder saw a gzip footer. */
#ifndef OPAL_HTTP_GZIP_H
#define OPAL_HTTP_GZIP_H
#ifdef OPAL_HAS_CURL

#if defined(__has_include)
# if __has_include(<zlib.h>)
#  include <zlib.h>
#  define OPAL_HTTP_HAS_ZLIB 1
# endif
#endif

typedef struct {
    int available;
#ifdef OPAL_HTTP_HAS_ZLIB
    void *library;
    int (*init)(z_streamp, int, const char *, int);
    int (*inflate)(z_streamp, int);
    int (*reset)(z_streamp);
    int (*end)(z_streamp);
#endif
} OpalHttpZlib;

typedef struct {
    const OpalHttpZlib *api;
    size_t received;
    int started, ended;
#ifdef OPAL_HTTP_HAS_ZLIB
    z_stream stream;
#endif
} OpalHttpGzip;

static void opal_http_zlib_close(OpalHttpZlib *api) {
#ifdef OPAL_HTTP_HAS_ZLIB
    if (!api->library) return;
#if OPAL_WINDOWS
    FreeLibrary((HMODULE)api->library);
#else
    dlclose(api->library);
#endif
    api->library = NULL;
#else
    (void)api;
#endif
}

static void opal_http_zlib_open(OpalHttpZlib *api) {
#ifdef OPAL_HTTP_HAS_ZLIB
#if OPAL_WINDOWS
    HMODULE library = LoadLibraryExW(L"zlib1.dll", NULL, LOAD_LIBRARY_SEARCH_DEFAULT_DIRS);
#define OPAL_ZLIB_SYMBOL(name) GetProcAddress(library, name)
#else
#if defined(__APPLE__)
    void *library = dlopen("/usr/lib/libz.1.dylib", RTLD_NOW | RTLD_LOCAL);
#else
    void *library = dlopen("libz.so.1", RTLD_NOW | RTLD_LOCAL);
#endif
#define OPAL_ZLIB_SYMBOL(name) dlsym(library, name)
#endif
    if (!library) return;
    api->library = library;
    api->init = (void *)OPAL_ZLIB_SYMBOL("inflateInit2_");
    api->inflate = (void *)OPAL_ZLIB_SYMBOL("inflate");
    api->reset = (void *)OPAL_ZLIB_SYMBOL("inflateReset");
    api->end = (void *)OPAL_ZLIB_SYMBOL("inflateEnd");
#undef OPAL_ZLIB_SYMBOL
    api->available = api->init && api->inflate && api->reset && api->end;
    if (!api->available) opal_http_zlib_close(api);
#else
    (void)api;
#endif
}

static void opal_http_gzip_drop(OpalHttpGzip *gzip) {
#ifdef OPAL_HTTP_HAS_ZLIB
    if (gzip->started) gzip->api->end(&gzip->stream);
    gzip->started = 0;
#else
    (void)gzip;
#endif
}

typedef size_t (*OpalHttpBodySink)(char *, size_t, size_t, void *);

static size_t opal_http_gzip_push(OpalHttpGzip *gzip, OpalHttpPacket *packet, char *bytes,
                                  size_t length, OpalHttpBodySink emit) {
#ifdef OPAL_HTTP_HAS_ZLIB
    if (length > OPAL_HTTP_GZIP_LIMIT - gzip->received) {
        packet->error = "HttpResponseSizeError";
        return 0;
    }
    gzip->received += length;
    if (!gzip->api->available) goto malformed;
    const OpalHttpZlib *api = gzip->api;
    z_stream *stream = &gzip->stream;
    int code;
    if (!gzip->started) {
        code = api->init(stream, MAX_WBITS + 16, ZLIB_VERSION, sizeof(*stream));
        if (code != Z_OK) goto decode_error;
        gzip->started = 1;
    }
    stream->next_in = (Bytef *)bytes;
    stream->avail_in = (uInt)length;
    unsigned char output[16384];
    for (;;) {
        if (gzip->ended) {
            if (!stream->avail_in) return length;
            /* A gzip representation may concatenate members. The byte
             * budgets never reset, even though the inflater does. */
            Bytef *next = stream->next_in;
            uInt left = stream->avail_in;
            code = api->reset(stream);
            if (code != Z_OK) goto decode_error;
            stream->next_in = next;
            stream->avail_in = left;
            gzip->ended = 0;
        }
        uInt pending = stream->avail_in;
        stream->next_out = output;
        stream->avail_out = sizeof(output);
        code = api->inflate(stream, Z_NO_FLUSH);
        if (code != Z_OK && code != Z_STREAM_END && code != Z_BUF_ERROR) goto decode_error;
        size_t decoded = sizeof(output) - stream->avail_out;
        if (decoded && emit((char *)output, 1, decoded, packet) != decoded) return 0;
        if (code == Z_STREAM_END) gzip->ended = 1;
        else if (!stream->avail_in && stream->avail_out) return length;
        else if (stream->avail_in == pending && !decoded) goto malformed;
    }
malformed:
    code = Z_DATA_ERROR;
decode_error:
    packet->error = code == Z_MEM_ERROR ? "AllocationFailureError" : "HttpProtocolError";
#else
    (void)gzip; (void)bytes; (void)length; (void)emit;
    packet->error = "HttpProtocolError";
#endif
    return 0;
}
#endif
#endif

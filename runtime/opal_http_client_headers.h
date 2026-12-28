/* Only final response metadata crosses to the caller. Charge every header
 * block, including interim responses, redirects and trailers, to one limit. */
#ifndef OPAL_HTTP_CLIENT_HEADERS_H
#define OPAL_HTTP_CLIENT_HEADERS_H

static int opal_http_ascii_equal(const char *bytes, size_t length, const char *expected) {
    if (length != strlen(expected)) return 0;
    for (size_t i = 0; i < length; ++i) {
        unsigned char actual = (unsigned char)bytes[i], wanted = (unsigned char)expected[i];
        if (actual >= 'A' && actual <= 'Z') actual += 'a' - 'A';
        if (wanted >= 'A' && wanted <= 'Z') wanted += 'a' - 'A';
        if (actual != wanted) return 0;
    }
    return 1;
}

static size_t opal_http_uri_scheme(const char *uri) {
    size_t prefix = 0;
    if (strlen(uri) >= 7 && opal_http_ascii_equal(uri, 7, "http://")) prefix = 7;
    else if (strlen(uri) >= 8 && opal_http_ascii_equal(uri, 8, "https://")) prefix = 8;
    if (!prefix || !uri[prefix] || strchr("/?#", uri[prefix])) return 0;
    for (const unsigned char *p = (const unsigned char *)uri; *p; ++p)
        if (*p <= 32 || *p == 127 || *p == '\\') return 0;
    return prefix;
}

#ifdef OPAL_HAS_CURL
enum { OPAL_HTTP_IDENTITY = 1, OPAL_HTTP_GZIP };

static int opal_http_redirect_status(OpalHttpPacket *packet) {
    if (packet->method != OPAL_HTTP_GET && packet->method != OPAL_HTTP_HEAD) return 0;
    switch (packet->status) {
        case 301: case 302: case 303: case 307: case 308: return 1;
        default: return 0;
    }
}

static int opal_http_status_line(const char *bytes, size_t length) {
    const char *space = memchr(bytes, ' ', length);
    if (!space || length < 5 || memcmp(bytes, "HTTP/", 5) ||
        length - (size_t)(space - bytes) < 5 || space[1] < '1' || space[1] > '5' ||
        space[2] < '0' || space[2] > '9' || space[3] < '0' || space[3] > '9' ||
        (space[4] != ' ' && space[4] != '\r' && space[4] != '\n')) return 0;
    return (space[1] - '0') * 100 + (space[2] - '0') * 10 + space[3] - '0';
}

static const char *opal_http_header_policy(OpalHttpPacket *packet, const char *bytes, size_t length) {
    const char *colon = memchr(bytes, ':', length);
    if (!colon) return NULL;
    const char *value = colon + 1, *end = bytes + length;
    while (value < end && (*value == ' ' || *value == '\t')) ++value;
    while (end > value && (end[-1] == '\r' || end[-1] == '\n' || end[-1] == ' ' || end[-1] == '\t')) --end;
    size_t name_length = (size_t)(colon - bytes), value_length = (size_t)(end - value);
    if (packet->status < 200) return NULL;
    if (opal_http_redirect_status(packet) && opal_http_ascii_equal(bytes, name_length, "location")) {
        if (packet->location_offset || !value_length || value_length > OPAL_HTTP_URI)
            return "HttpRedirectError";
        packet->location_offset = packet->header_length + (size_t)(value - bytes);
        packet->location_length = value_length;
    }
    if (packet->method == OPAL_HTTP_HEAD || packet->status == 204 || packet->status == 304) return NULL;
    /* Admit a single decoder and only ordinary chunk framing. A coding
     * chain may retain intermediate expansions outside our body window. */
    if (opal_http_ascii_equal(bytes, name_length, "content-encoding")) {
        if (packet->content_encoding) return "HttpProtocolError";
        if (opal_http_ascii_equal(value, value_length, "gzip")) packet->content_encoding = OPAL_HTTP_GZIP;
        else if (opal_http_ascii_equal(value, value_length, "identity")) packet->content_encoding = OPAL_HTTP_IDENTITY;
        else return "HttpProtocolError";
    } else if (opal_http_ascii_equal(bytes, name_length, "transfer-encoding")) {
        if (packet->chunked || !opal_http_ascii_equal(value, value_length, "chunked")) return "HttpProtocolError";
        packet->chunked = 1;
    }
    return NULL;
}

static size_t opal_http_header(char *bytes, size_t size, size_t count, void *data) {
    OpalHttpPacket *packet = data;
    if (!size || count > (OPAL_HTTP_HEADERS - packet->header_bytes) / size) {
        packet->error = "HttpResponseSizeError";
        return 0;
    }
    size_t length = size * count;
    if (!length) return 0;
    packet->header_bytes += length;
    /* Curl delivers obsolete continuations as separate lines. Never use
     * the first line alone as a complete policy header. */
    if (*bytes == ' ' || *bytes == '\t') {
        packet->error = "HttpProtocolError";
        return 0;
    }
    if (packet->headers_complete) return length;
    if (!packet->header_length) {
        packet->status = opal_http_status_line(bytes, length);
        if (!packet->status || packet->status == 101) packet->error = "HttpProtocolError";
    } else packet->error = opal_http_header_policy(packet, bytes, length);
    if (packet->error) return 0;
    if (!opal_http_append(packet, &packet->headers, &packet->header_length, &packet->header_capacity,
                          OPAL_HTTP_HEADERS, bytes, length)) return 0;
    if (!(length == 2 && !memcmp(bytes, "\r\n", 2)) && !(length == 1 && *bytes == '\n')) return length;
    if (packet->status < 200) {
        packet->header_length = 0;
        return length;
    }
    packet->headers_complete = 1;
    /* Stop before exposing intermediate headers or reading a potentially
     * unbounded redirect body. The worker retires this connection. */
    if (packet->location_offset) return 0;
    return !packet->stream || opal_download_publish_headers(packet) ? length : 0;
}

typedef struct {
    char *host, *port, *zone;
} OpalHttpAuthority;

static CURLUcode opal_http_authority(OpalCurl *api, CURLU *url, OpalHttpAuthority *authority) {
    CURLUcode code = api->url_get(url, CURLUPART_HOST, &authority->host, 0);
    if (!code) code = api->url_get(url, CURLUPART_PORT, &authority->port, CURLU_DEFAULT_PORT);
    if (code) return code;
    code = api->url_get(url, CURLUPART_ZONEID, &authority->zone, 0);
    return code == CURLUE_NO_ZONEID ? CURLUE_OK : code;
}

static void opal_http_release_authority(OpalCurl *api, const OpalHttpAuthority *authority) {
    api->deallocate(authority->host);
    api->deallocate(authority->port);
    api->deallocate(authority->zone);
}

/* An IPv6 zone selects a local interface even though it is not sent on the wire. */
static int opal_http_same_authority(const OpalHttpAuthority *base, const OpalHttpAuthority *next) {
    return opal_http_ascii_equal(base->host, strlen(base->host), next->host) &&
           !strcmp(base->port, next->port) &&
           (base->zone && next->zone ? !strcmp(base->zone, next->zone) : base->zone == next->zone);
}

static const char *opal_http_redirect_target(OpalCurl *api, OpalHttpPacket *packet,
                                             const char *base, char target[OPAL_HTTP_URI + 1]) {
    size_t length = packet->location_length;
    const unsigned char *location = packet->headers + packet->location_offset;
    for (size_t i = 0; i < length; ++i)
        if (location[i] <= 32 || location[i] == 127 || location[i] == '\\') return "HttpRedirectError";
    char reference[OPAL_HTTP_URI + 1];
    memcpy(reference, location, length);
    reference[length] = 0;
    CURLU *url = api->url();
    if (!url) return "AllocationFailureError";
    OpalHttpAuthority origin = {0}, destination = {0};
    CURLUcode code = api->url_set(url, CURLUPART_URL, base, CURLU_DISALLOW_USER);
    if (!code) code = opal_http_authority(api, url, &origin);
    if (!code) code = api->url_set(url, CURLUPART_URL, reference, CURLU_DISALLOW_USER);
    char *resolved = NULL;
    if (!code) code = api->url_get(url, CURLUPART_URL, &resolved, 0);
    const char *error = "HttpRedirectError";
    if (!code && strlen(resolved) <= OPAL_HTTP_URI) {
        size_t scheme = opal_http_uri_scheme(resolved);
        if (scheme && scheme == opal_http_uri_scheme(base)) {
            code = opal_http_authority(api, url, &destination);
            if (!code && opal_http_same_authority(&origin, &destination)) {
                strcpy(target, resolved);
                error = NULL;
            }
        }
    }
    if (code == CURLUE_OUT_OF_MEMORY) error = "AllocationFailureError";
    opal_http_release_authority(api, &destination);
    opal_http_release_authority(api, &origin);
    api->deallocate(resolved);
    api->url_cleanup(url);
    return error;
}
#endif
#endif

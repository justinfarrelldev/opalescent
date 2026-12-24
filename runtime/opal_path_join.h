/* Scheduler-only lexical join. No filesystem access, component allocations,
 * zero-filled input-sized buffers or repeated copying of a growing prefix. */
#ifndef OPAL_PATH_JOIN_H
#define OPAL_PATH_JOIN_H

/* Size and fill with the same pass. The last absolute component replaces
 * everything before it. Charge even empty components against the budget. */
static int opal_path_join_pass(OpalPathScan *scan, const char *base, const char **parts,
                               int64_t count, char *out, size_t *length) {
    size_t used = 0;
    char last = 0;
    for (int64_t i = -1; i < count; ++i) {
        if (!opal_path_step(scan)) return 0;
        const char *part = i < 0 ? base : parts[i];
        if (!part || !*part) continue;
        if (used && !opal_is_path_separator(last)) {
            if (used >= SIZE_MAX - 1) opal_fs_fatal_path_oom();
            if (out) out[used] = opal_path_separator();
            ++used;
        }
        for (; *part; ++part) {
            if (!opal_path_step(scan)) return 0;
            if (used >= SIZE_MAX - 1) opal_fs_fatal_path_oom();
            last = *part;
            if (out) out[used] = last;
            ++used;
        }
    }
    if (out) out[used] = '\0';
    *length = used;
    return 1;
}

/* Root and segment compaction always write at or behind the read cursor.
 * Store only rewind offsets for removable segments. Leading relative '..'
 * survives further parent steps; crossing an absolute root yields empty. */
static int opal_path_compact(OpalPathScan *scan, char *path, size_t length, size_t *rewind) {
    opal_path_root_info_t root = opal_scan_path_root(path, scan);
    if (scan->stopped) return 0;
    const char sep = opal_path_separator();
    const char style = root.kind == OPAL_PATH_ROOT_DRIVE ? path[2] : path[0];
    size_t used = 0, depth = 0;
    if (root.kind == OPAL_PATH_ROOT_POSIX) path[used++] = sep;
    if (root.kind == OPAL_PATH_ROOT_DRIVE) used = 2;
    if (root.kind == OPAL_PATH_ROOT_UNC) {
        path[0] = path[1] = sep;
        used = 2 + root.server_len;
        path[used++] = sep;
        for (size_t j = 0; j < root.share_len; ++j) {
            if (!opal_path_step(scan)) return 0;
            path[used++] = path[root.share_start + j];
        }
    }
    size_t prefix = used;
    int trailing = length > root.parse_start && opal_is_path_separator(path[length - 1]);
    for (size_t i = root.parse_start; i < length;) {
        if (!opal_path_step(scan)) return 0;
        if (opal_is_path_separator(path[i])) { ++i; continue; }
        size_t start = i;
        while (i < length && !opal_is_path_separator(path[i])) {
            if (!opal_path_step(scan)) return 0;
            ++i;
        }
        if (i - start == 1 && path[start] == '.') continue;
        if (i - start == 2 && path[start] == '.' && path[start + 1] == '.') {
            if (depth) { used = rewind[--depth]; continue; }
            if (root.kind != OPAL_PATH_ROOT_NONE) { path[0] = '\0'; return 1; }
        } else rewind[depth++] = used;
        if (used && !(used == 1 && root.kind == OPAL_PATH_ROOT_POSIX)) path[used++] = sep;
        while (start < i) {
            if (!opal_path_step(scan)) return 0;
            path[used++] = path[start++];
        }
    }
    if (used == prefix) {
        /* Root-only results preserve the caller's separator convention. */
        if (root.kind == OPAL_PATH_ROOT_DRIVE) path[used++] = style;
        if (root.kind == OPAL_PATH_ROOT_POSIX) path[0] = style;
        if (root.kind == OPAL_PATH_ROOT_UNC) path[0] = path[1] = path[2 + root.server_len] = style;
    } else if (trailing) path[used++] = sep;
    path[used] = '\0';
    return 1;
}

char *opal_std_join_path_components_chunked(const char *base, const char **parts,
                                             int64_t count, int32_t (*poll)(void)) {
    OpalPathScan scan = { .poll = poll };
    int raw = count > 0 && !parts;
    if (!parts || count < 0) count = 0;
    for (int64_t i = count; i > 0; --i) {
        if (!opal_path_step(&scan)) return NULL;
        const char *part = parts[i - 1];
        if (part && (opal_is_path_separator(part[0]) ||
            (opal_is_ascii_alpha(part[0]) && part[1] == ':' && opal_is_path_separator(part[2])))) {
            base = part;
            parts += i;
            count -= i;
            break;
        }
    }
    size_t length;
    if (!opal_path_join_pass(&scan, base, parts, count, NULL, &length)) return NULL;
    /* Direct and indirect calls share one managed result. Never run a
     * second unbounded strlen/copy to adopt the path after the final poll. */
    char *path = opal_std_string_alloc_private(length + 1);
    if (!path) opal_fs_fatal_path_oom();
    int complete = opal_path_join_pass(&scan, base, parts, count, path, &length);
    if (complete && !raw && length) {
        size_t slots = length / 2 + 1;
        if (slots > SIZE_MAX / sizeof(size_t)) opal_fs_fatal_path_oom();
        size_t *rewind = malloc(slots * sizeof(*rewind));
        if (!rewind) opal_fs_fatal_path_oom();
        complete = opal_path_compact(&scan, path, length, rewind);
        free(rewind);
    }
    if (!complete) { opal_string_release(path); return NULL; }
    return path;
}
#endif

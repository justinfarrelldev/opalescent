/* Compare the bounded path builder against the synchronous lexical oracle. */
#include <assert.h>
#include "../runtime/opal_fs.c"

static int ticks, stop;
static int32_t poll_path(void) { return ++ticks == stop; }
static void check(const char *base, const char **parts, int count) {
    char *expected = join_path_components(base, parts, count);
    ticks = stop = 0;
    char *path = opal_std_join_path_components_chunked(base, parts, count, poll_path);
    assert(path && !strcmp(path, expected));
    int total = ticks;
    if (count >= 512) assert(total >= count / 32);
    opal_string_release(path);
    free(expected);
    for (stop = 1; stop <= total; ++stop) {
        ticks = 0;
        assert(!opal_std_join_path_components_chunked(base, parts, count, poll_path));
        assert(ticks == stop);
    }
}
/* Cross segment boundaries, mixed slashes, dot prefixes and drive roots. */
static void mixed(void) {
    uint32_t state = 27;
    const char alphabet[] = "a.b.:/\\\\/";
    char buffer[4][65];
    const char *parts[] = { buffer[1], buffer[2], buffer[3] };
    for (int sample = 0; sample < 2048; ++sample) {
        for (int i = 0; i < 4; ++i) {
            size_t n = state % sizeof(buffer[i]);
            for (size_t j = 0; j < n; ++j) {
                state = state * 1664525u + 1013904223u;
                buffer[i][j] = alphabet[state % (sizeof(alphabet) - 1)];
            }
            buffer[i][n] = 0;
            state = state * 1664525u + 1013904223u;
        }
        check(buffer[0], parts, 3);
    }
}
int main(void) {
    mixed();
    const char *roots[] = {"", ".", "..", "/", "\\", "a/", "a:/", "b:\\", "//server/share", "//server/", "//server///share/", "///bad//root", "foo/./..", "./a/../b/", "../../", "a:", NULL};
    for (size_t i = 0; i < sizeof(roots) / sizeof(*roots); ++i) {
        check(roots[i], NULL, 0);
        check(roots[i], NULL, 1);
        for (size_t j = 0; j < sizeof(roots) / sizeof(*roots); ++j) {
            const char *parts[] = { roots[j], NULL, ".", "foo", "../", "../", "bar/" };
            for (int n = 1; n <= 7; ++n) check(roots[i], parts, n);
        }
    }
    char long_root[513];
    memset(long_root, 's', sizeof(long_root));
    long_root[0] = long_root[1] = long_root[215] = '/';
    long_root[512] = '\0';
    const char *many[512];
    for (int i = 0; i < 512; ++i) many[i] = i % 3 ? "leaf" : "..";
    check(long_root, many, 512);
    for (int i = 0; i < 512; ++i) many[i] = "";
    check(long_root, many, 512);
    memset(long_root, '/', 512);
    check(long_root, many, 512);
    memset(long_root, 'x', 512);
    check(long_root, many, 512);
    return 0;
}

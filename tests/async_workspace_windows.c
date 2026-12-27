/* Run in a disposable Windows working directory. The coordinator hands
 * workers a canonical path with verbatim semantics, including under Wine. */
#include <windows.h>
#include <assert.h>
static int reject_opened;
static DWORD checked_type(HANDLE handle) {
    if (reject_opened) {
        LARGE_INTEGER size;
        assert(GetFileSizeEx(handle, &size) && size.QuadPart == 5);
        return FILE_TYPE_PIPE;
    }
    return GetFileType(handle);
}
#define GetFileType checked_type
#include "opal_testing_workspace.c"
#undef GetFileType

/* Validate the handle, not an earlier path observation. Rejecting a
 * substituted non-disk object must precede any truncate. An already open
 * reader continues reading the old file after path replacement. */
static void check_scoped(const char *name) {
    reject_opened = 1;
    assert(!opal_fopen_regular(name, 1));
    assert(!opal_fopen_regular(name, 0));
    reject_opened = 0;
    FILE *reader = opal_fopen_regular(name, 0);
    FILE *writer = opal_fopen_regular("candidate", 1);
    assert(reader && writer && fputs("new", writer) >= 0 && !fclose(writer));
    /* MoveFileExW need not support replacing an open destination. Move
     * it aside first and then put the replacement at the old path. */
    assert(!opal_replace_path(name, "previous"));
    assert(!opal_replace_path("candidate", name));
    char original[8] = {0};
    assert(fgets(original, sizeof(original), reader) && !strcmp(original, "saved") && !fclose(reader));
    assert(!opal_unlink("previous"));
    struct opal_stat_result info;
    assert(!opal_stat(name, &info) && info.is_regular);
    assert(!opal_unlink(name) && !_mkdir("snapshot.odb"));
    assert(!opal_fopen_regular(name, 0) && !opal_fopen_regular(name, 1));
    assert(!_rmdir("snapshot.odb"));
    writer = opal_fopen_regular(name, 1);
    assert(writer && fputs("saved", writer) >= 0 && !fclose(writer));
    writer = opal_fopen_regular(name, 1);
    assert(writer && fputs("x", writer) >= 0 && !fclose(writer));
    assert(!opal_stat(name, &info) && info.size == 1);
    writer = opal_fopen_regular(name, 1);
    assert(writer && fputs("saved", writer) >= 0 && !fclose(writer));
}

char *opal_string_alloc(uint64_t bytes) { return malloc((size_t)bytes); }
OpalTestingWorkspaceResult delete_directory_recursive_sync(const char *path) {
    (void)path;
    abort(); /* The harness owns this workspace. */
}

int main(void) {
    char directory[MAX_PATH + 5] = "\\\\?\\";
    DWORD size = GetCurrentDirectoryA(MAX_PATH, directory + 4);
    if (!size || size >= MAX_PATH || directory[5] != ':') return 1;
    if (_putenv_s("OPAL_TEST_ATTEMPT_DIRECTORY", directory)) return 2;
    OpalTestingWorkspaceResult path = attempt_file("snapshot.odb");
    if (path.error || !path.value) return 3;
    const char *name = path.value;
    if (strncmp(name, directory, size + 4) || strcmp(name + size + 4, "\\snapshot.odb")) return 4;
    FILE *file = opal_fopen(name, "wbx");
    if (!file || fputs("saved", file) < 0 || fclose(file)) return 5;
    file = opal_fopen(name, "rb");
    char text[8] = {0};
    if (!file || !fgets(text, sizeof(text), file) || fclose(file) || strcmp(text, "saved")) return 6;
    check_scoped(name);
    free(path.value);
    puts("Windows attempt_file: verbatim snapshot round trip passed");
    return 0;
}

/* Run in a disposable Windows working directory. The coordinator hands
 * workers a canonical path with verbatim semantics, including under Wine. */
#include "opal_testing_workspace.c"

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
    free(path.value);
    puts("Windows attempt_file: verbatim snapshot round trip passed");
    return 0;
}

/* MinGW loader probe; runs under Wine or on Windows. No compiler or runtime
 * linked into this host. Run from the original build directory. */
#include <windows.h>

typedef int (*Poll)(const void *);
typedef void (*Action)(void *);
typedef void (*Serialize)(Action, void *);
typedef int (*Entry)(int, char **, Poll, const void *, Serialize);

/* This fixture owns one invocation at a time. */
static void serialized(Action action, void *data) { action(data); }

static int absolute_path(const wchar_t *relative, wchar_t path[MAX_PATH]) {
    DWORD length = GetFullPathNameW(relative, MAX_PATH, path, NULL);
    return length > 0 && length < MAX_PATH;
}

int main(void) {
    wchar_t original_path[MAX_PATH], replacement_path[MAX_PATH], fallible_path[MAX_PATH];
    if (!absolute_path(L".\\program.dll", original_path) ||
        !absolute_path(L"..\\replacement\\program.dll", replacement_path) ||
        !absolute_path(L"..\\fallible\\program.dll", fallible_path)) return 1;
    HMODULE image = LoadLibraryW(original_path);
    if (!image) return 2;
    Entry run = (Entry)GetProcAddress(image, "opal_std_reload_main_v3");
    if (!run || GetProcAddress(image, "lookup")) return 3;
    char name[] = "opal";
    char *args[] = {name, NULL};
    if (run(1, args, NULL, NULL, serialized)) return 4;

    HMODULE next = LoadLibraryW(replacement_path);
    if (!next || next == image) return 5;
    Entry replacement = (Entry)GetProcAddress(next, "opal_std_reload_main_v3");
    if (!replacement || GetProcAddress(next, "lookup")) return 6;
    /* A provider name is reused across admitted DLLs. Both versions must
     * still work before the old handle is retired. Check paths, not basenames. */
    if (run(1, args, NULL, NULL, serialized) || replacement(1, args, NULL, NULL, serialized)) return 7;
    if (!FreeLibrary(image) || GetModuleHandleW(original_path) ||
        GetModuleHandleW(replacement_path) != next) return 8;
    if (replacement(1, args, NULL, NULL, serialized)) return 9;
    if (!FreeLibrary(next) || GetModuleHandleW(replacement_path)) return 10;

    HMODULE fallible = LoadLibraryW(fallible_path);
    if (!fallible) return 11;
    Entry parse = (Entry)GetProcAddress(fallible, "opal_std_reload_main_v3");
    if (!parse || parse(1, args, NULL, NULL, serialized) || parse(1, args, NULL, NULL, serialized)) return 12;
    if (!FreeLibrary(fallible) || GetModuleHandleW(fallible_path)) return 13;
    return 0;
}

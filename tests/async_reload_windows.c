/* MinGW/Wine cross-host probe. No compiler or runtime linked into this host. */
#include <windows.h>

typedef int (*Poll)(const void *);
typedef int (*Entry)(int, char **, Poll, const void *);

int main(void) {
    HMODULE image = LoadLibraryW(L".\\program.dll");
    if (!image) return 2;
    Entry run = (Entry)GetProcAddress(image, "opal_std_reload_main_v2");
    if (!run || GetProcAddress(image, "lookup")) return 3;
    char name[] = "opal";
    char *args[] = {name, NULL};
    if (run(1, args, NULL, NULL) || run(1, args, NULL, NULL)) return 4;
    HMODULE next = LoadLibraryW(L"..\\replacement\\program.dll");
    if (!next || next == image) return 5;
    Entry replacement = (Entry)GetProcAddress(next, "opal_std_reload_main_v2");
    if (!replacement || !FreeLibrary(image)) return 6;
    if (replacement(1, args, NULL, NULL) || replacement(1, args, NULL, NULL)) return 7;
    if (!FreeLibrary(next) || GetModuleHandleW(L"program.dll")) return 8;
    HMODULE fallible = LoadLibraryW(L"..\\fallible\\program.dll");
    if (!fallible) return 9;
    Entry parse = (Entry)GetProcAddress(fallible, "opal_std_reload_main_v2");
    if (!parse || parse(1, args, NULL, NULL) || parse(1, args, NULL, NULL)) return 10;
    if (!FreeLibrary(fallible) || GetModuleHandleW(L"program.dll")) return 11;
    return 0;
}

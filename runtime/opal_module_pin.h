/* Shared by RC traversal callbacks and stackless frame callbacks. The owner
 * retains code, not another managed share or a back edge to the execution. */
#ifndef OPAL_MODULE_PIN_H
#define OPAL_MODULE_PIN_H
#include "opal_portability.h"
#include <stdint.h>
#include <stdlib.h>
#include <stdio.h>
#if OPAL_WINDOWS
#include <windows.h>
#else
#include <dlfcn.h>
#if defined(__APPLE__)
#include <mach-o/dyld.h>
#elif defined(__linux__)
#include <link.h>
#include <sys/auxv.h>

/* AT_PHDR identifies the main executable even when this code lives in a
 * shared object. Cache only a permanent segment, never unloadable addresses.
 * The cache is local to a scheduler/RC thread. */
static int opal_main_address(uintptr_t address) {
    static OPAL_THREAD_LOCAL uintptr_t start, length;
    static OPAL_THREAD_LOCAL int initialized;
    if (!initialized) {
        initialized = 1;
        const ElfW(Phdr) *headers = (const ElfW(Phdr) *)getauxval(AT_PHDR);
        size_t count = getauxval(AT_PHNUM);
        if (!headers || getauxval(AT_PHENT) != sizeof(*headers)) return 0;
        const ElfW(Phdr) *table = NULL, *code = NULL;
        for (size_t i = 0; i < count; ++i) {
            if (headers[i].p_type == PT_PHDR) table = &headers[i];
            if (headers[i].p_type == PT_LOAD && (headers[i].p_flags & PF_X)) {
                code = &headers[i];
            }
        }
        if (!table || !code) return 0;
        uintptr_t bias = (uintptr_t)headers - table->p_vaddr;
        start = bias + code->p_vaddr;
        length = code->p_memsz;
    }
    if (address - start < length) return 1;
    /* String literals occupy read-only data rather than executable pages.
     * Check the actual load segments, never a range spanning unmapped gaps. */
    const ElfW(Phdr) *headers = (const ElfW(Phdr) *)getauxval(AT_PHDR);
    size_t count = getauxval(AT_PHNUM);
    if (!headers || getauxval(AT_PHENT) != sizeof(*headers)) return 0;
    for (size_t i = 0; i < count; ++i) {
        if (headers[i].p_type != PT_PHDR) continue;
        uintptr_t bias = (uintptr_t)headers - headers[i].p_vaddr;
        for (size_t j = 0; j < count; ++j) {
            if (headers[j].p_type == PT_LOAD &&
                address - bias - headers[j].p_vaddr < headers[j].p_memsz) return 1;
        }
        break;
    }
    return 0;
}
#endif
#endif

static void *opal_pin_address(uintptr_t address) {
    if (!address) return NULL;
#if OPAL_WINDOWS
    HMODULE module = NULL;
    if (GetModuleHandleExA(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
                           (LPCSTR)address, &module)) return module;
#else
#if defined(__linux__)
    if (opal_main_address(address)) return NULL;
#endif
    Dl_info info;
    if (dladdr((const void *)address, &info) && info.dli_fname) {
#if defined(__APPLE__)
        if (info.dli_fbase == (const void *)_dyld_get_image_header(0)) return NULL;
#endif
        /* Never load new code here. A same-named replacement must not be
         * mistaken for the retired provider of the captured address. */
        void *module = dlopen(info.dli_fname, RTLD_LAZY | RTLD_NOLOAD);
#if defined(__linux__) && defined(__GLIBC__)
        struct link_map *map = NULL;
        if (module && (dlinfo(module, RTLD_DI_LINKMAP, &map) != 0 || !map ||
                       (uintptr_t)map->l_addr != (uintptr_t)info.dli_fbase)) {
            dlclose(module);
            module = NULL;
        }
#endif
        if (module) return module;
    }
#endif
    /* NULL is reserved for absent callbacks and verified permanent code. */
    fputs("Opalescent: unable to retain callback provider\n", stderr);
    abort();
}

/* Unlike a callback, string data can also live on the heap or be supplied
 * by a host that guarantees storage for the entire borrow. Only retain an
 * image if the address actually belongs to one. */
static void *opal_pin_string_image(const char *text) {
    if (!text) return NULL;
#if OPAL_WINDOWS
    MEMORY_BASIC_INFORMATION region;
    if (!VirtualQuery(text, &region, sizeof(region)) || region.Type != MEM_IMAGE) return NULL;
#else
    Dl_info info;
    if (!dladdr(text, &info)) return NULL;
#endif
    return opal_pin_address((uintptr_t)text);
}

static void opal_unpin_address(void *module) {
    if (!module) return;
#if OPAL_WINDOWS
    FreeLibrary((HMODULE)module);
#else
    dlclose(module);
#endif
}
#endif

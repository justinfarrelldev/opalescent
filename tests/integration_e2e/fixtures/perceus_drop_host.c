#define _GNU_SOURCE 1
#include <dlfcn.h>
#include <stddef.h>
#include <stdio.h>
#include "runtime/opal_rc.h"

typedef void (*DropCallback)(void *, void ***, size_t *, size_t *);

static unsigned loader_calls;
extern void *__real_dlopen(const char *, int);
void *__wrap_dlopen(const char *name, int flags) {
    loader_calls++;
    return __real_dlopen(name, flags);
}

static void enqueue_child(void *parent, void ***stack, size_t *top, size_t *cap) {
    opal_rc_drop_child(*(void **)parent, stack, top, cap);
}

int main(int argc, char **argv) {
    if (argc != 2) return 1;
    void *library = dlopen(argv[1], RTLD_NOW | RTLD_LOCAL);
    if (!library) return 2;
    DropCallback callback = (DropCallback)dlsym(library, "drop_module_payload");
    DropCallback replacement = (DropCallback)dlsym(library, "drop_replacement_payload");
    if (!callback || !replacement) return 3;
    int drops = 0;
    int **owned = opal_rc_alloc(sizeof(*owned), callback);
    if (!owned) return 4;
    *owned = &drops;
    if (dlclose(library) != 0) return 5;

    /* Safely detect a prematurely unmapped pointer before calling it. */
    library = dlopen(argv[1], RTLD_NOW | RTLD_NOLOAD);
    if (!library) {
        fprintf(stderr, "the callback library was unloaded while its object was live\n");
        return 6;
    }
    if (dlclose(library) != 0) return 7;
    opal_rc_reuse(owned, replacement, sizeof(*owned));
    if (*owned || drops != 1) return 8;
    *owned = &drops;
    /* The queue owns the final reference while disposing of the parent. */
    unsigned before = loader_calls;
    void **parent = opal_rc_alloc(sizeof(*parent), enqueue_child);
    if (loader_calls != before) {
        fprintf(stderr, "allocating a main executable callback called dlopen\n");
        return 11;
    }
    if (!parent) return 10;
    *parent = owned;
    opal_rc_dec(parent);
    if (drops != 3 || opal_runtime_live_heap_bytes() != 0) return 8;
    library = dlopen(argv[1], RTLD_NOW | RTLD_NOLOAD);
    if (library) {
        dlclose(library);
        fprintf(stderr, "the callback library remained pinned after its last payload dropped\n");
        return 9;
    }
    return 0;
}

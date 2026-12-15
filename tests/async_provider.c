/* Build once as an unloadable library and once as its host. No executor
 * participates: a callback capture or weak literal alone must hold the image. */
#define _GNU_SOURCE
#ifdef PROVIDER
char *provider_text(void) { return "retired provider"; }
#else
#include <assert.h>
#include <dlfcn.h>
#include <string.h>
#include "../runtime/opal_rc.h"
#include "../runtime/opal_runtime.h"

typedef char *(*Text)(void);
extern void *opal_rc_capture_provider(void *code);
extern char *opal_string_capture(char *text);
extern char *opal_string_move_to_heap(char *text);

static int loaded(const char *path) {
    void *handle = dlopen(path, RTLD_NOW | RTLD_NOLOAD);
    if (!handle) return 0;
    assert(dlclose(handle) == 0);
    return 1;
}

int main(int argc, char **argv) {
    assert(argc == 2);
    void *module = dlopen(argv[1], RTLD_NOW);
    assert(module);
    Text text = (Text)dlsym(module, "provider_text");
    assert(text);
    void *capture = opal_rc_capture_provider((void *)text);
    assert(capture);
    assert(dlclose(module) == 0 && loaded(argv[1]));
    char *field = opal_string_move_to_heap(text());
    OpalWeakRef *weak = opal_weak_alloc_string(text());
    assert(weak);
    opal_rc_dec(capture);
    assert(loaded(argv[1]));
    char *promoted = opal_weak_upgrade_string(weak);
    opal_weak_dec(weak);
    assert(!loaded(argv[1]));
    assert(!strcmp(field, "retired provider"));
    assert(!strcmp(promoted, field));
    char *copy = opal_string_capture(field);
    assert(copy == field);
    opal_string_release(field);
    assert(!strcmp(copy, promoted));
    opal_string_release(copy);
    opal_string_release(promoted);
    assert(opal_runtime_live_heap_bytes() == 0);
    return 0;
}
#endif

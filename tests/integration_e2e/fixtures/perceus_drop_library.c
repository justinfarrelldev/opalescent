#include <stddef.h>

/* A callback that a module might install in an object returned to its host. */
void drop_module_payload(void *payload, void ***stack, size_t *top, size_t *cap) {
    (void)stack;
    (void)top;
    (void)cap;
    int **dropped = payload;
    ++**dropped;
}

void drop_replacement_payload(void *payload, void ***stack, size_t *top, size_t *cap) {
    drop_module_payload(payload, stack, top, cap);
    int **dropped = payload;
    ++**dropped;
}

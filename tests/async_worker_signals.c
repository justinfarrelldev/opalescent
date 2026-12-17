/* Test the inherited mask before the worker entry can change it. */
#include <assert.h>

static void *inspect_signals(void *unused) {
    (void)unused;
    sigset_t mask;
    assert(!pthread_sigmask(SIG_BLOCK, NULL, &mask));
    assert(sigismember(&mask, SIGTSTP) == 1);
    assert(sigismember(&mask, SIGCONT) == 1);
    return NULL;
}

int main(void) {
    sigset_t owner, saved, after;
    sigemptyset(&owner);
    sigaddset(&owner, SIGUSR1);
    assert(!pthread_sigmask(SIG_SETMASK, &owner, &saved));
    OpalWorker worker;
    opal_worker_start(&worker, inspect_signals, NULL);
    opal_worker_join(&worker);
    assert(!pthread_sigmask(SIG_SETMASK, &saved, &after));
    assert(sigismember(&after, SIGTSTP) == 0);
    assert(sigismember(&after, SIGCONT) == 0);
    assert(sigismember(&after, SIGUSR1) == 1);
    return 0;
}

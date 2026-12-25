/* Process shutdown is sticky for the lifetime of subscribing executors.
 * A signal handler never touches a task, a queue, a lock or an RC object.
 * Keep the subscription through loser cleanup (not just until race decides):
 * a second interrupt must not cut short terminal restoration. */
#if defined(OPAL_CHECKED_IMAGE)
/* A process signal disposition must never point into an unloadable image.
 * The host retains its own flag until the synchronous entry has drained. */
typedef int (*OpalHostShutdown)(const void *);
typedef void (*OpalHostSerialize)(void (*)(void *), void *);
static OPAL_THREAD_LOCAL OpalHostSerialize opal_host_serialize;
static OPAL_THREAD_LOCAL OpalHostShutdown opal_host_shutdown;
static OPAL_THREAD_LOCAL const void *opal_host_context;
extern int opal_std_checked_entry(int, char **);
#if OPAL_WINDOWS
__declspec(dllexport)
#endif
int opal_std_reload_main_v3(int argc, char **argv, OpalHostShutdown poll, const void *context,
                            OpalHostSerialize serialize) {
    if (!serialize) return 1;
    OpalHostSerialize previous_serializer = opal_host_serialize;
    opal_host_serialize = serialize;
    OpalHostShutdown previous = opal_host_shutdown;
    const void *saved = opal_host_context;
    opal_host_shutdown = poll;
    opal_host_context = context;
    int status = opal_std_checked_entry(argc, argv);
    opal_host_shutdown = previous;
    opal_host_serialize = previous_serializer;
    opal_host_context = saved;
    return status;
}
static void opal_shutdown_release(OpalAsyncQueue *queue) { (void)queue; }
#else
#if OPAL_WINDOWS
#include <windows.h>
static SRWLOCK opal_shutdown_lock = SRWLOCK_INIT;
static volatile LONG opal_shutdown_seen;
static BOOL WINAPI opal_shutdown_notify(DWORD event) {
    if (event != CTRL_C_EVENT && event != CTRL_BREAK_EVENT) return FALSE;
    InterlockedExchange(&opal_shutdown_seen, 1);
    return TRUE;
}
static void opal_shutdown_enter(void) { AcquireSRWLockExclusive(&opal_shutdown_lock); }
static void opal_shutdown_leave(void) { ReleaseSRWLockExclusive(&opal_shutdown_lock); }
static void opal_shutdown_install(void) {
    InterlockedExchange(&opal_shutdown_seen, 0);
    if (!SetConsoleCtrlHandler(opal_shutdown_notify, TRUE)) abort();
}
static void opal_shutdown_restore(void) {
    if (!SetConsoleCtrlHandler(opal_shutdown_notify, FALSE)) abort();
}
static int opal_shutdown_requested(void) {
    return InterlockedCompareExchange(&opal_shutdown_seen, 0, 0) != 0;
}
#else
#include <pthread.h>
#include <signal.h>
#include <stdatomic.h>
_Static_assert(ATOMIC_INT_LOCK_FREE == 2, "signal delivery needs a lock-free integer");
static pthread_mutex_t opal_shutdown_lock = PTHREAD_MUTEX_INITIALIZER;
static struct sigaction opal_previous_interrupt, opal_previous_terminate;
static atomic_int opal_shutdown_seen;
static void opal_shutdown_notify(int number) {
    (void)number;
    atomic_store_explicit(&opal_shutdown_seen, 1, memory_order_relaxed);
}
static void opal_shutdown_enter(void) { if (pthread_mutex_lock(&opal_shutdown_lock)) abort(); }
static void opal_shutdown_leave(void) { if (pthread_mutex_unlock(&opal_shutdown_lock)) abort(); }
static void opal_shutdown_install(void) {
    atomic_store_explicit(&opal_shutdown_seen, 0, memory_order_relaxed);
    struct sigaction action = {0};
    action.sa_handler = opal_shutdown_notify;
    action.sa_flags = SA_RESTART;
    if (sigemptyset(&action.sa_mask) || sigaction(SIGINT, &action, &opal_previous_interrupt) ||
        sigaction(SIGTERM, &action, &opal_previous_terminate)) abort();
}
static void opal_shutdown_restore(void) {
    if (sigaction(SIGTERM, &opal_previous_terminate, NULL) ||
        sigaction(SIGINT, &opal_previous_interrupt, NULL)) abort();
}
static int opal_shutdown_requested(void) {
    return atomic_load_explicit(&opal_shutdown_seen, memory_order_relaxed);
}
#endif

static size_t opal_shutdown_subscribers;
static void opal_shutdown_release(OpalAsyncQueue *queue) {
    if (!queue->shutdown_subscribed) return;
    opal_shutdown_enter();
    if (!--opal_shutdown_subscribers) opal_shutdown_restore();
    queue->shutdown_subscribed = 0;
    opal_shutdown_leave();
}

#endif /* OPAL_CHECKED_IMAGE */

/* Reuse one indexed timer and its normal disarm-before-completion path.
 * Virtual executors never install handlers or sample ambient signals. */
static int32_t opal_shutdown_step(void *data) {
    if (opal_async_cancel_requested()) return OPAL_ASYNC_CANCELLED;
    OpalAsyncQueue *queue = opal_running_queue;
    if (!queue->virtual_time) {
#ifdef OPAL_CHECKED_IMAGE
        if (opal_host_shutdown && opal_host_shutdown(opal_host_context)) return OPAL_ASYNC_DONE;
#else
        if (!queue->shutdown_subscribed) {
            opal_shutdown_enter();
            if (!opal_shutdown_subscribers++) opal_shutdown_install();
            queue->shutdown_subscribed = 1;
            opal_shutdown_leave();
        }
        if (opal_shutdown_requested()) return OPAL_ASYNC_DONE;
#endif
    }
    OpalAsyncTimer *timer = data;
    timer->duration = 25;
    timer->armed = 0;
    return OPAL_ASYNC_TIMER;
}

OpalAsyncTask *opal_async_wait_for_shutdown(void) {
    return opal_async_new(sizeof(OpalAsyncTimer), opal_shutdown_step);
}

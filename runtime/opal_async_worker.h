/* Raw output mailbox synchronization. No language values or RC operations
 * cross this boundary. All timed waits use relative or monotonic deadlines. */
#ifndef OPAL_ASYNC_WORKER_H
#define OPAL_ASYNC_WORKER_H
#include "opal_portability.h"
#include <errno.h>
#include <stdint.h>
#include <stdlib.h>
#if OPAL_WINDOWS
#include <windows.h>
#include <process.h>

typedef struct {
    CRITICAL_SECTION lock;
    CONDITION_VARIABLE changed;
    HANDLE worker;
} OpalWorker;
#define OPAL_WORKER_ENTRY unsigned __stdcall
static int opal_worker_try_start(OpalWorker *w, unsigned (__stdcall *run)(void *), void *arg) {
    InitializeCriticalSection(&w->lock);
    InitializeConditionVariable(&w->changed);
    w->worker = (HANDLE)_beginthreadex(NULL, 0, run, arg, 0, NULL);
    if (w->worker) return 1;
    DeleteCriticalSection(&w->lock);
    return 0;
}
static void opal_worker_start(OpalWorker *w, unsigned (__stdcall *run)(void *), void *arg) {
    if (!opal_worker_try_start(w, run, arg)) abort();
}
static void opal_worker_lock(OpalWorker *w) { EnterCriticalSection(&w->lock); }
static void opal_worker_unlock(OpalWorker *w) { LeaveCriticalSection(&w->lock); }
static void opal_worker_signal(OpalWorker *w) { WakeConditionVariable(&w->changed); }
static void opal_worker_wait(OpalWorker *w, int64_t ms) {
    DWORD timeout = ms < 0 ? INFINITE : (DWORD)(ms > INT32_MAX ? INT32_MAX : ms);
    if (!SleepConditionVariableCS(&w->changed, &w->lock, timeout) && GetLastError() != ERROR_TIMEOUT) abort();
}
static void opal_worker_join(OpalWorker *w) {
    if (WaitForSingleObject(w->worker, INFINITE) != WAIT_OBJECT_0) abort();
    CloseHandle(w->worker);
    DeleteCriticalSection(&w->lock);
}
#else
#include <pthread.h>
#include <signal.h>
#include <time.h>

#if defined(__linux__) && !defined(OPAL_CHECKED_IMAGE)
/* Numeric child identity remains reserved through waitpid only when the
 * standalone runtime is its sole reaper. SIG_IGN can survive exec. Never
 * change an inherited disposition just to enable an optional provider. */
static inline int opal_worker_can_reap(void) {
    struct sigaction action;
    return !sigaction(SIGCHLD, NULL, &action) && action.sa_handler == SIG_DFL &&
           !(action.sa_flags & SA_NOCLDWAIT);
}
#endif

typedef struct {
    pthread_mutex_t lock;
    pthread_cond_t changed;
    pthread_t worker;
} OpalWorker;
#define OPAL_WORKER_ENTRY void *
static int opal_worker_try_start(OpalWorker *w, void *(*run)(void *), void *arg) {
    pthread_condattr_t attrs;
    if (pthread_condattr_init(&attrs)) return 0;
#if !defined(__APPLE__)
    if (pthread_condattr_setclock(&attrs, CLOCK_MONOTONIC)) {
        pthread_condattr_destroy(&attrs);
        return 0;
    }
#endif
    if (pthread_mutex_init(&w->lock, NULL)) {
        pthread_condattr_destroy(&attrs);
        return 0;
    }
    int initialized = pthread_cond_init(&w->changed, &attrs) == 0;
    pthread_condattr_destroy(&attrs);
    if (!initialized) {
        pthread_mutex_destroy(&w->lock);
        return 0;
    }
    /* Inherit the mask at creation: blocking in the worker entry leaves a
     * race with the owner's process-control signal-pipe teardown. */
    sigset_t blocked, previous;
    if (sigemptyset(&blocked) || sigaddset(&blocked, SIGTSTP) ||
        sigaddset(&blocked, SIGCONT) || pthread_sigmask(SIG_BLOCK, &blocked, &previous)) abort();
    int status = pthread_create(&w->worker, NULL, run, arg);
    if (pthread_sigmask(SIG_SETMASK, &previous, NULL)) abort();
    if (!status) return 1;
    pthread_cond_destroy(&w->changed);
    pthread_mutex_destroy(&w->lock);
    return 0;
}
static void opal_worker_start(OpalWorker *w, void *(*run)(void *), void *arg) {
    if (!opal_worker_try_start(w, run, arg)) abort();
}
static void opal_worker_lock(OpalWorker *w) { if (pthread_mutex_lock(&w->lock)) abort(); }
static void opal_worker_unlock(OpalWorker *w) { if (pthread_mutex_unlock(&w->lock)) abort(); }
static void opal_worker_signal(OpalWorker *w) { if (pthread_cond_signal(&w->changed)) abort(); }
static void opal_worker_wait(OpalWorker *w, int64_t ms) {
    if (ms < 0) {
        if (pthread_cond_wait(&w->changed, &w->lock)) abort();
        return;
    }
    struct timespec limit = {0};
#if !defined(__APPLE__)
    if (clock_gettime(CLOCK_MONOTONIC, &limit)) abort();
#endif
    limit.tv_sec += ms / 1000;
    limit.tv_nsec += (ms % 1000) * 1000000;
    if (limit.tv_nsec >= 1000000000) {
        ++limit.tv_sec;
        limit.tv_nsec -= 1000000000;
    }
#if defined(__APPLE__)
    int status = pthread_cond_timedwait_relative_np(&w->changed, &w->lock, &limit);
#else
    int status = pthread_cond_timedwait(&w->changed, &w->lock, &limit);
#endif
    if (status && status != ETIMEDOUT) abort();
}
static void opal_worker_join(OpalWorker *w) {
    if (pthread_join(w->worker, NULL)) abort();
    if (pthread_cond_destroy(&w->changed) || pthread_mutex_destroy(&w->lock)) abort();
}
#endif
#endif

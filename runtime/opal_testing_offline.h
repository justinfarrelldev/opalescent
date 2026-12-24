/* Linked only into isolated native test workers. Install before the first
 * attempt, so spawned threads and subprocesses inherit the same restriction.
 * The transport uses files, not sockets. This layer is independent of any
 * request double and must fail closed if the kernel refuses the policy. */
#ifndef OPAL_TESTING_OFFLINE_H
#define OPAL_TESTING_OFFLINE_H
#if defined(__linux__)
#include <errno.h>
#include <linux/audit.h>
#include <linux/filter.h>
#include <linux/seccomp.h>
#include <stddef.h>
#include <sys/prctl.h>
#include <sys/syscall.h>

#if defined(__x86_64__)
#define OPAL_TEST_ARCH AUDIT_ARCH_X86_64
#elif defined(__aarch64__)
#define OPAL_TEST_ARCH AUDIT_ARCH_AARCH64
#elif defined(__i386__)
#define OPAL_TEST_ARCH AUDIT_ARCH_I386
#elif defined(__arm__)
#define OPAL_TEST_ARCH AUDIT_ARCH_ARM
#elif defined(__riscv) && __riscv_xlen == 64
#define OPAL_TEST_ARCH AUDIT_ARCH_RISCV64
#endif

static int opal_test_offline(void) {
#ifdef OPAL_TEST_ARCH
#define OPAL_DENY_CALL(nr) BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, nr, 0, 1), \
                           BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | EACCES)
    struct sock_filter rules[] = {
        BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, arch)),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, OPAL_TEST_ARCH, 1, 0),
        BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | EACCES),
        BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, nr)),
#if defined(__x86_64__)
        /* Reject the alternate x32 syscall table. */
        BPF_JUMP(BPF_JMP | BPF_JSET | BPF_K, 0x40000000U, 0, 1),
        BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | EACCES),
#endif
        OPAL_DENY_CALL(SYS_socket),
        OPAL_DENY_CALL(SYS_connect),
        OPAL_DENY_CALL(SYS_sendto),
        OPAL_DENY_CALL(SYS_sendmsg),
        OPAL_DENY_CALL(SYS_sendmmsg),
#ifdef SYS_socketcall
        OPAL_DENY_CALL(SYS_socketcall),
#endif
#ifdef SYS_io_uring_setup
        OPAL_DENY_CALL(SYS_io_uring_setup),
        OPAL_DENY_CALL(SYS_io_uring_enter),
#endif
        BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
    };
#undef OPAL_DENY_CALL
    struct sock_fprog program = {sizeof(rules) / sizeof(rules[0]), rules};
    return prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0 &&
           prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, &program) == 0;
#else
    return 0;
#endif
}
#endif
#endif

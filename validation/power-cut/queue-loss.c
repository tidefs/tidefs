/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/filter.h>
#include <linux/io_uring.h>
#include <linux/seccomp.h>
#include <pthread.h>
#include <stddef.h>
#include <stdio.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

int pthread_setname_np(pthread_t thread, const char *name)
{
    int (*real)(pthread_t, const char *) = dlsym(RTLD_NEXT, "pthread_setname_np");
    if (!real) _exit(83);
    int rc = real(thread, name);
    if (rc || strcmp(name, "tidefs-ublk-try") || unlink("/arm-stop-worker")) return rc;
    int marker = open("/stop-worker-held", O_WRONLY | O_CREAT | O_EXCL, 0600);
    if (marker < 0 || close(marker)) _exit(84);
    for (unsigned i = 0; i < 500; ++i) {
        if (!access("/release-stop-worker", F_OK)) return rc;
        usleep(10000);
    }
    _exit(85);
}

int statx(int fd, const char *path, int flags, unsigned mask, struct statx *st)
{
    int (*real)(int, const char *, int, unsigned, struct statx *) = dlsym(RTLD_NEXT, "statx");
    if (!real) _exit(80);
    int rc = real(fd, path, flags, mask, st);
    if (rc || strcmp(path, "/dev/ublkc0") || unlink("/arm-queue-poll")) return rc;

    /* Fail the data queue's extended waits on this thread, not control I/O. */
    struct sock_filter filter[] = {
        BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, nr)),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, SYS_io_uring_enter, 0, 3),
        BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, args[3])),
        BPF_JUMP(BPF_JMP | BPF_JSET | BPF_K, IORING_ENTER_EXT_ARG, 0, 1),
        BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | EIO),
        BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
    };
    struct sock_fprog prog = { .len = sizeof(filter) / sizeof(*filter), .filter = filter };
    if (prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) ||
        prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, &prog)) _exit(81);
    int console = open("/dev/console", O_WRONLY);
    if (console < 0 || dprintf(console, "M2:queue-poll-fault-armed\n") < 0 || close(console)) _exit(82);
    return rc;
}

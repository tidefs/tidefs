/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <linux/filter.h>
#include <linux/seccomp.h>
#include <stddef.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

static int armed_member(int fd, const char *fault)
{
    const char *arm = getenv("TIDEFS_QA_INTENT_ARM");
    const char *mode = getenv("TIDEFS_QA_INTENT_FAULT");
    const char *member = getenv("TIDEFS_QA_INTENT_MEMBER");
    struct stat expected, actual;
    return arm && mode && member && !strcmp(mode, fault) &&
        !fstat(fd, &actual) && !stat(member, &expected) &&
        S_ISREG(actual.st_mode) && actual.st_dev == expected.st_dev &&
        actual.st_ino == expected.st_ino && !unlink(arm);
}

/* rustix submits fdatasync directly to Linux. Confine the injected EIO
 * to this fixture thread and retained descriptor, after its test write. */
static void reject_member_barrier(int fd)
{
    struct sock_filter code[] = {
        BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, nr)),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, __NR_fdatasync, 0, 3),
        BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, args[0])),
        BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, (unsigned int)fd, 0, 1),
        BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | EIO),
        BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
    };
    struct sock_fprog program = { .len = sizeof(code) / sizeof(*code), .filter = code };
    if (prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) ||
        prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, &program)) {
        perror("arm reserved intent barrier fault");
        _exit(125);
    }
    fputs("INTENT FDATASYNC EIO ARMED\n", stderr);
}

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    ssize_t (*real)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
    /* The pinned ordinary selector is an 80-byte choice. Do not match the
     * preceding witness or any staging write on this member. */
    if (count == 80 && (offset == 282624 || offset == 286720)) {
        int prefix = armed_member(fd, "selector-prefix-eio");
        if (prefix || armed_member(fd, "selector-full-eio")) {
            size_t requested = prefix ? 24 : count;
            if (real(fd, buf, requested, offset) != (ssize_t)requested)
                _exit(125);
            fprintf(stderr, "INTENT SELECTOR EIO offset=%lld bytes=%zu\n",
                    (long long)offset, requested);
            errno = EIO;
            return -1;
        }
    }
    if (count == 4096 && armed_member(fd, "short")) {
        fputs("INTENT SHORT PWRITE\n", stderr);
        return real(fd, buf, 1024, offset);
    }
    int barrier = count == 4096 && armed_member(fd, "barrier");
    ssize_t written = real(fd, buf, count, offset);
    if (barrier && written == 4096)
        reject_member_barrier(fd);
    return written;
}

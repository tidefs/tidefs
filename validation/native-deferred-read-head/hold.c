/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/fuse.h>
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <unistd.h>

static int same_member(int fd, const char *path)
{
    struct stat expected, actual;
    return path && stat(path, &expected) == 0 && fstat(fd, &actual) == 0
        && expected.st_dev == actual.st_dev && expected.st_ino == actual.st_ino;
}

static int wait_release(const char *arm)
{
    char release[4096];
    if (snprintf(release, sizeof(release), "%s.release", arm) >= (int)sizeof(release))
        _exit(70);
    for (unsigned i = 0; access(release, F_OK) != 0; ++i) {
        if (i == 2000) {
            errno = EIO;
            return -1;
        }
        usleep(10000);
    }
    return 0;
}

/* Witness each physical read from the separate shared READ process. */
ssize_t pread64(int fd, void *buf, size_t count, off64_t offset)
{
    ssize_t (*real)(int, void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pread64");
    const char *member = getenv("QA_HELD_MEMBER"), *trace = getenv("QA_READ_TRACE");
    char name[16] = {0};
    const int first = same_member(fd, member);
    const int peer = same_member(fd, getenv("QA_PEER_MEMBER"));
    if (trace && (first || peer) && prctl(PR_GET_NAME, name) == 0
        && strncmp(name, "tidefs-read-", 12) == 0) {
        int out = open(trace, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0600);
        if (out < 0)
            _exit(70);
        dprintf(out, "read %ld %lld %zu %d\n", syscall(SYS_gettid), (long long)offset, count, peer);
        close(out);
        const char *arm = getenv("QA_READ_ARM");
        const int payload_only = getenv("QA_READ_HOLD_PAYLOAD") != NULL;
        if (first && arm && (!payload_only || count > 128 * 1024)) {
            if (unlink(arm) != 0) {
                arm = getenv("QA_READ_ARM_SECOND");
                if (!arm || unlink(arm) != 0)
                    return real(fd, buf, count, offset);
            }
            char entered[4096];
            if (snprintf(entered, sizeof(entered), "%s.entered", arm) >= (int)sizeof(entered))
                _exit(70);
            out = open(entered, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
            if (out < 0)
                _exit(70);
            close(out);
            if (wait_release(arm) < 0)
                return -1;
        }
    }
    return real(fd, buf, count, offset);
}

/* Observe native receipt without changing dispatch or tracing file contents. */
ssize_t read(int fd, void *buf, size_t count)
{
    ssize_t (*real)(int, void *, size_t) = dlsym(RTLD_NEXT, "read");
    const ssize_t len = real(fd, buf, count);
    const char *trace = getenv("QA_FUSE_INTAKE");
    if (!trace || len < (ssize_t)sizeof(struct fuse_in_header))
        return len;
    struct stat expected, actual;
    if (stat("/dev/fuse", &expected) != 0 || fstat(fd, &actual) != 0
        || !S_ISCHR(actual.st_mode) || actual.st_rdev != expected.st_rdev)
        return len;
    struct fuse_in_header h;
    memcpy(&h, buf, sizeof(h));
    uint64_t target = 0;
    if (h.opcode == FUSE_INTERRUPT && len == (ssize_t)(sizeof(h) + sizeof(struct fuse_interrupt_in))) {
        struct fuse_interrupt_in intr;
        memcpy(&intr, (char *)buf + sizeof(h), sizeof(intr));
        target = intr.unique;
    }
    int out = open(trace, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0600);
    if (out < 0)
        _exit(70);
    dprintf(out, "%u %" PRIu64 " %" PRIu64 " %" PRIu64 "\n",
            h.opcode, (uint64_t)h.unique, target, (uint64_t)h.nodeid);
    close(out);
    return len;
}

ssize_t writev(int fd, const struct iovec *iov, int count)
{
    ssize_t (*real)(int, const struct iovec *, int) = dlsym(RTLD_NEXT, "writev");
    const ssize_t len = real(fd, iov, count);
    const char *trace = getenv("QA_FUSE_REPLY");
    if (!trace || count <= 0 || len < (ssize_t)sizeof(struct fuse_out_header)
        || iov[0].iov_len < sizeof(struct fuse_out_header))
        return len;
    struct stat expected, actual;
    if (stat("/dev/fuse", &expected) != 0 || fstat(fd, &actual) != 0
        || !S_ISCHR(actual.st_mode) || actual.st_rdev != expected.st_rdev)
        return len;
    struct fuse_out_header h;
    memcpy(&h, iov[0].iov_base, sizeof(h));
    int out = open(trace, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0600);
    if (out < 0)
        _exit(70);
    dprintf(out, "%" PRIu64 " %d\n", (uint64_t)h.unique, h.error);
    close(out);
    return len;
}

/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <endian.h>
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static _Thread_local uint64_t staged_tip, staged_len;

static int is_member(int fd, const char *member)
{
    struct stat target, opened;
    return member && !stat(member, &target) && !fstat(fd, &opened) &&
        S_ISBLK(opened.st_mode) && opened.st_rdev == target.st_rdev;
}

/* The post-staging arm targets the exact readback of a new descriptor's
 * inventory, after the normal write and device barrier. */
ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    ssize_t (*real)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
    static _Thread_local off64_t unfinished;
    if (unfinished) {
        off64_t next = unfinished;
        unfinished = 0;
        if (count == 80 && offset == next &&
            is_member(fd, getenv("TIDEFS_TEST_CHECKPOINT_MEMBER"))) {
            dprintf(STDERR_FILENO, "FUSE CHECKPOINT SHORT STAGE remainder at %lld\n", (long long)offset);
            return 0;
        }
    }
    const char *arm = getenv("TIDEFS_TEST_CHECKPOINT_ARM");
    const char *short_stage = getenv("TIDEFS_TEST_CHECKPOINT_SHORT_STAGE");
    if (short_stage && !strcmp(short_stage, "1") && arm &&
        count == 144 && !memcmp(buf, "TFRAWDES", 8) &&
        is_member(fd, getenv("TIDEFS_TEST_CHECKPOINT_MEMBER"))) {
        uint64_t len, epoch;
        memcpy(&len, (const unsigned char *)buf + 72, sizeof len);
        memcpy(&epoch, (const unsigned char *)buf + 8, sizeof epoch);
        epoch = le64toh(epoch);
        if (len && epoch > 1 && !unlink(arm)) {
            ssize_t n = real(fd, buf, 64, offset);
            if (n == 64) unfinished = offset + 64;
            dprintf(STDERR_FILENO, "FUSE CHECKPOINT SHORT STAGE epoch=%llu offset=%lld wrote=%zd\n",
                    (unsigned long long)(epoch - 1), (long long)offset, n);
            return n;
        }
    }
    ssize_t n = real(fd, buf, count, offset);
    if (n == 144 && !memcmp(buf, "TFRAWDES", 8) &&
        is_member(fd, getenv("TIDEFS_TEST_CHECKPOINT_MEMBER"))) {
        memcpy(&staged_len, (const unsigned char *)buf + 72, sizeof staged_len);
        staged_len = le64toh(staged_len);
        staged_tip = (uint64_t)offset;
    }
    return n;
}

/* Otherwise fail the selected inventory read before staging. */
ssize_t pread64(int fd, void *buf, size_t count, off64_t offset)
{
    static _Thread_local uint64_t tip, len, epoch;
    ssize_t (*real)(int, void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pread64");
    ssize_t n = real(fd, buf, count, offset);
    const char *arm = getenv("TIDEFS_TEST_CHECKPOINT_ARM");
    const char *member = getenv("TIDEFS_TEST_CHECKPOINT_MEMBER");
    if (!arm || !member || n <= 0 || (size_t)n != count) return n;
    const char *short_stage = getenv("TIDEFS_TEST_CHECKPOINT_SHORT_STAGE");
    if (short_stage && !strcmp(short_stage, "1")) return n;
    int staged = !strcmp(getenv("TIDEFS_TEST_CHECKPOINT_STAGED"), "1");
    if (offset == 278528 && count == 88) {
        tip = len = 0;
        unsigned char mate[88];
        if (access(arm, F_OK) || memcmp(buf, "TFRAWSEL", 8) ||
            !is_member(fd, member) ||
            real(fd, mate, sizeof mate, 274432) != sizeof mate ||
            memcmp(mate, buf, sizeof mate)) return n;
        memcpy(&tip, mate + 16, sizeof tip);
        memcpy(&epoch, mate + 8, sizeof epoch);
        tip = le64toh(tip);
        epoch = le64toh(epoch);
    } else if (tip && offset == (off64_t)tip && count == 144 &&
               !memcmp(buf, "TFRAWDES", 8)) {
        memcpy(&len, (unsigned char *)buf + 72, sizeof len);
        len = le64toh(len);
    } else if (tip && is_member(fd, member) &&
               ((!staged && len && offset == (off64_t)(tip + 4096) && count == len) ||
                (staged && staged_len && staged_tip != tip &&
                 offset == (off64_t)(staged_tip + 4096) && count == staged_len)) &&
               unlink(arm) == 0) {
        dprintf(STDERR_FILENO, "FUSE CHECKPOINT INCOMPLETE READ epoch=%llu offset=%lld\n",
                (unsigned long long)epoch, (long long)offset);
        tip = len = 0;
        errno = EIO;
        return -1;
    }
    return n;
}

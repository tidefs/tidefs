// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Private nested-VM test only. Stop the real daemon at the first redo write,
// optionally making only the descriptor sector durable. The store-error
// case instead returns EIO with the earlier backup intent made durable.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <unistd.h>

static ssize_t write_at(int fd, const void *buf, size_t count, off64_t offset)
{
    const char *target = getenv("TIDEFS_TEST_CUT_SEAL");
    const char *point = getenv("TIDEFS_TEST_CUT_POINT");
    size_t minimum = point && !strcmp(point, "replayable-checkpoint-error") ? 4096 : 4097;
    if (target && count >= minimum && offset == strtoll(target, NULL, 10)) {
        char proc[64], path[128];
        snprintf(proc, sizeof(proc), "/proc/self/fd/%d", fd);
        ssize_t len = readlink(proc, path, sizeof(path) - 1);
        if (len >= 0) {
            path[len] = '\0';
            if (strcmp(path, "/member/replayable") == 0) {
                char digest[65];
                int prior = open("/run/replayable-cut-prior", O_RDONLY | O_CLOEXEC);
                if (prior < 0 || read(prior, digest, 64) != 64)
                    _exit(88);
                close(prior);
                digest[64] = '\0';
                if (!point)
                    _exit(88);
                if (strcmp(point, "replayable-checkpoint-error") == 0) {
                    // The full backup package precedes this primary header.
                    // Make that copy durable, but do not store the header.
                    if (count != 4096 || fdatasync(fd) != 0)
                        _exit(88);
                    dprintf(STDERR_FILENO, "INJECTED-PRIMARY-REDO-EIO\n");
                    errno = EIO;
                    return -1;
                }
                if (strcmp(point, "replayable-store-error") == 0) {
                    // The primary store comes after the complete backup store.
                    // Persist the backup so cold replay has one exact copy.
                    if (fdatasync(fd) != 0)
                        _exit(88);
                    dprintf(STDERR_FILENO, "INJECTED-PRIMARY-INTENT-EIO\n");
                    errno = EIO;
                    return -1;
                }
                if (strcmp(point, "replayable-partial") == 0 ||
                    strcmp(point, "replayable-checkpoint") == 0 ||
                    strcmp(point, "replayable-wide-checkpoint") == 0) {
                    if (syscall(SYS_pwrite64, fd, buf, 4096, offset) != 4096 ||
                        fdatasync(fd) != 0)
                        _exit(88);
                } else if (strcmp(point, "replayable-before") != 0) {
                    _exit(88);
                }
                dprintf(STDERR_FILENO, "POWER-CUT %s %s\n", point, digest);
                for (;;)
                    pause();
            }
        }
    }
    return syscall(SYS_pwrite64, fd, buf, count, offset);
}

ssize_t pwrite(int fd, const void *buf, size_t count, off_t offset)
{
    return write_at(fd, buf, count, offset);
}

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    return write_at(fd, buf, count, offset);
}

// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Private nested-VM test only. Stop the real daemon immediately before its
// first store of the requested root descriptor. Never fake an I/O completion.
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/syscall.h>
#include <unistd.h>

static ssize_t write_at(int fd, const void *buf, size_t count, off64_t offset)
{
    const char *target = getenv("TIDEFS_TEST_CUT_SEAL");
    if (target && count == 8192 && offset == strtoll(target, NULL, 10)) {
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
                dprintf(STDERR_FILENO, "POWER-CUT replayable-before %s\n", digest);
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

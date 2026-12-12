// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Fault only data gathers on the selected disposable fixture member.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

ssize_t pread64(int fd, void *buf, size_t count, off64_t at)
{
    ssize_t (*real)(int, void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pread64");
    const char *path = getenv("TIDEFS_TEST_MEMBER_SPAN_PATH");
    const char *mode = getenv("TIDEFS_TEST_MEMBER_SPAN_FAULT");
    if (path && mode && count >= 12288) {
        char link[64];
        char resolved[4096];
        snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
        ssize_t size = readlink(link, resolved, sizeof resolved - 1);
        if (size >= 0) {
            resolved[size] = '\0';
            if (strcmp(resolved, path) == 0) {
                static const char message[] = "injected member body span fault\n";
                ssize_t logged = write(STDERR_FILENO, message, sizeof message - 1);
                (void)logged;
                if (strcmp(mode, "short") == 0)
                    return real(fd, buf, 4096, at);
                errno = EIO;
                return -1;
            }
        }
    }
    return real(fd, buf, count, at);
}

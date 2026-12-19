/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <signal.h>
#include <string.h>
#include <unistd.h>

/* Loaded only into the disposable extract command. Stop after a real write
 * of the first retained data chunk, not a read or a write to the member. */
ssize_t write(int fd, const void *buf, size_t count)
{
    static const char witness[] = "offline extract cut: retained prefix";
    ssize_t (*real_write)(int, const void *, size_t) = dlsym(RTLD_NEXT, "write");
    if (!real_write) _exit(191);
    ssize_t result = real_write(fd, buf, count);
    if (fd > STDERR_FILENO && result >= (ssize_t)(sizeof witness - 1) &&
        !memcmp(buf, witness, sizeof witness - 1)) {
        if (raise(SIGSTOP)) _exit(192);
    }
    return result;
}

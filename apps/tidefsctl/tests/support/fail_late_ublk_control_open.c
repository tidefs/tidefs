// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <string.h>
#include <unistd.h>

int open64(const char *path, int flags, ...) {
    static _Atomic unsigned control_opens;
    int (*real_open64)(const char *, int, ...) = dlsym(RTLD_NEXT, "open64");
    if (strcmp(path, "/dev/ublk-control") == 0 &&
        atomic_fetch_add(&control_opens, 1) != 0) {
        static const char message[] = "injected late ublk control open failure\n";
        (void)write(STDERR_FILENO, message, sizeof(message) - 1);
        errno = EIO;
        return -1;
    }
    if ((flags & O_CREAT) || (flags & O_TMPFILE) == O_TMPFILE) {
        va_list args;
        va_start(args, flags);
        mode_t mode = va_arg(args, mode_t);
        va_end(args);
        return real_open64(path, flags, mode);
    }
    return real_open64(path, flags);
}

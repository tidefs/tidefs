// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Hold and refuse the actual queue open after ADD_DEV, not host preflight.
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

static int open_queue(const char *symbol, const char *path, int flags, mode_t mode)
{
    int (*next)(const char *, int, ...) = dlsym(RTLD_NEXT, symbol);
    if (!next)
        _exit(80);
    int fd = next(path, flags, mode);
    const char prefix[] = "/dev/ublkc";
    const char *gate = getenv("TIDEFS_TEST_QUEUE_GATE");
    struct stat st;
    if (fd < 0 || !gate || strncmp(path, prefix, sizeof prefix - 1) != 0 ||
        path[sizeof prefix - 1] < '0' || path[sizeof prefix - 1] > '9' ||
        fstat(fd, &st) != 0 || !S_ISCHR(st.st_mode))
        return fd;
    int dir = next(gate, O_DIRECTORY | O_RDONLY | O_CLOEXEC, 0);
    if (dir < 0 || close(fd) != 0)
        _exit(81);
    int mark = openat(dir, "ready", O_CREAT | O_EXCL | O_WRONLY | O_CLOEXEC, 0600);
    if (mark < 0 || dprintf(mark, "%s\n", path) < 0 || close(mark) != 0)
        _exit(82);
    for (int i = 0; i < 1500; ++i) {
        if (faccessat(dir, "refuse", F_OK, 0) == 0) {
            close(dir);
            errno = EACCES;
            return -1;
        }
        nanosleep(&(const struct timespec){.tv_nsec = 10000000}, NULL);
    }
    _exit(83);
}

static mode_t open_mode(int flags, va_list args)
{
    return (flags & O_CREAT) || (flags & O_TMPFILE) == O_TMPFILE ? va_arg(args, int) : 0;
}

#define HOOK(symbol) \
int symbol(const char *path, int flags, ...) \
{ \
    va_list args; \
    va_start(args, flags); \
    mode_t mode = open_mode(flags, args); \
    va_end(args); \
    return open_queue(#symbol, path, flags, mode); \
}
HOOK(open)
HOOK(open64)

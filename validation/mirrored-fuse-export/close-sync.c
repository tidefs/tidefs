/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <execinfo.h>
#include <fcntl.h>
#include <link.h>
#include <stdint.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <unistd.h>

static uintptr_t bias, start, span;
static dev_t member;
static int (*real_fsync)(int);
static int (*real_fdatasync)(int);

static int executable_bias(struct dl_phdr_info *info, size_t size, void *data)
{
    (void)size;
    (void)data;
    if (*info->dlpi_name) return 0;
    bias = info->dlpi_addr;
    return 1;
}

__attribute__((constructor)) static void setup(void)
{
    real_fsync = dlsym(RTLD_NEXT, "fsync");
    real_fdatasync = dlsym(RTLD_NEXT, "fdatasync");
    const char *path = getenv("TIDEFS_TEST_MEMBER");
    const char *symbol = getenv("TIDEFS_TEST_CLOSE_SYMBOL");
    struct stat dev;
    if (!real_fsync || !real_fdatasync || !path || !symbol ||
        stat(path, &dev) || !S_ISBLK(dev.st_mode) ||
        !dl_iterate_phdr(executable_bias, NULL)) _exit(80);
    member = dev.st_rdev;
    char *end;
    start = strtoull(symbol, &end, 16);
    if (end == symbol || *end != ':') _exit(81);
    span = strtoull(end + 1, &end, 16);
    if (!span || *end) _exit(82);
}

static int fail_close_sync(int fd)
{
    struct stat dev;
    if (fstat(fd, &dev) || !S_ISBLK(dev.st_mode) || dev.st_rdev != member) return 0;
    void *stack[64];
    int count = backtrace(stack, 64);
    for (int i = 0; i < count; ++i) {
        if ((uintptr_t)stack[i] - bias - start >= span) continue;
        int marker = open(getenv("TIDEFS_TEST_CLOSE_MARKER"),
                          O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
        if (marker == -1 && errno == EEXIST) return 0;
        if (marker < 0 || close(marker)) _exit(83);
        errno = EIO;
        return 1;
    }
    return 0;
}

int fsync(int fd) { return fail_close_sync(fd) ? -1 : real_fsync(fd); }
int fdatasync(int fd) { return fail_close_sync(fd) ? -1 : real_fdatasync(fd); }

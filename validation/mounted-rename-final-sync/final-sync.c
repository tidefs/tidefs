/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <execinfo.h>
#include <fcntl.h>
#include <link.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/stat.h>
#include <unistd.h>

struct span { uintptr_t start, size; };
enum { RENAME, POOL_SYNC, FINAL_RETURN, SPANS };
static struct span span[SPANS];
static uintptr_t bias;
static dev_t member;
static int marker;
static _Atomic int injected;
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
    const char *marker_path = getenv("TIDEFS_TEST_MARKER");
    const char *symbols = getenv("TIDEFS_TEST_SYMBOLS");
    struct stat dev;
    if (!real_fsync || !real_fdatasync || !path || !marker_path || !symbols ||
        stat(path, &dev) || !S_ISBLK(dev.st_mode)) _exit(80);
    member = dev.st_rdev;
    marker = open(marker_path, O_WRONLY | O_APPEND | O_CLOEXEC);
    if (marker < 0 || !dl_iterate_phdr(executable_bias, NULL)) _exit(81);
    for (int i = 0; i < SPANS; ++i) {
        char *end;
        span[i].start = strtoull(symbols, &end, 16);
        if (end == symbols || *end != ':') _exit(82);
        symbols = end + 1;
        span[i].size = strtoull(symbols, &end, 16);
        if (end == symbols || !span[i].size || *end != (i == SPANS-1 ? '\0' : ',')) _exit(83);
        symbols = end + 1;
    }
}

static int fail_final(int fd)
{
    if (atomic_load(&injected)) return 0;
    struct stat dev;
    if (fstat(fd, &dev) || !S_ISBLK(dev.st_mode) || dev.st_rdev != member) return 0;
    void *stack[64];
    int count = backtrace(stack, 64);
    unsigned seen = 0;
    for (int i = 0; i < count; ++i) {
        uintptr_t pc = (uintptr_t)stack[i] - bias;
        for (int j = 0; j < SPANS; ++j)
            if (pc - span[j].start < span[j].size) seen |= 1U << j;
    }
    /* The earlier commit can also reach Pool::sync_all. Match the return
       PC of the final call inside the actual VFS rename instead. */
    if (seen != ((1U << RENAME) | (1U << POOL_SYNC) | (1U << FINAL_RETURN)) ||
        atomic_exchange(&injected, 1)) return 0;
    static const char note[] = "INJECTED-RENAME-FINAL-MEMBER-EIO\n";
    if (write(marker, note, sizeof note - 1) != sizeof note - 1) _exit(84);
    errno = EIO;
    return 1;
}

int fsync(int fd) { return fail_final(fd) ? -1 : real_fsync(fd); }
int fdatasync(int fd) { return fail_final(fd) ? -1 : real_fdatasync(fd); }

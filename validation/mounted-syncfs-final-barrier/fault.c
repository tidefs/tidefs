/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <execinfo.h>
#include <fcntl.h>
#include <inttypes.h>
#include <link.h>
#include <linux/fuse.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <unistd.h>

struct span { uintptr_t start, size; };
enum { SYNCFS, POOL_SYNC, FINAL_RETURN, SPANS };
static struct span span[SPANS];
static uintptr_t bias;
static dev_t member, fuse_device;
static int observe, fault;
static int marker;
static _Atomic int injected;
static int (*real_fsync)(int);
static int (*real_fdatasync)(int);
static ssize_t (*real_read)(int, void *, size_t);
static ssize_t (*real_writev)(int, const struct iovec *, int);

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
    real_read = dlsym(RTLD_NEXT, "read");
    real_writev = dlsym(RTLD_NEXT, "writev");
    observe = getenv("TIDEFS_TEST_OBSERVE_FUSE") != NULL;
    const char *marker_path = getenv("TIDEFS_TEST_MARKER");
    const char *symbols = getenv("TIDEFS_TEST_SYMBOLS");
    struct stat dev;
    if (!real_fsync || !real_fdatasync || !real_read || !real_writev || !marker_path) _exit(80);
    marker = open(marker_path, O_WRONLY | O_APPEND | O_CLOEXEC);
    if (marker < 0) _exit(81);
    if (observe) {
        if (stat("/dev/fuse", &dev) || !S_ISCHR(dev.st_mode)) _exit(80);
        fuse_device = dev.st_rdev;
    }
    if (!symbols) return;
    const char *path = getenv("TIDEFS_TEST_MEMBER");
    if (!path || stat(path, &dev) || !S_ISBLK(dev.st_mode)) _exit(80);
    member = dev.st_rdev;
    if (!dl_iterate_phdr(executable_bias, NULL)) _exit(81);
    fault = 1;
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
    if (!fault || atomic_load(&injected)) return 0;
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
       PC of the final call inside the actual VFS syncfs instead. */
    if (seen != ((1U << SYNCFS) | (1U << POOL_SYNC) | (1U << FINAL_RETURN)) ||
        atomic_exchange(&injected, 1)) return 0;
    static const char note[] = "INJECTED-SYNCFS-FINAL-MEMBER-EIO\n";
    if (write(marker, note, sizeof note - 1) != sizeof note - 1) _exit(84);
    errno = EIO;
    return 1;
}

int fsync(int fd) { return fail_final(fd) ? -1 : real_fsync(fd); }
int fdatasync(int fd) { return fail_final(fd) ? -1 : real_fdatasync(fd); }

/* Observe only complete headers on the mounted server's FUSE fd. No file
   payload, hook status or synthetic request is used as a receipt. */
static int is_fuse(int fd)
{
    struct stat dev;
    return !fstat(fd, &dev) && S_ISCHR(dev.st_mode) && dev.st_rdev == fuse_device;
}

static void record(const char *format, uint64_t unique, int value)
{
    char row[128];
    int n = snprintf(row, sizeof row, format, unique, value);
    if (n <= 0 || (size_t)n >= sizeof row || write(marker, row, (size_t)n) != n) _exit(85);
}

ssize_t read(int fd, void *buf, size_t count)
{
    ssize_t n = real_read(fd, buf, count);
    int saved = errno;
    struct fuse_in_header h;
    if (observe && n >= (ssize_t)sizeof h && is_fuse(fd)) {
        memcpy(&h, buf, sizeof h);
        if (h.len != (size_t)n) _exit(86);
        record("FUSE-DEVICE-REQUEST %" PRIu64 " %d\n", h.unique, (int)h.opcode);
    }
    errno = saved;
    return n;
}

ssize_t writev(int fd, const struct iovec *iov, int count)
{
    ssize_t n = real_writev(fd, iov, count);
    int saved = errno;
    struct fuse_out_header h;
    if (observe && n >= (ssize_t)sizeof h && count > 0 && is_fuse(fd)) {
        if (iov[0].iov_len < sizeof h) _exit(87);
        memcpy(&h, iov[0].iov_base, sizeof h);
        if (h.len != (size_t)n) _exit(87);
        if (h.unique) record("FUSE-DEVICE-REPLY %" PRIu64 " %d\n", h.unique, h.error);
    }
    errno = saved;
    return n;
}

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

static dev_t member, fuse_device;
static int observe;
static int marker;
static _Atomic uint64_t active_sync;
static uintptr_t bias, reuse_fn, reuse_size;
static _Atomic int injected;

static int main_address(struct dl_phdr_info *info, size_t size, void *arg)
{
    (void)size;
    (void)arg;
    if (*info->dlpi_name) return 0;
    bias = info->dlpi_addr;
    return 1;
}
static int (*real_fsync)(int);
static int (*real_fdatasync)(int);
static ssize_t (*real_read)(int, void *, size_t);
static ssize_t (*real_writev)(int, const struct iovec *, int);

__attribute__((constructor)) static void setup(void)
{
    real_fsync = dlsym(RTLD_NEXT, "fsync");
    real_fdatasync = dlsym(RTLD_NEXT, "fdatasync");
    real_read = dlsym(RTLD_NEXT, "read");
    real_writev = dlsym(RTLD_NEXT, "writev");
    observe = getenv("TIDEFS_TEST_OBSERVE_FUSE") != NULL;
    const char *marker_path = getenv("TIDEFS_TEST_MARKER");
    struct stat dev;
    if (!real_fsync || !real_fdatasync || !real_read || !real_writev || !marker_path) _exit(80);
    marker = open(marker_path, O_WRONLY | O_APPEND | O_CLOEXEC);
    if (marker < 0) _exit(81);
    if (observe) {
        if (stat("/dev/fuse", &dev) || !S_ISCHR(dev.st_mode)) _exit(80);
        fuse_device = dev.st_rdev;
    }
    const char *path = getenv("TIDEFS_TEST_MEMBER");
    if (!path || stat(path, &dev) || !S_ISBLK(dev.st_mode)) _exit(80);
    member = dev.st_rdev;
    const char *arm = getenv("TIDEFS_TEST_REUSE_PC");
    if (arm && (sscanf(arm, "%" SCNxPTR ":%" SCNxPTR, &reuse_fn, &reuse_size) != 2 ||
                !reuse_size || !dl_iterate_phdr(main_address, NULL))) _exit(88);
}

static void record(const char *format, uint64_t unique, int value);

static int member_sync(int fd, int data_only, int (*sync)(int))
{
    uint64_t unique = atomic_load(&active_sync);
    int result = sync(fd), saved = errno;
    struct stat dev;
    if (unique && !fstat(fd, &dev) && S_ISBLK(dev.st_mode) && dev.st_rdev == member)
        record(data_only ? "SYNCFS-MEMBER-FDATASYNC %" PRIu64 " %d\n" :
                            "SYNCFS-MEMBER-FSYNC %" PRIu64 " %d\n", unique, result);
    errno = saved;
    return result;
}

int fsync(int fd) { return member_sync(fd, 0, real_fsync); }
int fdatasync(int fd) { return member_sync(fd, 1, real_fdatasync); }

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
        if (h.opcode == 50) atomic_store(&active_sync, h.unique);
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
        if (h.unique == atomic_load(&active_sync)) atomic_store(&active_sync, 0);
        if (h.unique) record("FUSE-DEVICE-REPLY %" PRIu64 " %d\n", h.unique, h.error);
    }
    errno = saved;
    return n;
}

ssize_t pread64(int fd, void *buf, size_t count, off64_t offset)
{
    ssize_t (*real)(int, void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pread64");
    if (!real) _exit(89);
    uint64_t unique = atomic_load(&active_sync);
    struct stat dev;
    if (reuse_size && unique && count == 216 && offset == 282624 &&
        !atomic_load(&injected) && !fstat(fd, &dev) && S_ISBLK(dev.st_mode) && dev.st_rdev == member) {
        void *stack[32];
        int n = backtrace(stack, 32);
        for (int i = 1; i < n; ++i) {
            if ((uintptr_t)stack[i] - 1 - bias - reuse_fn >= reuse_size) continue;
            if (atomic_exchange(&injected, 1)) break;
            record("SYNCFS-SELECTOR-READ-EIO %" PRIu64 " %d\n", unique, EIO);
            errno = EIO;
            return -1;
        }
    }
    return real(fd, buf, count, offset);
}

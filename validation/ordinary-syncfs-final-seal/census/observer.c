/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <endian.h>
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <linux/fuse.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <time.h>
#include <unistd.h>

static dev_t member, fuse_device;
static int marker;
static int (*real_fsync)(int);
static int (*real_fdatasync)(int);
static ssize_t (*real_read)(int, void *, size_t);
static ssize_t (*real_writev)(int, const struct iovec *, int);
static ssize_t (*real_pwrite)(int, const void *, size_t, off_t);
static ssize_t (*real_pwrite64)(int, const void *, size_t, off64_t);

__attribute__((constructor)) static void setup(void)
{
    real_fsync = dlsym(RTLD_NEXT, "fsync");
    real_fdatasync = dlsym(RTLD_NEXT, "fdatasync");
    real_read = dlsym(RTLD_NEXT, "read");
    real_writev = dlsym(RTLD_NEXT, "writev");
    real_pwrite = dlsym(RTLD_NEXT, "pwrite");
    real_pwrite64 = dlsym(RTLD_NEXT, "pwrite64");
    const char *path = getenv("TIDEFS_TEST_MEMBER");
    const char *log = getenv("TIDEFS_TEST_MARKER");
    struct stat dev;
    if (!real_fsync || !real_fdatasync || !real_read || !real_writev ||
        !real_pwrite || !real_pwrite64 || !path || !log ||
        stat(path, &dev) || !S_ISBLK(dev.st_mode)) _exit(80);
    member = dev.st_rdev;
    if (stat("/dev/fuse", &dev) || !S_ISCHR(dev.st_mode)) _exit(81);
    fuse_device = dev.st_rdev;
    marker = open(log, O_WRONLY | O_APPEND | O_CLOEXEC);
    if (marker < 0) _exit(82);
}

static uint64_t now(void)
{
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts)) _exit(83);
    return (uint64_t)ts.tv_sec * 1000000000 + ts.tv_nsec;
}

static void record(const char *fmt, ...)
{
    int saved = errno;
    char line[160];
    va_list ap;
    va_start(ap, fmt);
    int n = vsnprintf(line, sizeof line, fmt, ap);
    va_end(ap);
    if (n <= 0 || (size_t)n >= sizeof line || write(marker, line, (size_t)n) != n) _exit(84);
    errno = saved;
}

static int same_device(int fd, mode_t kind, dev_t id)
{
    struct stat dev;
    return !fstat(fd, &dev) && (dev.st_mode & S_IFMT) == kind && dev.st_rdev == id;
}

static int member_sync(int fd, char kind, int (*sync)(int))
{
    uint64_t start = now();
    int result = sync(fd), saved = errno;
    uint64_t done = now();
    if (same_device(fd, S_IFBLK, member))
        record("CENSUS-SYNC %" PRIu64 " %" PRIu64 " %c %d\n", start, done, kind, result);
    errno = saved;
    return result;
}

int fsync(int fd) { return member_sync(fd, 'F', real_fsync); }
int fdatasync(int fd) { return member_sync(fd, 'D', real_fdatasync); }

/* Fixed choice slots for the pinned raw format. Record only the public
   generation and receipt sequence of each write, never its body. */
static void choice(int fd, const void *buf, size_t count, off64_t offset,
                   uint64_t start, uint64_t done, ssize_t result)
{
    if (count != 216 || (offset != 282624 && offset != 286720 && offset != 290816) ||
        !same_device(fd, S_IFBLK, member)) return;
    uint64_t generation, receipt;
    memcpy(&generation, buf, sizeof generation);
    memcpy(&receipt, (const char *)buf + sizeof generation, sizeof receipt);
    record("CENSUS-CHOICE %" PRIu64 " %" PRIu64 " %ld %" PRIu64 " %" PRIu64 " %zd\n",
           start, done, (long)(offset - 282624) / 4096, le64toh(generation), le64toh(receipt), result);
}

ssize_t pwrite(int fd, const void *buf, size_t count, off_t offset)
{
    if (count != 216) return real_pwrite(fd, buf, count, offset);
    uint64_t start = now();
    ssize_t result = real_pwrite(fd, buf, count, offset);
    int saved = errno;
    choice(fd, buf, count, offset, start, now(), result);
    errno = saved;
    return result;
}

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    if (count != 216) return real_pwrite64(fd, buf, count, offset);
    uint64_t start = now();
    ssize_t result = real_pwrite64(fd, buf, count, offset);
    int saved = errno;
    choice(fd, buf, count, offset, start, now(), result);
    errno = saved;
    return result;
}

ssize_t read(int fd, void *buf, size_t count)
{
    ssize_t n = real_read(fd, buf, count);
    int saved = errno;
    struct fuse_in_header h;
    if (n >= (ssize_t)sizeof h && same_device(fd, S_IFCHR, fuse_device)) {
        memcpy(&h, buf, sizeof h);
        if (h.len != (size_t)n) _exit(85);
        uint32_t flags = 0;
        if (h.opcode == FUSE_WRITE) {
            struct fuse_write_in in;
            if ((size_t)n < sizeof h + sizeof in) _exit(85);
            memcpy(&in, (const char *)buf + sizeof h, sizeof in);
            flags = in.write_flags;
        } else if (h.opcode == FUSE_SETATTR) {
            struct fuse_setattr_in in;
            if ((size_t)n < sizeof h + sizeof in) _exit(85);
            memcpy(&in, (const char *)buf + sizeof h, sizeof in);
            flags = in.valid;
        }
        record("CENSUS-REQUEST %" PRIu64 " %" PRIu64 " %u %" PRIu64 " %u\n",
               now(), (uint64_t)h.unique, h.opcode, (uint64_t)h.nodeid, flags);
    }
    errno = saved;
    return n;
}

ssize_t writev(int fd, const struct iovec *iov, int count)
{
    uint64_t start = now();
    ssize_t n = real_writev(fd, iov, count);
    int saved = errno;
    struct fuse_out_header h;
    if (n >= (ssize_t)sizeof h && count > 0 && same_device(fd, S_IFCHR, fuse_device)) {
        if (iov[0].iov_len < sizeof h) _exit(86);
        memcpy(&h, iov[0].iov_base, sizeof h);
        if (h.len != (size_t)n) _exit(86);
        if (h.unique) record("CENSUS-REPLY %" PRIu64 " %" PRIu64 " %d\n",
                             start, (uint64_t)h.unique, h.error);
    }
    errno = saved;
    return n;
}

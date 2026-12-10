// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
/* Private benchmark only. Capture timing and request identity, never payloads. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/fuse.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <sys/uio.h>
#include <time.h>
#include <unistd.h>

struct event {
    uint64_t start, end, unique, inode, caller, length;
    int64_t result;
    uint32_t kind, opcode;
};
enum { REQUEST = 1, REPLY, PREAD, PWRITE, FSYNC, FDATASYNC };
static int sink = -1;
static struct stat member, fuse;
static ssize_t (*real_read)(int, void *, size_t);
static ssize_t (*real_writev)(int, const struct iovec *, int);
static ssize_t (*real_pread64)(int, void *, size_t, off64_t);
static ssize_t (*real_pwrite64)(int, const void *, size_t, off64_t);
static int (*real_fsync)(int);
static int (*real_fdatasync)(int);

__attribute__((constructor)) static void init(void) {
    real_read = dlsym(RTLD_NEXT, "read");
    real_writev = dlsym(RTLD_NEXT, "writev");
    real_pread64 = dlsym(RTLD_NEXT, "pread64");
    real_pwrite64 = dlsym(RTLD_NEXT, "pwrite64");
    real_fsync = dlsym(RTLD_NEXT, "fsync");
    real_fdatasync = dlsym(RTLD_NEXT, "fdatasync");
    const char *path = getenv("TIDEFS_QA_TRACE"), *target = getenv("TIDEFS_QA_MEMBER");
    if (!path) return;
    if (!target || stat(target, &member) || stat("/dev/fuse", &fuse) ||
        !real_read || !real_writev || !real_pread64 || !real_pwrite64 || !real_fsync || !real_fdatasync)
        _exit(191);
    sink = open(path, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC | O_NOFOLLOW, 0600);
    if (sink < 0) _exit(192);
}

static uint64_t now(void) {
    struct timespec t;
    if (clock_gettime(CLOCK_MONOTONIC, &t)) _exit(193);
    return (uint64_t)t.tv_sec * 1000000000 + (uint64_t)t.tv_nsec;
}

static int is_member(int fd) {
    struct stat s;
    return sink >= 0 && !fstat(fd, &s) && s.st_dev == member.st_dev && s.st_ino == member.st_ino;
}

static int is_fuse(int fd) {
    struct stat s;
    return sink >= 0 && !fstat(fd, &s) && S_ISCHR(s.st_mode) && s.st_rdev == fuse.st_rdev;
}

static void emit(struct event e) {
    if (syscall(SYS_write, sink, &e, sizeof e) != sizeof e) _exit(194);
}

ssize_t read(int fd, void *buf, size_t count) {
    ssize_t n = real_read(fd, buf, count);
    int saved = errno;
    if (n >= (ssize_t)sizeof(struct fuse_in_header) && is_fuse(fd)) {
        struct fuse_in_header h;
        memcpy(&h, buf, sizeof h);
        if (h.len == (size_t)n)
            emit((struct event){.end = now(), .unique = h.unique, .inode = h.nodeid,
                                .caller = h.pid, .length = h.len, .result = n,
                                .kind = REQUEST, .opcode = h.opcode});
    }
    errno = saved;
    return n;
}

ssize_t writev(int fd, const struct iovec *iov, int count) {
    int saved = errno;
    int trace = count > 0 && iov[0].iov_len >= sizeof(struct fuse_out_header) && is_fuse(fd);
    struct fuse_out_header h;
    if (trace) memcpy(&h, iov[0].iov_base, sizeof h);
    uint64_t start = trace ? now() : 0;
    errno = saved;
    ssize_t n = real_writev(fd, iov, count);
    saved = errno;
    if (trace)
        emit((struct event){.start = start, .end = now(), .unique = h.unique,
                            .length = h.len, .result = n < 0 ? -saved : h.error,
                            .kind = REPLY});
    errno = saved;
    return n;
}

#define MEDIA(call, kind_, bytes_) do { \
    int saved_ = errno; \
    int trace_ = is_member(fd); \
    uint64_t start_ = trace_ ? now() : 0; \
    errno = saved_; \
    __auto_type result_ = (call); \
    saved_ = errno; \
    if (trace_) emit((struct event){.start = start_, .end = now(), .length = (bytes_), \
                                    .result = result_ < 0 ? -saved_ : result_, .kind = (kind_)}); \
    errno = saved_; \
    return result_; \
} while (0)

ssize_t pread64(int fd, void *buf, size_t n, off64_t offset) {
    MEDIA(real_pread64(fd, buf, n, offset), PREAD, n);
}
ssize_t pwrite64(int fd, const void *buf, size_t n, off64_t offset) {
    MEDIA(real_pwrite64(fd, buf, n, offset), PWRITE, n);
}
int fsync(int fd) { MEDIA(real_fsync(fd), FSYNC, 0); }
int fdatasync(int fd) { MEDIA(real_fdatasync(fd), FDATASYNC, 0); }

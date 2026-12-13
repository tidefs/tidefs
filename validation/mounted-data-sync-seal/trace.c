// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
/* Private benchmark only. Capture timing and request identity, never payloads. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <execinfo.h>
#include <fcntl.h>
#include <linux/fuse.h>
#include <link.h>
#include <stdatomic.h>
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
/* Keep the existing event format unchanged. This optional sidecar contains
 * only load-relative return addresses in the pinned main executable. */
#define FRAMES 48
struct sync_stack {
    uint64_t start, end;
    uint32_t kind, count;
    uint64_t pc[FRAMES];
};
static int stack_sink = -1;
static struct dl_phdr_info main_image;

static int find_main_image(struct dl_phdr_info *info, size_t size, void *data) {
    (void)size;
    (void)data;
    if (*info->dlpi_name) return 0;
    main_image = *info;
    return 1;
}

static void stack_capture(struct sync_stack *row) {
    void *frames[FRAMES];
    int count = backtrace(frames, FRAMES);
    if (count < 2 || count == FRAMES) _exit(195);
    for (int i = 1; i < count; ++i) {
        /* A return address points just after the caller's instruction. */
        uintptr_t pc = (uintptr_t)frames[i] - 1;
        for (int j = 0; j < main_image.dlpi_phnum; ++j) {
            const ElfW(Phdr) *ph = main_image.dlpi_phdr + j;
            uintptr_t start = main_image.dlpi_addr + ph->p_vaddr;
            if (ph->p_type == PT_LOAD && (ph->p_flags & PF_X) && pc >= start && pc - start < ph->p_memsz) {
                row->pc[row->count++] = pc - main_image.dlpi_addr;
                break;
            }
        }
    }
    if (!row->count) _exit(195);
}

/* A disposable causal fixture may hold exactly one member fsync before
 * entering libc. Match both executable PCs, not the ordinal of a sync. */
static const char *hold_arm, *hold_entered, *hold_release;
static uint64_t hold_path_pc, hold_sync_pc;
static atomic_bool held;

static uint64_t hold_pc(const char *variable) {
    const char *text = getenv(variable);
    if (!text || !*text) _exit(196);
    char *end;
    errno = 0;
    uint64_t pc = strtoull(text, &end, 16);
    if (errno || *end || !pc) _exit(196);
    return pc;
}

static void hold_before_sync(const struct sync_stack *row) {
    int path = 0, sync = 0;
    for (uint32_t i = 0; i < row->count; ++i) {
        path |= row->pc[i] == hold_path_pc;
        sync |= row->pc[i] == hold_sync_pc;
    }
    if (!path || !sync || access(hold_arm, F_OK) || atomic_exchange(&held, 1)) return;
    int fd = open(hold_entered, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC | O_NOFOLLOW, 0600);
    if (fd < 0 || close(fd)) _exit(196);
    struct timespec step = {.tv_nsec = 10000000};
    for (int i = 0; i < 3000; ++i) {
        if (!access(hold_release, F_OK)) return;
        nanosleep(&step, NULL);
    }
    _exit(196);
}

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
    const char *stack_path = getenv("TIDEFS_QA_SYNC_STACKS");
    if (stack_path) {
        if (!dl_iterate_phdr(find_main_image, NULL)) _exit(195);
        void *warmup[2];
        if (backtrace(warmup, 2) < 1) _exit(195);
        stack_sink = open(stack_path, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC | O_NOFOLLOW, 0600);
        if (stack_sink < 0) _exit(192);
    }
    hold_arm = getenv("TIDEFS_QA_SYNC_HOLD_ARM");
    if (hold_arm) {
        hold_entered = getenv("TIDEFS_QA_SYNC_HOLD_ENTERED");
        hold_release = getenv("TIDEFS_QA_SYNC_HOLD_RELEASE");
        if (stack_sink < 0 || !hold_entered || !hold_release) _exit(196);
        hold_path_pc = hold_pc("TIDEFS_QA_SYNC_HOLD_PATH_PC");
        hold_sync_pc = hold_pc("TIDEFS_QA_SYNC_HOLD_SYNC_PC");
    }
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
    struct sync_stack stack_; \
    int stack_trace_ = trace_ && stack_sink >= 0 && ((kind_) == FSYNC || (kind_) == FDATASYNC); \
    if (stack_trace_) { \
        stack_ = (struct sync_stack){.kind = (kind_)}; \
        stack_capture(&stack_); \
        if ((kind_) == FSYNC && hold_arm) hold_before_sync(&stack_); \
    } \
    uint64_t start_ = trace_ ? now() : 0; \
    errno = saved_; \
    __auto_type result_ = (call); \
    saved_ = errno; \
    if (trace_) { \
        uint64_t end_ = now(); \
        emit((struct event){.start = start_, .end = end_, .length = (bytes_), \
                            .result = result_ < 0 ? -saved_ : result_, .kind = (kind_)}); \
        if (stack_trace_) { \
            stack_.start = start_; \
            stack_.end = end_; \
            if (syscall(SYS_write, stack_sink, &stack_, sizeof stack_) != sizeof stack_) _exit(194); \
        } \
    } \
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

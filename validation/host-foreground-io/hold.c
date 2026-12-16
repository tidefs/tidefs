// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <linux/fuse.h>
#include <poll.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <unistd.h>

/* Keep the real AF_UNIX backlog small in the saturation fixture, without
 * altering host socket limits or exhausting the client process's FDs. */
int listen(int fd, int backlog) {
    int (*real)(int, int) = dlsym(RTLD_NEXT, "listen");
    if (!real) _exit(190);
    return real(fd, getenv("TIDEFS_TEST_SMALL_ACCEPT_QUEUE") ? 8 : backlog);
}

static int matches_member(int fd, const char *member) {
    if (!member) return 0;
    char link[64], actual[PATH_MAX];
    snprintf(link, sizeof link, "/proc/self/fd/%d", fd);
    ssize_t n = readlink(link, actual, sizeof actual - 1);
    if (n < 0) return 0;
    actual[n] = '\0';
    return !strcmp(member, actual);
}

/* Observe only complete WRITE/FSYNC requests consumed by this owner. */
ssize_t read(int fd, void *buf, size_t count) {
    ssize_t (*real)(int, void *, size_t) = dlsym(RTLD_NEXT, "read");
    if (!real) _exit(191);
    ssize_t n = real(fd, buf, count);
    if (n < (ssize_t)sizeof(struct fuse_in_header)) return n;
    int saved = errno;
    const char *path = getenv("TIDEFS_TEST_SELECTOR_INGRESS");
    if (path) {
        struct fuse_in_header header;
        memcpy(&header, buf, sizeof header);
        if (header.len == (size_t)n && (header.opcode == FUSE_WRITE || header.opcode == FUSE_FSYNC ||
                (header.opcode == FUSE_READ && getenv("TIDEFS_TEST_TRACE_READ_INGRESS")))
            && matches_member(fd, "/dev/fuse")) {
            int log = open(path, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0600);
            if (log < 0 || dprintf(log, "%u %u %llu\n", header.pid, header.opcode,
                                  (unsigned long long)header.nodeid) < 0 || close(log)) _exit(193);
        }
    }
    errno = saved;
    return n;
}

static void wait_gate(const char *ready, const char *release, off64_t offset, size_t count) {
    int gate = open(release, O_RDONLY | O_NONBLOCK | O_CLOEXEC);
    int marker = open(ready, O_WRONLY | O_CREAT | O_EXCL | O_CLOEXEC, 0600);
    if (gate < 0 || marker < 0 ||
        dprintf(marker, "%lld %zu\n", (long long)offset, count) < 0 || close(marker)) _exit(191);
    struct pollfd wait = {.fd = gate, .events = POLLIN};
    int result;
    do { result = poll(&wait, 1, 15000); } while (result < 0 && errno == EINTR);
    char byte;
    if (result != 1 || read(gate, &byte, 1) != 1 || byte != 'g' || close(gate)) _exit(192);
}

/* Hold a syscall without stopping workers that can make independent progress. */
static void stall_member(int fd, off64_t offset, size_t count) {
    static atomic_flag taken = ATOMIC_FLAG_INIT;
    const char *member = getenv("TIDEFS_TEST_STALL_MEMBER");
    const char *arm = getenv("TIDEFS_TEST_STALL_ARM");
    const char *ready = getenv("TIDEFS_TEST_STALL_READY");
    const char *release = getenv("TIDEFS_TEST_STALL_RELEASE");
    if (!member || !arm || !ready || !release || access(arm, F_OK)) return;
    const char *worker = getenv("TIDEFS_TEST_STALL_WORKER");
    if (worker) {
        char name[16];
        if (prctl(PR_GET_NAME, name) || strncmp(worker, name, strlen(worker))) return;
    }

    if (!matches_member(fd, member) || atomic_flag_test_and_set(&taken)) return;

    wait_gate(ready, release, offset, count);
}

/* Hold only the full member barrier on the shared write lane. */
int fsync(int fd) {
    int (*real)(int) = dlsym(RTLD_NEXT, "fsync");
    if (!real) _exit(196);
    const char *selected = getenv("TIDEFS_TEST_STALL_SYNC_AFTER_SELECTOR");
    if (getenv("TIDEFS_TEST_STALL_MEMBER_SYNC") && (!selected || !access(selected, F_OK)))
        stall_member(fd, 0, 0);
    return real(fd);
}

/* The historical provider syncs each selector copy separately. Take the
 * actual next fdatasync on the same thread after its second normal write. */
static _Thread_local off64_t selector_sync_offset;

int fdatasync(int fd) {
    int (*real)(int) = dlsym(RTLD_NEXT, "fdatasync");
    if (!real) _exit(196);
    if (selector_sync_offset) {
        off64_t offset = selector_sync_offset;
        selector_sync_offset = 0;
        if (!matches_member(fd, getenv("TIDEFS_TEST_STALL_MEMBER"))) _exit(202);
        wait_gate(getenv("TIDEFS_TEST_STALL_NEXT_SELECTOR_READY"),
                  getenv("TIDEFS_TEST_STALL_NEXT_SELECTOR_RELEASE"), offset, 0);
    }
    return real(fd);
}

/* Stop one large raw record, not its header or placement receipt. */
ssize_t pread64(int fd, void *buf, size_t count, off64_t offset) {
    ssize_t (*real)(int, void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pread64");
    if (!real) _exit(196);
    const char *body_at = getenv("TIDEFS_TEST_OBSERVE_WRITE_DONE");
    const char *body_reads = getenv("TIDEFS_TEST_OBSERVE_BODY_READS");
    if (body_at && body_reads && count >= 64 * 1024 &&
        matches_member(fd, getenv("TIDEFS_TEST_OBSERVE_WRITE_MEMBER"))) {
        FILE *marker = fopen(body_at, "r");
        if (marker) {
            long long start;
            size_t length;
            int matched = fscanf(marker, "%lld %zu", &start, &length) == 2 &&
                start + 96 == offset && length - 96 == count;
            if (fclose(marker)) _exit(179);
            if (matched) {
                int record = open(body_reads, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0600);
                if (record < 0 || write(record, "r", 1) != 1 || close(record)) _exit(180);
            }
        }
    }
    if (getenv("TIDEFS_TEST_STALL_FRAME") && count >= 64 * 1024) {
        stall_member(fd, offset, count);
    }
    if (getenv("TIDEFS_TEST_STALL_READ")) {
        const char *selected = getenv("TIDEFS_TEST_STALL_RECEIPT");
        if (!selected) {
            if (count >= 128 * 1024) stall_member(fd, offset, count);
        } else if (count <= 4096) {
            FILE *f = fopen(selected, "r");
            if (f) {
                long long position;
                int matched = fscanf(f, "%lld", &position) == 1 && position == offset;
                if (fclose(f)) _exit(199);
                if (matched) stall_member(fd, offset, count);
            }
        }
    }
    ssize_t n = real(fd, buf, count, offset);
    int saved = errno;
    const char *tag = getenv("TIDEFS_TEST_OBSERVE_READ_TAG");
    const char *done = getenv("TIDEFS_TEST_OBSERVE_READ_DONE");
    const char *held = getenv("TIDEFS_TEST_STALL_NEXT_SELECTOR_READY");
    if (n > 0 && tag && done && held && !access(held, F_OK) &&
        matches_member(fd, getenv("TIDEFS_TEST_STALL_MEMBER")) &&
        memmem(buf, (size_t)n, tag, strlen(tag))) {
        char name[16];
        if (!prctl(PR_GET_NAME, name) && !strncmp(name, "tidefs-read-", 12)) {
            int marker = open(done, O_CREAT | O_EXCL | O_WRONLY | O_CLOEXEC, 0600);
            if (marker >= 0 ? close(marker) : errno != EEXIST) _exit(203);
        }
    }
    errno = saved;
    return n;
}

/* Stop the actual delegated append, not the submitting FUSE process. */
ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset) {
    ssize_t (*real)(int, const void *, size_t, off64_t) = dlsym(RTLD_NEXT, "pwrite64");
    if (!real) _exit(195);
    const char *tag = getenv("TIDEFS_TEST_STALL_WRITE_TAG");
    const char *cut = getenv("TIDEFS_TEST_RECEIPT_CUT");
    const char *arm_file = getenv("TIDEFS_TEST_STALL_ARM");
    const char *match = tag ? memmem(buf, count, tag, strlen(tag)) : NULL;
    if (cut && match && arm_file && !access(arm_file, F_OK) &&
        matches_member(fd, getenv("TIDEFS_TEST_STALL_MEMBER"))) {
        /* The receipt payload starts after its 96-byte raw header. A
         * persisted locator followed by the old stop must replay alone. */
        size_t payload_at = (size_t)(match - (const char *)buf);
        if (payload_at < 96 || payload_at >= count) _exit(183);
        size_t boundary = count;
        if (!strcmp(cut, "prefix")) {
            boundary = payload_at - 96;
        } else if (!strcmp(cut, "pair") || !strcmp(cut, "manifest")) {
            const char *parent = memmem(buf, count, "VFSCMAN2", 8);
            if (parent) {
                size_t at = (size_t)(parent - (const char *)buf);
                if (at < 96 || at <= payload_at) _exit(182);
                boundary = at - 96;
                if (!strcmp(cut, "manifest")) {
                    const char *parent_copy = memmem(parent + 8, count - at - 8, "TFSPRC3", 7);
                    if (!parent_copy) _exit(181);
                    boundary = (size_t)(parent_copy - (const char *)buf) - 96;
                }
            } else if (!strcmp(cut, "manifest")) {
                _exit(180);
            }
        } else if (strcmp(cut, "all") || !memmem(buf, count, "VFSCMAN2", 8)) {
            _exit(179);
        }
        if (boundary < 96 || real(fd, buf, boundary, offset) != (ssize_t)boundary || fdatasync(fd)) _exit(184);
        stall_member(fd, offset, boundary);
        /* The owner and provider are both stopped at this cut, never resume. */
        _exit(185);
    }
    const char *selector = getenv("TIDEFS_TEST_STALL_SELECTOR_COPY");
    const int selector_write = selector && count == 80 && (offset == 282624 || offset == 286720) &&
        arm_file && !access(arm_file, F_OK) && matches_member(fd, getenv("TIDEFS_TEST_STALL_MEMBER"));
    const char *selected = getenv("TIDEFS_TEST_OBSERVE_SELECTOR_START");
    if (selected && count == 80 && (offset == 282624 || offset == 286720) &&
        arm_file && !access(arm_file, F_OK) && matches_member(fd, getenv("TIDEFS_TEST_STALL_MEMBER"))) {
        int marker = open(selected, O_CREAT | O_EXCL | O_WRONLY | O_CLOEXEC, 0600);
        if (marker >= 0 ? close(marker) : errno != EEXIST) _exit(197);
    }
    static atomic_uint copies;
    unsigned copy = 0;
    const int sync_hold = getenv("TIDEFS_TEST_STALL_SECOND_SELECTOR_SYNC") != NULL;
    if (selector_write) {
        copy = ++copies;
        if (copy == (unsigned)atoi(selector)) stall_member(fd, offset, count);
        const char *again = getenv("TIDEFS_TEST_STALL_NEXT_SELECTOR_READY");
        const char *next_copy = getenv("TIDEFS_TEST_STALL_NEXT_SELECTOR_COPY");
        if (!sync_hold && again && copy == (next_copy ? (unsigned)atoi(next_copy) : 3))
            wait_gate(again, getenv("TIDEFS_TEST_STALL_NEXT_SELECTOR_RELEASE"), offset, count);
    }
    if (tag ? match != NULL : count >= 4096)
        stall_member(fd, offset, count);
    ssize_t n = real(fd, buf, count, offset);
    if (sync_hold && copy == 2 && n == 80) selector_sync_offset = offset;
    if (copy == 2 && n == 80 && getenv("TIDEFS_TEST_LOSE_FIRST_SELECTOR")) {
        static const char zero[80];
        off64_t first = offset == 282624 ? 286720 : 282624;
        if (real(fd, zero, sizeof zero, first) != sizeof zero) _exit(199);
        fputs("QA_HOST_LOST_FIRST_SELECTOR\n", stderr);
    }
    const char *arm = getenv("TIDEFS_TEST_STALL_ARM");
    const char *done = getenv("TIDEFS_TEST_OBSERVE_WRITE_DONE");
    const char *observe_tag = getenv("TIDEFS_TEST_OBSERVE_WRITE_TAG");
    if (n >= 4096 && (size_t)n == count && arm && done && !access(arm, F_OK) &&
        (!observe_tag || memmem(buf, count, observe_tag, strlen(observe_tag))) &&
        matches_member(fd, getenv("TIDEFS_TEST_OBSERVE_WRITE_MEMBER"))) {
        int marker = open(done, O_CREAT | O_EXCL | O_WRONLY | O_CLOEXEC, 0600);
        if (marker < 0) {
            if (errno != EEXIST) _exit(198);
        } else if (dprintf(marker, "%lld %zu\n", (long long)offset, count) < 0 || close(marker)) {
            _exit(198);
        }
    }
    return n;
}

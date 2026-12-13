// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include <unistd.h>

#define FRAME 4096
#define ARENA 1048576
#define NORMAL_A 282624
#define NORMAL_B 286720
#define WITNESS 290816
/* Canonical root's complete logical-tree reference and level. */
#define LOGICAL 288
#define LOGICAL_SIZE 64

struct sample {
    uint64_t generation, overwrite, witness_start, witness_end, normal_start, normal_end;
};

static _Thread_local int stage, member_fd;
static _Thread_local struct sample row;
static int output = -1;
static ssize_t (*real_pwrite)(int, const void *, size_t, off64_t);
static int (*real_sync)(int);

static uint64_t now(void)
{
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts)) _exit(80);
    return (uint64_t)ts.tv_sec * 1000000000 + ts.tv_nsec;
}

static uint64_t word(const void *p, size_t offset)
{
    const unsigned char *b = p;
    uint64_t n = 0;
    for (int i = 7; i >= 0; --i) n = (n << 8) | b[offset + i];
    return n;
}

__attribute__((constructor)) static void start(void)
{
    real_pwrite = dlsym(RTLD_NEXT, "pwrite64");
    real_sync = dlsym(RTLD_NEXT, "fdatasync");
    const char *path = getenv("TIDEFS_ARENA_BARRIER_LOG");
    if (!real_pwrite || !real_sync || !path) _exit(81);
    output = open(path, O_WRONLY | O_CLOEXEC | O_CREAT | O_EXCL, 0600);
    if (output < 0) _exit(82);
}

/* The benchmark has exactly two logical rows in its live leaf. Keep this
 * classifier scoped to that fixture instead of guessing at other layouts. */
static uint64_t changed_rows(int fd, const unsigned char *old, const unsigned char *next)
{
    if (!memcmp(old + LOGICAL, next + LOGICAL, LOGICAL_SIZE)) return 0;
    unsigned char a[FRAME], b[FRAME];
    const unsigned char header[] = {1, 0, 1, 0, 0, 0, 2, 0};
    if (pread64(fd, a, FRAME, ARENA + word(old, LOGICAL) * FRAME) != FRAME ||
        pread64(fd, b, FRAME, ARENA + word(next, LOGICAL) * FRAME) != FRAME ||
        memcmp(a + 64, header, sizeof header) || memcmp(b + 64, header, sizeof header)) _exit(88);
    uint64_t count = 0;
    for (size_t offset = 128; offset < 128 + 2 * 88; offset += 88) {
        if (memcmp(a + offset, b + offset, 24)) _exit(89);
        if (memcmp(a + offset + 24, b + offset + 24, 64)) ++count;
    }
    if (!count) _exit(90);
    return count;
}

static void classify(int fd, const void *buf)
{
    unsigned char prior[FRAME], old[FRAME], next[FRAME];
    if (pread64(fd, prior, FRAME, NORMAL_A) != FRAME || memcmp(prior, "TIDERNG1", 8) ||
        word(buf, 40) != word(prior, 40) + 1 ||
        pread64(fd, old, FRAME, ARENA + word(prior, 48) * FRAME) != FRAME ||
        pread64(fd, next, FRAME, ARENA + word(buf, 48) * FRAME) != FRAME ||
        memcmp(old + 64, "TIDAROT1", 8) || memcmp(next + 64, "TIDAROT1", 8)) _exit(83);
    row = (struct sample){ .generation = word(buf, 40),
                           .overwrite = changed_rows(fd, old, next) };
}

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    ssize_t result = real_pwrite(fd, buf, count, offset);
    if (result != FRAME || count != FRAME || memcmp(buf, "TIDERNG1", 8)) return result;
    if (offset == WITNESS) {
        if (stage) _exit(84);
        classify(fd, buf);
        stage = 1;
        member_fd = fd;
    } else if (stage && fd == member_fd && (offset == NORMAL_A || offset == NORMAL_B)) {
        if (word(buf, 40) != row.generation || (stage != 2 && stage != 3)) _exit(85);
        ++stage;
    }
    return result;
}

int fdatasync(int fd)
{
    if (!stage || fd != member_fd) return real_sync(fd);
    if (stage != 1 && stage != 4) _exit(86);
    uint64_t begin = now();
    int result = real_sync(fd);
    uint64_t end = now();
    if (result) return result;
    if (stage == 1) {
        row.witness_start = begin;
        row.witness_end = end;
        stage = 2;
    } else {
        row.normal_start = begin;
        row.normal_end = end;
        if (write(output, &row, sizeof row) != sizeof row) _exit(87);
        stage = 0;
    }
    return result;
}

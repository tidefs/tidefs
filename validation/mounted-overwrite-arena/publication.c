// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
/* Diagnostic only: time the singleton publisher without changing its code. */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/prctl.h>
#include <time.h>
#include <unistd.h>

#define FRAME 4096
#define NORMAL_A 282624
#define NORMAL_B 286720
#define WITNESS 290816
#define ARENA 1048576
#define DATA 68157440
#define GRAIN 131072

struct sample {
    uint64_t generation, begin, witness_begin, witness_end;
    uint64_t normal_begin, normal_end, last_read;
    uint64_t prior_pages, prior_writes, prepared_pages, prepared_grains;
    uint64_t pread_ns, pwrite_ns;
};

static _Thread_local struct sample row;
static _Thread_local int publisher, stage, final_reads;
static int output = -1;
static ssize_t (*real_pread)(int, void *, size_t, off64_t);
static ssize_t (*real_pwrite)(int, const void *, size_t, off64_t);
static int (*real_sync)(int);

static uint64_t now(void)
{
    struct timespec ts;
    if (clock_gettime(CLOCK_MONOTONIC, &ts)) _exit(80);
    return (uint64_t)ts.tv_sec * 1000000000 + ts.tv_nsec;
}

static int is_publisher(void)
{
    if (!publisher) {
        char name[16] = {0};
        if (prctl(PR_GET_NAME, name)) _exit(81);
        publisher = !strcmp(name, "arena-publish") ? 1 : -1;
    }
    return publisher == 1;
}

static int selector(off64_t offset)
{
    return offset == NORMAL_A || offset == NORMAL_B || offset == WITNESS;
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
    real_pread = dlsym(RTLD_NEXT, "pread64");
    real_pwrite = dlsym(RTLD_NEXT, "pwrite64");
    real_sync = dlsym(RTLD_NEXT, "fdatasync");
    const char *path = getenv("TIDEFS_ARENA_BARRIER_LOG");
    if (!real_pread || !real_pwrite || !real_sync || !path) _exit(82);
    output = open(path, O_WRONLY | O_CLOEXEC | O_CREAT | O_EXCL, 0600);
    if (output < 0) _exit(83);
}

ssize_t pread64(int fd, void *buf, size_t count, off64_t offset)
{
    if (!is_publisher()) return real_pread(fd, buf, count, offset);
    uint64_t begin = now();
    ssize_t result = real_pread(fd, buf, count, offset);
    uint64_t end = now();
    if (result != (ssize_t)count) _exit(84);
    if (!row.begin) row.begin = begin;
    row.pread_ns += end - begin;
    if (stage == 0 && offset >= ARENA && offset < DATA && count == FRAME) ++row.prior_pages;
    if (stage == 2 && offset >= ARENA && offset < DATA && count == FRAME) ++row.prepared_pages;
    if (stage == 2 && offset >= DATA && count == GRAIN) ++row.prepared_grains;
    if (stage == 4) {
        if (!selector(offset) || count != FRAME || word(buf, 40) != row.generation) _exit(85);
        if (++final_reads == 3) {
            row.last_read = end;
            if (write(output, &row, sizeof row) != sizeof row) _exit(86);
            row = (struct sample){0};
            stage = final_reads = 0;
        }
    }
    return result;
}

ssize_t pwrite64(int fd, const void *buf, size_t count, off64_t offset)
{
    if (!is_publisher()) return real_pwrite(fd, buf, count, offset);
    uint64_t begin = now();
    ssize_t result = real_pwrite(fd, buf, count, offset);
    if (result != FRAME || count != FRAME) _exit(87);
    if (!row.begin) row.begin = begin;
    row.pwrite_ns += now() - begin;
    if (offset >= ARENA && offset < DATA && stage == 0) {
        ++row.prior_writes;
    } else if (selector(offset) && !memcmp(buf, "TIDERNG1", 8)) {
        if (offset == WITNESS && stage == 0) {
            row.generation = word(buf, 40);
            stage = 1;
        } else if (offset != WITNESS && (stage == 2 || stage == 3) && word(buf, 40) == row.generation) {
            stage = 3;
        } else _exit(88);
    } else _exit(89);
    return result;
}

int fdatasync(int fd)
{
    if (!is_publisher()) return real_sync(fd);
    uint64_t begin = now();
    int result = real_sync(fd);
    uint64_t end = now();
    if (result) _exit(90);
    if (stage == 1) {
        row.witness_begin = begin;
        row.witness_end = end;
        stage = 2;
    } else if (stage == 3) {
        row.normal_begin = begin;
        row.normal_end = end;
        stage = 4;
    } else _exit(91);
    return result;
}

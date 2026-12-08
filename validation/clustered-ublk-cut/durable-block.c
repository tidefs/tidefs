// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <linux/fs.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <time.h>
#include <unistd.h>

#define BLOCK 4096
#define CAPACITY (64ULL << 20)
#define COUNT 1024
static uint8_t bytes[BLOCK] __attribute__((aligned(BLOCK)));
static uint8_t actual[BLOCK] __attribute__((aligned(BLOCK)));
static uint64_t latency[COUNT];
static void fail(const char *msg) { perror(msg); exit(1); }
static uint64_t now(void) {
    struct timespec t;
    if (clock_gettime(CLOCK_MONOTONIC_RAW, &t)) fail("clock");
    return (uint64_t)t.tv_sec * 1000000000 + (uint64_t)t.tv_nsec;
}
static int cmp(const void *p, const void *q) {
    uint64_t a = *(const uint64_t *)p, b = *(const uint64_t *)q;
    return (a > b) - (a < b);
}
static off_t pattern(unsigned i) {
    return (off_t)(1U + ((i * 1709U) % 16383U)) * BLOCK;
}
static void fill(unsigned i) {
    uint32_t x = i ^ UINT32_C(0xe38fe55b);
    for (unsigned j = 0; j < BLOCK; ++j) {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        bytes[j] = (uint8_t)x;
    }
}
int main(int argc, char **argv) {
    if (argc != 2) return 2;
    int fd = open(argv[1], O_CLOEXEC | O_RDWR | O_DIRECT | O_DSYNC);
    if (fd < 0) fail("open");
    uint64_t capacity = 0;
    int logical = 0;
    if (ioctl(fd, BLKGETSIZE64, &capacity) || ioctl(fd, BLKSSZGET, &logical)) fail("block ioctl");
    if (capacity != CAPACITY || logical <= 0 || BLOCK % logical) { fprintf(stderr, "wrong block geometry %" PRIu64 "/%d\n", capacity, logical); return 2; }
    uint64_t first = now();
    for (unsigned i = 0; i < COUNT; ++i) {
        fill(i);
        uint64_t t = now();
        ssize_t n = pwrite(fd, bytes, BLOCK, pattern(i));
        latency[i] = now() - t;
        if (n != BLOCK) { fprintf(stderr, "write %u: %zd\n", i, n); fail("pwrite"); }
    }
    if (fdatasync(fd)) fail("fdatasync");
    uint64_t elapsed = now() - first;
    for (unsigned i = 0; i < COUNT; ++i) {
        fill(i);
        ssize_t n = pread(fd, actual, BLOCK, pattern(i));
        if (n != BLOCK) { fprintf(stderr, "read %u block %jd: %zd\n", i, (intmax_t)(pattern(i) / BLOCK), n); fail("pread"); }
        if (memcmp(bytes, actual, BLOCK)) { fprintf(stderr, "readback mismatch %u\n", i); return 1; }
    }
    if (close(fd)) fail("close");
    qsort(latency, COUNT, sizeof(*latency), cmp);
    printf("blocks=%u exact=%u logical=%d elapsed_ns=%" PRIu64 " MiB_s=%.6f p95_us=%.3f\n", COUNT, COUNT, logical, elapsed,
        COUNT * BLOCK * 1e9 / (1048576.0 * (double)elapsed), (double)latency[(95 * COUNT + 99) / 100 - 1] / 1000.0);
}

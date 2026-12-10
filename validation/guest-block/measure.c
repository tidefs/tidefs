/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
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

enum { PAGE = 4096, HOT = 256, PAGES = 2048, OPS = 4096, PERIOD = 16 };
#define CHECK(x) do { if (!(x)) { fprintf(stderr, "%s at line %d: %s\n", #x, __LINE__, strerror(errno)); exit(1); } } while (0)

static unsigned char expected[PAGES][PAGE];
static _Alignas(PAGE) unsigned char page[PAGE];

static uint32_t step(uint32_t x)
{
    x ^= x << 13;
    x ^= x >> 17;
    return x ^ (x << 5);
}

static void content(unsigned block, unsigned sequence)
{
    uint32_t x = 0xffe11b21u ^ ((sequence + 1) * 0x9e3779b9u) ^ block;
    for (unsigned j = 0; j < PAGE; j += sizeof x) {
        x = step(x);
        memcpy(expected[block] + j, &x, sizeof x);
    }
}

static uint64_t now(void)
{
    struct timespec t;
    CHECK(clock_gettime(CLOCK_MONOTONIC_RAW, &t) == 0);
    return (uint64_t)t.tv_sec * 1000000000 + (uint64_t)t.tv_nsec;
}

static void read_exact(int fd, unsigned block)
{
    CHECK(pread(fd, page, PAGE, (off_t)block * PAGE) == PAGE);
    if (memcmp(page, expected[block], PAGE) != 0) {
        fprintf(stderr, "mismatch in logical block %u\n", block);
        exit(1);
    }
}

static void write_exact(int fd, unsigned block)
{
    memcpy(page, expected[block], PAGE);
    CHECK(pwrite(fd, page, PAGE, (off_t)block * PAGE) == PAGE);
}

static unsigned long long stat_flushes(void)
{
    FILE *f = fopen("/sys/class/block/vda/stat", "r");
    CHECK(f);
    unsigned long long completed;
    for (unsigned i = 0; i < 16; ++i)
        CHECK(fscanf(f, "%llu", &completed) == 1);
    CHECK(fclose(f) == 0);
    return completed;
}

static int cmp(const void *x, const void *y)
{
    uint64_t a = *(const uint64_t *)x, b = *(const uint64_t *)y;
    return (a > b) - (a < b);
}

static void report(const char *kind, uint64_t *ns, unsigned n)
{
    qsort(ns, n, sizeof *ns, cmp);
    printf("latency %s count=%u p50_ns=%" PRIu64 " p95_ns=%" PRIu64 " p99_ns=%" PRIu64
           " max_ns=%" PRIu64 "\n", kind, n, ns[(50*n+99)/100-1], ns[(95*n+99)/100-1],
           ns[(99*n+99)/100-1], ns[n-1]);
}

int main(int argc, char **argv)
{
    CHECK(argc == 2);
    const int verify = !strcmp(argv[1], "verify");
    CHECK(verify || !strcmp(argv[1], "measure"));
    const int fd = open("/dev/vda", O_DIRECT | (verify ? O_RDONLY : O_RDWR));
    CHECK(fd >= 0);
    unsigned long long bytes;
    int logical;
    CHECK(ioctl(fd, BLKGETSIZE64, &bytes) == 0 && bytes == (unsigned long long)PAGES * PAGE);
    CHECK(ioctl(fd, BLKSSZGET, &logical) == 0 && logical == PAGE);
    for (unsigned b = 0; b < HOT; ++b) {
        content(b, 0);
        if (!verify)
            write_exact(fd, b);
    }
    if (!verify) {
        CHECK(fsync(fd) == 0);
        for (unsigned b = 0; b < HOT; ++b)
            read_exact(fd, b);
    }
    uint64_t all[OPS], reads[OPS], writes[OPS], flush[OPS/PERIOD];
    unsigned nr = 0, nw = 0, nf = 0;
    uint32_t rand = 0x2d0b32e1;
    unsigned long long before = verify ? 0 : stat_flushes();
    uint64_t start = now();
    for (unsigned i = 0; i < OPS; ++i) {
        unsigned b = (rand = step(rand)) % HOT;
        int write = i % 4 == 0;
        if (write)
            content(b, i + 1);
        if (verify)
            continue;
        uint64_t ts;
        if (write) {
            memcpy(page, expected[b], PAGE);
            ts = now();
            CHECK(pwrite(fd, page, PAGE, (off_t)b * PAGE) == PAGE);
            all[i] = writes[nw++] = now() - ts;
        } else {
            ts = now();
            CHECK(pread(fd, page, PAGE, (off_t)b * PAGE) == PAGE);
            all[i] = reads[nr++] = now() - ts;
            CHECK(memcmp(page, expected[b], PAGE) == 0);
        }
        if ((i + 1) % PERIOD == 0) {
            ts = now();
            CHECK(fsync(fd) == 0);
            flush[nf++] = now() - ts;
        }
    }
    uint64_t elapsed = now() - start;
    if (!verify) {
        printf("batch ops=%u elapsed_ns=%" PRIu64 " Linux_flushes=%llu\n",
               OPS, elapsed, stat_flushes() - before);
        report("data", all, OPS);
        report("write", writes, nw);
        report("read", reads, nr);
        report("flush", flush, nf);
    } else {
        for (unsigned b = 0; b < PAGES; ++b)
            read_exact(fd, b);
        puts("full cold reopen exact (2048 blocks)");
    }
    CHECK(close(fd) == 0);
    return 0;
}

/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <fcntl.h>
#include <linux/fs.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <time.h>
#include <unistd.h>

enum { PAGE = 4096, PAGES = 64 * 1024 * 1024 / PAGE, HOT = 32, WRITES = 12288, ONE_PAGE = 6 };
static unsigned char expected[PAGE] __attribute__((aligned(PAGE)));
static unsigned char actual[PAGE] __attribute__((aligned(PAGE)));
static uint64_t samples[WRITES];
#ifdef MEASURE_PHASES
static uint64_t write_samples[WRITES], sync_samples[WRITES];
#endif

static void fail(const char *what) { perror(what); exit(1); }

static void pattern(unsigned id)
{
    if (!id) { memset(expected, 0, PAGE); return; }
    uint32_t x = 0x4135db97 ^ (0x4ab237bdu * id);
    for (size_t i = 0; i < PAGE; ++i) {
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        expected[i] = (unsigned char)x;
    }
}

static void put(int fd, unsigned page, unsigned id)
{
    pattern(id);
    if (pwrite(fd, expected, PAGE, (off_t)page * PAGE) != PAGE) fail("pwrite");
    if (fdatasync(fd)) fail("fdatasync");
}

static void check(int fd, unsigned page, unsigned id)
{
    pattern(id);
    if (pread(fd, actual, PAGE, (off_t)page * PAGE) != PAGE) fail("pread");
    if (memcmp(expected, actual, PAGE)) {
        fprintf(stderr, "wrong page %u, expected pattern %u\n", page, id);
        exit(1);
    }
}

static uint64_t now(void)
{
    struct timespec time;
    if (clock_gettime(CLOCK_MONOTONIC, &time)) fail("clock_gettime");
    return (uint64_t)time.tv_sec * 1000000000 + time.tv_nsec;
}

static int compare(const void *a, const void *b)
{
    uint64_t x = *(const uint64_t *)a, y = *(const uint64_t *)b;
    return (x > y) - (x < y);
}

#ifdef MEASURE_PHASES
static void measure_put(int fd, unsigned i)
{
    pattern(2 + HOT + i);
    uint64_t start = now();
    if (pwrite(fd, expected, PAGE, (off_t)(i % HOT) * PAGE) != PAGE) fail("pwrite");
    uint64_t written = now();
    if (fdatasync(fd)) fail("fdatasync");
    uint64_t end = now();
    write_samples[i] = written - start;
    sync_samples[i] = end - written;
}

static void print_phases(unsigned count)
{
    uint64_t writes = 0, syncs = 0;
    for (unsigned i = 0; i < count; ++i) {
        writes += write_samples[i];
        syncs += sync_samples[i];
    }
    qsort(write_samples, count, sizeof(write_samples[0]), compare);
    qsort(sync_samples, count, sizeof(sync_samples[0]), compare);
    unsigned tail = (count * 95 + 99) / 100 - 1;
    printf("M2:mirror-write-phases %u %llu %llu %llu %llu\n", count,
           (unsigned long long)writes, (unsigned long long)syncs,
           (unsigned long long)write_samples[tail], (unsigned long long)sync_samples[tail]);
}
#endif

int main(int argc, char **argv)
{
    if (argc != 4) return 2;
    const char *verb = argv[1];
    unsigned count = !strcmp(argv[3], "sustained") ? WRITES : !strcmp(argv[3], "smoke") ? 64 : 0;
    int verifying = !strcmp(verb, "seed-check") || !strcmp(verb, "check")
        || !strcmp(verb, "check-one");
    if (!count) return 2;
    int fd = open(argv[2], (verifying ? O_RDONLY : O_RDWR) | O_DIRECT | O_CLOEXEC);
    uint64_t bytes;
    if (fd < 0 || ioctl(fd, BLKGETSIZE64, &bytes)) fail("open/BLKGETSIZE64");
    if (bytes != (uint64_t)PAGE * PAGES) return 2;

    if (!strcmp(verb, "seed")) {
        put(fd, PAGES - 1, 1);
        for (unsigned page = 0; page < HOT; ++page) put(fd, page, 2 + page);
    } else if (!strcmp(verb, "write-one")) {
        put(fd, ONE_PAGE, 2 + HOT);
        puts("M2:mirror-one-acknowledged");
        if (fflush(stdout)) fail("fflush");
        /* Hold the same descriptor until the host cuts the guest. */
        for (;;) pause();
    } else if (!strcmp(verb, "write")) {
        uint64_t start = now();
        for (unsigned i = 0; i < count; ++i) {
            uint64_t begin = now();
#ifdef MEASURE_PHASES
            measure_put(fd, i);
#else
            put(fd, i % HOT, 2 + HOT + i);
#endif
            samples[i] = now() - begin;
        }
        uint64_t elapsed = now() - start;
        qsort(samples, count, sizeof(samples[0]), compare);
#ifdef MEASURE_PHASES
        print_phases(count);
#endif
        printf("M2:mirror-durable-writes %u %llu %llu\n", count, (unsigned long long)elapsed,
               (unsigned long long)samples[(count * 95 + 99) / 100 - 1]);
        if (fflush(stdout)) fail("fflush");
        /* Hold the original descriptor through the VM cut. */
        for (;;) pause();
    } else if (verifying) {
        unsigned first = !strcmp(verb, "check") ? 2 + count : 2;
        int one = !strcmp(verb, "check-one");
        for (unsigned page = 0; page < PAGES; ++page) {
            unsigned id = page < HOT ? first + page : page == PAGES - 1 ? 1 : 0;
            check(fd, page, one && page == ONE_PAGE ? 2 + HOT : id);
        }
        printf("M2:mirror-%s-exact pages=%u\n", verb, PAGES);
    } else {
        return 2;
    }
    if (close(fd)) fail("close");
    return 0;
}

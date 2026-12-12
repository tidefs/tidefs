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

enum { PAGE = 4096, PAGES = 64 * 1024 * 1024 / PAGE, HOT = 32, WRITES = 12288 };
static unsigned char expected[PAGE] __attribute__((aligned(PAGE)));
static unsigned char actual[PAGE] __attribute__((aligned(PAGE)));
static uint64_t samples[WRITES];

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

int main(int argc, char **argv)
{
    if (argc != 4) return 2;
    const char *verb = argv[1];
    unsigned count = !strcmp(argv[3], "sustained") ? WRITES : !strcmp(argv[3], "smoke") ? 64 : 0;
    int verifying = !strcmp(verb, "seed-check") || !strcmp(verb, "check");
    if (!count) return 2;
    int fd = open(argv[2], (verifying ? O_RDONLY : O_RDWR) | O_DIRECT | O_CLOEXEC);
    uint64_t bytes;
    if (fd < 0 || ioctl(fd, BLKGETSIZE64, &bytes)) fail("open/BLKGETSIZE64");
    if (bytes != (uint64_t)PAGE * PAGES) return 2;

    if (!strcmp(verb, "seed")) {
        put(fd, PAGES - 1, 1);
        for (unsigned page = 0; page < HOT; ++page) put(fd, page, 2 + page);
    } else if (!strcmp(verb, "write")) {
        uint64_t start = now();
        for (unsigned i = 0; i < count; ++i) {
            uint64_t begin = now();
            put(fd, i % HOT, 2 + HOT + i);
            samples[i] = now() - begin;
        }
        uint64_t elapsed = now() - start;
        qsort(samples, count, sizeof(samples[0]), compare);
        printf("M2:mirror-durable-writes %u %llu %llu\n", count, (unsigned long long)elapsed,
               (unsigned long long)samples[(count * 95 + 99) / 100 - 1]);
        if (fflush(stdout)) fail("fflush");
        /* Hold the original descriptor through the VM cut. */
        for (;;) pause();
    } else if (verifying) {
        unsigned first = !strcmp(verb, "seed-check") ? 2 : 2 + count;
        for (unsigned page = 0; page < PAGES; ++page)
            check(fd, page, page < HOT ? first + page : page == PAGES - 1 ? 1 : 0);
        printf("M2:mirror-%s-exact pages=%u\n", verb, PAGES);
    } else {
        return 2;
    }
    if (close(fd)) fail("close");
    return 0;
}

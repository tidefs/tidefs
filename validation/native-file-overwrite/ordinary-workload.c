/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _POSIX_C_SOURCE 200809L
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

#define BLOCK 512u
#define FILE_SIZE (8u * BLOCK)
#define WRITES 96u

#define CHECK(e) do { \
    if (!(e)) { \
        fprintf(stderr, "%s at line %d (errno=%d: %s)\n", #e, __LINE__, errno, strerror(errno)); \
        exit(1); \
    } \
} while (0)

static void pattern(unsigned char *dst, size_t count, unsigned step)
{
    uint32_t state = UINT32_C(0xac127ccb) ^ step;
    for (size_t i = 0; i < count; ++i) {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        dst[i] = (unsigned char)state;
    }
}

static size_t offset(unsigned step)
{
    /* Preserve two untouched sectors across all checkpoints. */
    return ((step - 1) % 6) * BLOCK;
}

static uint64_t now(void)
{
    struct timespec ts;
    CHECK(clock_gettime(CLOCK_MONOTONIC, &ts) == 0);
    return (uint64_t)ts.tv_sec * UINT64_C(1000000000) + (uint64_t)ts.tv_nsec;
}

static int cmp(const void *p, const void *q)
{
    uint64_t a = *(const uint64_t *)p, b = *(const uint64_t *)q;
    return (a > b) - (a < b);
}

static void diskstats(const char *label)
{
    char line[256];
    FILE *f = fopen("/sys/block/vda/stat", "r");
    CHECK(f && fgets(line, sizeof(line), f) && strchr(line, '\n') && fclose(f) == 0);
    printf("NFW:lower-%s %s", label, line);
}

int main(int argc, char **argv)
{
    unsigned char want[FILE_SIZE], got[FILE_SIZE], patch[WRITES][BLOCK];
    uint64_t durations[WRITES];
    struct stat attr;
    int fd;

    CHECK(argc == 3);
    pattern(want, sizeof(want), 0);
    if (!strcmp(argv[1], "seed")) {
        fd = open(argv[2], O_WRONLY | O_CREAT | O_EXCL, 0600);
        CHECK(fd >= 0);
        CHECK(write(fd, want, sizeof(want)) == sizeof(want));
        CHECK(fsync(fd) == 0);
    } else if (!strcmp(argv[1], "verify")) {
        fd = open(argv[2], O_RDONLY);
        CHECK(fd >= 0);
        for (unsigned step = 1; step <= WRITES; ++step)
            pattern(want + offset(step), BLOCK, step);
        CHECK(pread(fd, got, sizeof(got), 0) == sizeof(got));
        CHECK(memcmp(got, want, sizeof(want)) == 0);
        CHECK(fstat(fd, &attr) == 0 && attr.st_size == FILE_SIZE);
    } else {
        CHECK(!strcmp(argv[1], "overwrite"));
        fd = open(argv[2], O_RDWR | O_DSYNC);
        CHECK(fd >= 0);
        CHECK(pread(fd, got, sizeof(got), 0) == sizeof(got));
        CHECK(memcmp(got, want, sizeof(want)) == 0);
        for (unsigned step = 1; step <= WRITES; ++step)
            pattern(patch[step - 1], BLOCK, step);
        diskstats("before");
        uint64_t start = now();
        for (unsigned step = 1; step <= WRITES; ++step) {
            uint64_t one = now();
            if (pwrite(fd, patch[step - 1], BLOCK, (off_t)offset(step)) != BLOCK || fdatasync(fd)) {
                fprintf(stderr, "durable overwrite %u of %u failed: %s\n", step, WRITES, strerror(errno));
                return 1;
            }
            durations[step - 1] = now() - one;
        }
        uint64_t elapsed = now() - start;
        diskstats("after");
        qsort(durations, WRITES, sizeof(durations[0]), cmp);
        printf("NFW:elapsed-ns=%" PRIu64 " p95-ns=%" PRIu64 " writes=%u bytes=%u\n",
               elapsed, durations[(95u * WRITES + 99u) / 100u - 1u], WRITES, WRITES * BLOCK);
    }
    CHECK(close(fd) == 0);
    return 0;
}

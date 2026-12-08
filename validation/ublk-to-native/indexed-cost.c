/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <linux/fs.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/wait.h>
#include <time.h>
#include <unistd.h>

#define BLOCK 4096
#define CAPACITY (8 * 1024 * 1024)
#define CROSS 31
#define TRIALS 48
static unsigned char expected[BLOCK] __attribute__((aligned(BLOCK)));
static unsigned char actual[BLOCK] __attribute__((aligned(BLOCK)));

static void fail(const char *msg)
{
    perror(msg);
    exit(1);
}

static uint64_t stamp(void)
{
    struct timespec t;
    if (clock_gettime(CLOCK_MONOTONIC_RAW, &t)) fail("clock_gettime");
    return (uint64_t)t.tv_sec * 1000000000 + (uint64_t)t.tv_nsec;
}

static int cmp(const void *p, const void *q)
{
    uint64_t a = *(const uint64_t *)p, b = *(const uint64_t *)q;
    return (a > b) - (a < b);
}

static void put(int fd, unsigned block, unsigned char pattern)
{
    memset(expected, pattern, sizeof(expected));
    if (pwrite(fd, expected, BLOCK, (off_t)block * BLOCK) != BLOCK) fail("pwrite");
}

static void verify(int fd, unsigned blocks, unsigned char cross)
{
    // Check the whole logical volume, including holes beyond the last row.
    for (unsigned i = 0; i < CAPACITY / BLOCK; ++i) {
        unsigned char byte = 0;
        if (i == CROSS) byte = cross;
        else if (i % 4 == 0 && i / 4 < blocks) byte = 1 + (i / 4) % 253;
        memset(expected, byte, sizeof(expected));
        if (pread(fd, actual, BLOCK, (off_t)i * BLOCK) != BLOCK) fail("pread");
        if (memcmp(expected, actual, BLOCK)) {
            fprintf(stderr, "indexed-cost: bad block %u (expected %u)\n", i, byte);
            exit(1);
        }
    }
}

static int checkpoint(char **cmd)
{
    uint64_t start = stamp();
    pid_t pid = fork();
    if (pid < 0) fail("checkpoint fork");
    if (pid == 0) {
        execvp(*cmd, cmd);
        fail("checkpoint exec");
    }
    int status;
    while (waitpid(pid, &status, 0) < 0) {
        if (errno != EINTR) fail("checkpoint wait");
    }
    if (!WIFEXITED(status) || WEXITSTATUS(status)) return 1;
    printf("M3B:checkpoint elapsed_ns=%" PRIu64 "\n", stamp() - start);
    return 0;
}

static void trace_mark(int fd, const char *label)
{
    size_t n = strlen(label);
    if (fd >= 0 && write(fd, label, n) != (ssize_t)n) fail("trace marker");
}

static int expect_io_error(const char *mode, const char *path)
{
    int fd = open(path, O_RDWR | O_DIRECT | O_CLOEXEC);
    if (fd < 0) fail("fault open");
    ssize_t result = !strcmp(mode, "reject-flush") ? fdatasync(fd) :
        pread(fd, actual, BLOCK, 0);
    if (result != -1 || errno != EIO) fail("expected EIO");
    if (close(fd)) fail("fault close");
    return 0;
}

int main(int argc, char **argv)
{
    if (argc >= 3 && !strcmp(argv[1], "checkpoint")) return checkpoint(argv + 2);
    if (argc == 3 && (!strcmp(argv[1], "reject-flush") || !strcmp(argv[1], "reject-read")))
        return expect_io_error(argv[1], argv[2]);
    if (argc == 3 && !strcmp(argv[1], "reject-nonexclusive-checkpoint")) {
        int fd = open(argv[2], O_RDWR | O_CLOEXEC);
        if (fd < 0) fail("checkpoint open");
        if (ioctl(fd, _IO(0x7f, 0x22), 0UL) != -1 || errno != EBUSY)
            fail("nonexclusive checkpoint must fail with EBUSY");
        if (close(fd)) fail("checkpoint close");
        puts("M3B:checkpoint-nonexclusive-refused");
        return 0;
    }
    int trace = -1;
    if (argc == 5 && !strcmp(argv[1], "measure")) {
        trace = open(argv[4], O_WRONLY | O_CLOEXEC);
        if (trace < 0) fail("open trace marker");
    } else if (argc != 4) {
        return 2;
    }
    unsigned blocks = !strcmp(argv[3], "small") ? 80 : !strcmp(argv[3], "large") ? 240 : 0;
    if (!blocks) return 2;
    int seed = !strcmp(argv[1], "seed"), measure = !strcmp(argv[1], "measure");
    if (!seed && !measure && strcmp(argv[1], "verify")) return 2;
    int fd = open(argv[2], (seed || measure ? O_RDWR : O_RDONLY) | O_DIRECT | O_CLOEXEC |
                           (measure ? O_DSYNC : 0));
    if (fd < 0) fail("open");
    uint64_t bytes;
    int logical;
    if (ioctl(fd, BLKGETSIZE64, &bytes) || ioctl(fd, BLKSSZGET, &logical)) fail("geometry");
    if (bytes != CAPACITY || logical <= 0 || BLOCK % logical) return 2;
    if (seed) {
        put(fd, CROSS, 0x80);
        for (unsigned i = 0; i < blocks; ++i) put(fd, i * 4, 1 + i % 253);
        if (fdatasync(fd)) fail("seed fdatasync");
        verify(fd, blocks, 0x80);
    } else if (measure) {
        trace_mark(trace, "tidefs-timed-writes");
        uint64_t latency[TRIALS], start = stamp();
        for (unsigned i = 0; i < TRIALS; ++i) {
            uint64_t before = stamp();
            // Same two existing chunks on every iteration, never an idempotent write.
            put(fd, CROSS, (unsigned char)(0x81 + i));
            latency[i] = stamp() - before;
        }
        trace_mark(trace, "tidefs-final-fdatasync");
        if (fdatasync(fd)) fail("timed fdatasync");
        trace_mark(trace, "tidefs-ack");
        uint64_t elapsed = stamp() - start;
        qsort(latency, TRIALS, sizeof(*latency), cmp);
        printf("M3B:write-cost seeds=%u operations=%d elapsed_ns=%" PRIu64 " p95_ns=%" PRIu64 "\n",
               blocks, TRIALS, elapsed, latency[(95 * TRIALS + 99) / 100 - 1]);
    } else {
        verify(fd, blocks, 0x80 + TRIALS);
        printf("M3B:write-cost-exact seeds=%u blocks=%u\n", blocks, CAPACITY / BLOCK);
    }
    if (trace >= 0 && close(trace)) fail("trace close");
    if (close(fd)) fail("close");
    return 0;
}

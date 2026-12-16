/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <linux/aio_abi.h>
#include <linux/fs.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/syscall.h>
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

static void put_dsync_aio(aio_context_t ctx, int fd, unsigned block, unsigned char pattern)
{
    memset(expected, pattern, sizeof(expected));
    struct iocb cmd = {
        .aio_lio_opcode = IOCB_CMD_PWRITE,
        .aio_fildes = fd,
        .aio_buf = (uintptr_t)expected,
        .aio_nbytes = BLOCK,
        .aio_offset = (off_t)block * BLOCK,
        .aio_data = pattern,
    };
    struct iocb *request = &cmd;
    if (syscall(SYS_io_submit, ctx, 1L, &request) != 1) fail("io_submit");
    struct io_event event;
    long rc;
    do {
        rc = syscall(SYS_io_getevents, ctx, 1L, 1L, &event, NULL);
    } while (rc < 0 && errno == EINTR);
    if (rc != 1) fail("io_getevents");
    if (event.obj != (uintptr_t)&cmd || event.data != pattern || event.res != BLOCK || event.res2) {
        fprintf(stderr, "invalid AIO write completion: %lld %lld\n",
                (long long)event.res, (long long)event.res2);
        exit(1);
    }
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

static int run_command(char **cmd)
{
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
    return !WIFEXITED(status) || WEXITSTATUS(status);
}

static int checkpoint(char **cmd, int split)
{
    char *backing_sync[] = {"busybox", "sync", "-f", "/work", NULL};
    uint64_t start = stamp();
    if (run_command(cmd)) return 1;
    uint64_t command = stamp();
    if (split) {
        if (run_command(backing_sync)) return 1;
        uint64_t end = stamp();
        /* Report only after both boundaries have succeeded. */
        printf("M3B:checkpoint-parts command_ns=%" PRIu64 " backing_sync_ns=%" PRIu64 "\n",
                command - start, end - command);
        printf("M3B:checkpoint elapsed_ns=%" PRIu64 "\n", end - start);
    } else {
        printf("M3B:checkpoint elapsed_ns=%" PRIu64 "\n", command - start);
    }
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
    ssize_t result;
    if (!strcmp(mode, "reject-flush")) result = fdatasync(fd);
    else if (!strcmp(mode, "reject-write")) {
        memset(expected, 0x9a, BLOCK);
        result = pwrite(fd, expected, BLOCK, 770 * BLOCK);
    } else result = pread(fd, actual, BLOCK, 0);
    if (result != -1 || errno != EIO) fail("expected EIO");
    if (close(fd)) fail("fault close");
    return 0;
}

// More than the 55 flat rows, spread across radix leaves. Keep the
// original ublk data, a durable promoted prefix, and one new intent.
static int promotion(const char *mode, const char *path)
{
    const int seed = !strcmp(mode, "promotion-seed");
    const int grow = !strcmp(mode, "promotion-grow");
    const int final = !strcmp(mode, "promotion-final");
    const int verify_seed = !strcmp(mode, "promotion-verify-seed");
    const int verify_grow = !strcmp(mode, "promotion-verify-grown");
    const int verify_final = !strcmp(mode, "promotion-verify-final");
    if (!seed && !grow && !final && !verify_seed && !verify_grow && !verify_final) return 2;
    int fd = open(path, (seed || grow || final ? O_RDWR | O_DSYNC : O_RDONLY) |
                         O_DIRECT | O_CLOEXEC);
    if (fd < 0) fail("promotion open");
    uint64_t bytes;
    if (ioctl(fd, BLKGETSIZE64, &bytes) || bytes != CAPACITY) fail("promotion size");
    if (seed || grow || final) {
        unsigned start = seed ? 0 : grow ? 20 : 80;
        unsigned end = seed ? 20 : grow ? 80 : 81;
        for (unsigned i = start; i < end; i++) put(fd, i * 4, i + 1);
        if (fdatasync(fd)) fail("promotion fdatasync");
    } else {
        unsigned end = verify_seed ? 20 : verify_grow ? 80 : 81;
        for (unsigned b = 0; b < CAPACITY / BLOCK; b++) {
            memset(expected, b % 4 == 0 && b / 4 < end ? b / 4 + 1 : 0, BLOCK);
            if (pread(fd, actual, BLOCK, (off_t)b * BLOCK) != BLOCK ||
                memcmp(expected, actual, BLOCK)) fail("promotion readback");
        }
        printf("M3B:promotion-exact rows=%u blocks=%u\n", end, CAPACITY / BLOCK);
    }
    if (close(fd)) fail("promotion close");
    return 0;
}

/* Put patterns in several ordinary 1 MiB leaves, not only in the first.
 * A multi-block allocation is overwritten in the middle; its retained
 * suffix must read at the original nonzero payload offset. */
/* The bounded rollover still retains every physical birth. It must report
 * exhaustion before this limit on the 64 MiB direct-member fixture. */
#define ORDINARY_FILL_LIMIT 8192
#define ORDINARY_ROLLOVER_WRITES 4096
#define ORDINARY_REUSE_WRITES 12288
#define ORDINARY_FILL_BLOCK 770

static unsigned char ordinary_fill_value(unsigned writes)
{
    return (writes - 1) % 253 + 1;
}

static void diskstats(uint64_t row[17])
{
    FILE *stat = fopen("/sys/class/block/vda/stat", "re");
    if (!stat) fail("open lower disk statistics");
    for (unsigned i = 0; i < 17; i++) {
        if (fscanf(stat, "%" SCNu64, &row[i]) != 1) fail("read lower disk statistics");
    }
    if (fclose(stat)) fail("close lower disk statistics");
}

static int ordinary(const char *mode, const char *path, unsigned acknowledged)
{
    const int seed = !strcmp(mode, "ordinary-seed");
    const int empty = !strcmp(mode, "ordinary-empty");
    const int overwrite = !strcmp(mode, "ordinary-overwrite");
    const int repeat = !strcmp(mode, "ordinary-overwrite-repeat");
    const int repeated = !strcmp(mode, "ordinary-verify-repeated");
    const int written = !strcmp(mode, "ordinary-verify-written") || repeated;
    const int fill = !strcmp(mode, "ordinary-fill");
    const int attributed = !strcmp(mode, "ordinary-attribute");
    const int reuse = attributed || !strcmp(mode, "ordinary-reuse");
    const int cycle = !strcmp(mode, "ordinary-cycle");
    const int rollover = !strcmp(mode, "ordinary-rollover");
    const int rollover_fault = !strcmp(mode, "ordinary-rollover-fault");
    const int retry = !strcmp(mode, "ordinary-retry-full");
    if ((!strcmp(mode, "ordinary-verify-full") || retry || cycle) != (acknowledged != 0)) return 2;
    uint64_t bytes;
    int access = seed ? O_RDWR | O_DSYNC : overwrite || repeat || fill || retry || reuse || rollover || rollover_fault || cycle ? O_RDWR : O_RDONLY;
    int fd = open(path, access | O_DIRECT | O_CLOEXEC);
    if (fd < 0 || ioctl(fd, BLKGETSIZE64, &bytes) || bytes != (empty ? 2 * CAPACITY : CAPACITY))
        fail("ordinary open/size");
    if (seed) {
        unsigned char run[4 * BLOCK] __attribute__((aligned(BLOCK)));
        for (unsigned i = 0; i < 20; i++) put(fd, i * 4, i + 1);
        for (unsigned i = 0; i < 4; i++) memset(run + i * BLOCK, 0x41 + i, BLOCK);
        if (pwrite(fd, run, sizeof(run), 768 * BLOCK) != sizeof(run)) fail("ordinary span");
        put(fd, 769, 0x60);
        put(fd, 2047, 0x73);
        if (fdatasync(fd)) fail("ordinary fdatasync");
    } else if (reuse || rollover || rollover_fault) {
        const unsigned limit = reuse ? ORDINARY_REUSE_WRITES : ORDINARY_ROLLOVER_WRITES;
        static uint64_t latency[ORDINARY_REUSE_WRITES];
        uint64_t begin = stamp(), frontier = begin;
        uint64_t stats[17] = {0};
        if (attributed) diskstats(stats);
        for (unsigned i = 1; i <= limit; i++) {
            uint64_t before = reuse ? stamp() : 0;
            memset(expected, ordinary_fill_value(i), BLOCK);
            ssize_t n = pwrite(fd, expected, BLOCK, (off_t)ORDINARY_FILL_BLOCK * BLOCK);
            if (rollover_fault && i > 1 && n == -1 && errno == EIO) {
                printf("M3B:ordinary-rollover-fault-acked=%u\n", i - 1);
                return close(fd) ? 1 : 0;
            }
            if (n != BLOCK) fail("ordinary rollover write");
            if (fdatasync(fd)) fail("ordinary rollover sync");
            if (reuse) latency[i - 1] = stamp() - before;
            if (attributed && (i % 256 == 0 || i == limit)) {
                uint64_t now = stamp(), current[17];
                diskstats(current);
                printf("M3B:ordinary-window end=%u elapsed_ns=%" PRIu64
                       " read_ios=%" PRIu64 " read_sectors=%" PRIu64
                       " write_ios=%" PRIu64 " write_sectors=%" PRIu64
                       " flushes=%" PRIu64 " flush_ms=%" PRIu64 "\n",
                       i, now - frontier, current[0] - stats[0], current[2] - stats[2],
                       current[4] - stats[4], current[6] - stats[6],
                       current[15] - stats[15], current[16] - stats[16]);
                memcpy(stats, current, sizeof(stats));
                frontier = stamp();
            }
        }
        if (rollover_fault) {
            fputs("ordinary rollover selector fault did not occur\n", stderr);
            return 1;
        }
        if (reuse) {
            uint64_t elapsed = stamp() - begin;
            qsort(latency, limit, sizeof(*latency), cmp);
            printf("M3B:ordinary-timing operations=%u elapsed_ns=%" PRIu64 " p95_ns=%" PRIu64 "\n",
                   limit, elapsed, latency[(95 * limit + 99) / 100 - 1]);
        }
        printf("M3B:ordinary-%s-acked=%u\n", reuse ? "reuse" : "rollover", limit);
    } else if (cycle) {
        for (unsigned i = acknowledged - 512; i < acknowledged; i++) {
            memset(expected, ordinary_fill_value(i + 1), BLOCK);
            ssize_t n = pwrite(fd, expected, BLOCK, (off_t)ORDINARY_FILL_BLOCK * BLOCK);
            if (n != BLOCK) {
                int err = errno;
                fprintf(stderr, "M3B:ordinary-cycle-refused-acked=%u\n", i);
                errno = err;
                fail("ordinary cycle write");
            }
            if (fdatasync(fd)) fail("ordinary cycle sync");
        }
        printf("M3B:ordinary-cycle-acked=%u\n", acknowledged);
    } else if (fill || retry) {
        unsigned start = retry ? acknowledged : 0;
        unsigned stop = retry ? acknowledged + 1 : ORDINARY_FILL_LIMIT;
        for (unsigned i = start; i < stop; i++) {
            uint64_t before[17], after[17];
            diskstats(before);
            memset(expected, ordinary_fill_value(i + 1), BLOCK);
            ssize_t n = pwrite(fd, expected, BLOCK, (off_t)ORDINARY_FILL_BLOCK * BLOCK);
            if (i && n == -1 && errno == ENOSPC) {
                diskstats(after);
                for (unsigned field = 4; field <= 7; field++)
                    if (after[field] != before[field]) fail("unfunded ordinary write changed lower write statistics");
                for (unsigned field = 15; field <= 16; field++)
                    if (after[field] != before[field]) fail("unfunded ordinary write changed lower flush statistics");
                puts("M3B:ordinary-unfunded-no-lower-io");
                if (fdatasync(fd)) fail("ordinary full device flush");
                printf("M3B:ordinary-%s-acked=%u\n", retry ? "retry-full" : "full", i);
                return close(fd) ? 1 : 0;
            }
            if (n != BLOCK) fail("ordinary fill pwrite");
            if (retry) { fputs("ordinary retry unexpectedly wrote data\n", stderr); return 1; }
            if (fdatasync(fd)) fail("ordinary fill sync");
        }
        fputs("ordinary fill reached the workload bound without ENOSPC\n", stderr);
        return 1;
    } else if (overwrite || repeat) {
        put(fd, 770, 0x9a);
        if (fdatasync(fd)) fail("ordinary native fdatasync");
        if (repeat) {
            put(fd, 771, 0x86);
            if (fdatasync(fd)) fail("ordinary second fdatasync");
            put(fd, 1539, 0xcd);
            if (fdatasync(fd)) fail("ordinary other leaf fdatasync");
            put(fd, 770, 0xb7);
            if (fdatasync(fd)) fail("ordinary repeated offset fdatasync");
        }
    } else {
        for (unsigned b = 0; b < bytes / BLOCK; b++) {
            unsigned value = 0;
            if (!empty) {
                if (b % 4 == 0 && b / 4 < 20) value = b / 4 + 1;
                else if (acknowledged && b == ORDINARY_FILL_BLOCK) value = ordinary_fill_value(acknowledged);
                else if (written && b == 770) value = repeated ? 0xb7 : 0x9a;
                else if (repeated && b == 771) value = 0x86;
                else if (repeated && b == 1539) value = 0xcd;
                else if (b >= 768 && b <= 771) value = b == 769 ? 0x60 : 0x41 + b - 768;
                else if (b == 2047) value = 0x73;
            }
            memset(expected, value, BLOCK);
            if (pread(fd, actual, BLOCK, (off_t)b * BLOCK) != BLOCK ||
                memcmp(expected, actual, BLOCK)) fail("ordinary exact readback");
        }
        printf("M3B:ordinary-exact blocks=%llu\n", (unsigned long long)(bytes / BLOCK));
    }
    if (close(fd)) fail("ordinary close");
    return 0;
}

/* 1,024 * 4,032 bytes is exactly 1,008 block sectors. */
#define HEIGHT_BOUNDARY 1008
#define HEIGHT_SEEDS 80
static int height(const char *mode, const char *path)
{
    const int seed = !strcmp(mode, "height-seed");
    const int reject = !strcmp(mode, "height-reject");
    const int grow = !strcmp(mode, "height-grow");
    const int mixed = !strcmp(mode, "height-grow-mixed");
    const int final = !strcmp(mode, "height-final");
    const int stage = !strcmp(mode, "height-verify") ? 1 :
                      !strcmp(mode, "height-verify-grown") ? 2 :
                      !strcmp(mode, "height-verify-final") ? 3 : 0;
    if (!seed && !reject && !grow && !mixed && !final && !stage) return 2;
    int fd = open(path, (stage ? O_RDONLY : O_RDWR | O_DSYNC) | O_DIRECT | O_CLOEXEC);
    if (fd < 0) fail("height open");
    uint64_t bytes;
    if (ioctl(fd, BLKGETSIZE64, &bytes) || bytes != CAPACITY) fail("height size");
    if (seed) {
        for (unsigned i = 0; i < HEIGHT_SEEDS; i++) put(fd, i * 4, i + 1);
        if (fdatasync(fd)) fail("height seed fdatasync");
    } else if (reject) {
        memset(expected, 0xcb, BLOCK);
        if (pwrite(fd, expected, BLOCK, (off_t)HEIGHT_BOUNDARY * BLOCK) != -1 ||
            errno != EOPNOTSUPP) fail("height expected EOPNOTSUPP");
        printf("M3B:native-height-pwrite-refused block=%u\n", HEIGHT_BOUNDARY);
    } else if (grow || mixed || final) {
        if (mixed) put(fd, 0, 0);
        put(fd, HEIGHT_BOUNDARY + (final ? 32 : 0), final ? 0x92 : 0xcb);
        if (fdatasync(fd)) fail("height grown fdatasync");
    } else {
        for (unsigned b = 0; b < CAPACITY / BLOCK; b++) {
            unsigned byte = b % 4 == 0 && b / 4 < HEIGHT_SEEDS ? b / 4 + 1 : 0;
            if (stage >= 2 && b == HEIGHT_BOUNDARY) byte = 0xcb;
            if (stage >= 3 && b == HEIGHT_BOUNDARY + 32) byte = 0x92;
            if (stage >= 2 && b == 0 && getenv("M3B_HEIGHT_MIXED")) byte = 0;
            memset(expected, byte, BLOCK);
            if (pread(fd, actual, BLOCK, (off_t)b * BLOCK) != BLOCK ||
                memcmp(expected, actual, BLOCK)) fail("height readback");
        }
        if (stage == 1)
            printf("M3B:height-exact rows=%u blocks=%u\n", HEIGHT_SEEDS, CAPACITY / BLOCK);
        else
            printf("M3B:height-%s-exact blocks=%u\n", stage == 2 ? "grown" : "final", CAPACITY / BLOCK);
    }
    if (close(fd)) fail("height close");
    return 0;
}

// Keep enough writes low to require an index after removing the isolated
// high branch. Then drop below the flat threshold, and leave one more
// acknowledged zero write for userspace recovery.
static int zero_shape(const char *mode, const char *path)
{
    enum { HIGH = 1500, N = 80, KEEP = 10 };
    int seed = !strcmp(mode, "zero-seed");
    int shrink = !strcmp(mode, "zero-shrink");
    int flatten = !strcmp(mode, "zero-flatten");
    int last = !strcmp(mode, "zero-last");
    int negative = !strcmp(mode, "zero-refusal");
    int retained = !strcmp(mode, "zero-verify-shrunk") ? N :
                   !strcmp(mode, "zero-verify-flat") ? KEEP :
                   !strcmp(mode, "zero-verify-final") ? KEEP - 1 : -1;
    int writing = seed || shrink || flatten || last || negative;
    if (!writing && retained < 0) return 2;
    int fd = open(path, (writing ? O_RDWR | O_DSYNC : O_RDONLY) | O_DIRECT | O_CLOEXEC);
    if (fd < 0) fail("zero test open");
    uint64_t bytes;
    if (ioctl(fd, BLKGETSIZE64, &bytes) || bytes != CAPACITY) fail("zero test size");
    if (seed) {
        for (unsigned i = 0; i < N; i++) put(fd, i * 4, i + 1);
        put(fd, HIGH, 0xbc);
    } else if (negative) {
        memset(expected, 0xbc, BLOCK);
        if (pread(fd, actual, BLOCK, (off_t)HIGH * BLOCK) != BLOCK ||
            memcmp(expected, actual, BLOCK)) fail("zero refusal preimage");
        memset(expected, 0, BLOCK);
        if (pwrite(fd, expected, BLOCK, (off_t)HIGH * BLOCK) != -1 || errno != EOPNOTSUPP)
            fail("zero write must return EOPNOTSUPP");
        if (pread(fd, actual, BLOCK, (off_t)HIGH * BLOCK) != BLOCK || actual[0] != 0xbc)
            fail("zero refusal mutated data");
        puts("M3B:native-zero-pwrite-refused");
    } else if (shrink) {
        put(fd, HIGH, 0);
    } else if (flatten) {
        for (unsigned i = KEEP; i < N; i++) put(fd, i * 4, 0);
    } else if (last) {
        put(fd, (KEEP - 1) * 4, 0);
    } else {
        for (unsigned b = 0; b < CAPACITY / BLOCK; b++) {
            memset(expected, b % 4 == 0 && b / 4 < (unsigned)retained ? b / 4 + 1 : 0, BLOCK);
            if (pread(fd, actual, BLOCK, (off_t)b * BLOCK) != BLOCK ||
                memcmp(expected, actual, BLOCK)) fail("zero test readback");
        }
        printf("M3B:zero-exact writes=%d blocks=%u\n", retained, CAPACITY / BLOCK);
    }
    if (writing && !negative && fdatasync(fd)) fail("zero test fdatasync");
    if (close(fd)) fail("zero test close");
    return 0;
}

static int ordinary_read_sample(const char *mode, const char *path)
{
    enum { SAMPLES = 8192 };
    int fd = open(path, O_RDONLY | O_DIRECT | O_CLOEXEC);
    if (fd < 0) fail("open ordinary block reader");
    if (!strcmp(mode, "ordinary-read-damaged")) {
        memset(actual, 0x5e, BLOCK);
        if (pread(fd, actual, BLOCK, 768 * BLOCK) != -1 || errno != EIO)
            fail("damaged ordinary object did not return EIO");
        memset(expected, 0x5e, BLOCK);
        if (memcmp(expected, actual, BLOCK)) fail("damaged ordinary read copied bytes");
        puts("M3B:ordinary-read-damaged-no-bytes");
    } else {
        static uint64_t latency[SAMPLES];
        for (unsigned multi = 0; multi < 2; multi++) {
            memset(expected, multi ? 0x41 : 1, BLOCK);
            off_t at = multi ? 768 * BLOCK : 0;
            uint64_t begin = stamp();
            for (unsigned i = 0; i < SAMPLES; i++) {
                uint64_t start = stamp();
                if (pread(fd, actual, BLOCK, at) != BLOCK || memcmp(expected, actual, BLOCK))
                    fail("ordinary timed read returned wrong bytes");
                latency[i] = stamp() - start;
            }
            uint64_t elapsed = stamp() - begin;
            qsort(latency, SAMPLES, sizeof(*latency), cmp);
            printf("M3B:ordinary-read-cost multi=%u reads=%u elapsed_ns=%" PRIu64 " p95_ns=%" PRIu64 "\n",
                   multi, SAMPLES, elapsed, latency[(95 * SAMPLES + 99) / 100 - 1]);
        }
    }
    if (close(fd)) fail("close ordinary block reader");
    return 0;
}

/* Split 160 real 64 KiB allocations into eight surviving slices each.
 * Their repeated bodies cost >64 MiB if counted once for every slice. */
static int ordinary_split(const char *mode, const char *path)
{
    enum { GROUPS = 160, PAGES = 16, STRIDE = 32 };
    int seed = !strcmp(mode, "ordinary-split-seed");
    int fd = open(path, (seed ? O_RDWR : O_RDONLY) | O_DIRECT | O_CLOEXEC);
    uint64_t bytes;
    if (fd < 0 || ioctl(fd, BLKGETSIZE64, &bytes) || bytes != 24 * 1024 * 1024)
        fail("ordinary split open/size");
    static unsigned char large[PAGES * BLOCK] __attribute__((aligned(BLOCK)));
    for (unsigned group = 0; group < GROUPS && seed; group++) {
        off_t start = (off_t)group * STRIDE * BLOCK;
        for (unsigned i = 0; i < PAGES; i++)
            memset(large + i * BLOCK, (group + i) % 253 + 1, BLOCK);
        if (pwrite(fd, large, sizeof(large), start) != sizeof(large)) fail("ordinary split large write");
    }
    if (seed) {
        if (fdatasync(fd)) fail("ordinary split first fdatasync");
        for (unsigned group = 0; group < GROUPS; group++)
            for (unsigned i = 1; i < PAGES; i += 2)
                put(fd, group * STRIDE + i, 0xfd);
        if (fdatasync(fd)) fail("ordinary split second fdatasync");
    }
    if (!strcmp(mode, "ordinary-split-damaged")) {
        memset(actual, 0x5e, BLOCK);
        if (pread(fd, actual, BLOCK, (off_t)(GROUPS - 1) * STRIDE * BLOCK) != -1 || errno != EIO)
            fail("damaged split object did not return EIO");
        memset(expected, 0x5e, BLOCK);
        if (memcmp(expected, actual, BLOCK)) fail("damaged split read copied bytes");
        puts("M3B:ordinary-split-live-damaged-no-bytes");
    } else if (!seed) {
        for (unsigned b = 0; b < bytes / BLOCK; b++) {
            unsigned group = b / STRIDE, i = b % STRIDE;
            unsigned value = group >= GROUPS || i >= PAGES ? 0 : i % 2 ? 0xfd : (group + i) % 253 + 1;
            memset(expected, value, BLOCK);
            if (pread(fd, actual, BLOCK, (off_t)b * BLOCK) != BLOCK || memcmp(expected, actual, BLOCK))
                fail("ordinary split exact readback");
        }
        printf("M3B:ordinary-split-exact blocks=%llu\n", (unsigned long long)(bytes / BLOCK));
        if (!strcmp(mode, "ordinary-split-cost")) {
            enum { SAMPLES = 2048 };
            static uint64_t latency[SAMPLES];
            uint64_t begin = stamp();
            for (unsigned n = 0; n < SAMPLES; n++) {
                unsigned group = n * 19 % GROUPS, page = (n / GROUPS % (PAGES / 2)) * 2;
                memset(expected, (group + page) % 253 + 1, BLOCK);
                uint64_t start = stamp();
                if (pread(fd, actual, BLOCK, (off_t)(group * STRIDE + page) * BLOCK) != BLOCK ||
                    memcmp(expected, actual, BLOCK)) fail("ordinary split timed readback");
                latency[n] = stamp() - start;
            }
            uint64_t elapsed = stamp() - begin;
            qsort(latency, SAMPLES, sizeof(*latency), cmp);
            printf("M3B:ordinary-split-cost reads=%u elapsed_ns=%" PRIu64 " p95_ns=%" PRIu64 "\n",
                   SAMPLES, elapsed, latency[(95 * SAMPLES + 99) / 100 - 1]);
        }
    }
    if (close(fd)) fail("ordinary split close");
    return 0;
}

#define RANGE_GROUPS 32
#define RANGE_PAGES 32
#define RANGE_STRIDE 64

static unsigned range_value(unsigned block)
{
    unsigned page = block % RANGE_STRIDE;
    return page >= RANGE_PAGES ? 0 : (block / RANGE_STRIDE * 37 + page) % 253 + 1;
}

static int ordinary_range(const char *mode, const char *path)
{
    enum { SAMPLES = 2048 };
    const int updated = !strcmp(mode, "ordinary-range-wide-update") ||
                        !strcmp(mode, "ordinary-range-verify-updated");
    const int wide = !strcmp(mode, "ordinary-range-wide-seed") ||
                     !strcmp(mode, "ordinary-range-wide-update");
    const int seed = wide || !strcmp(mode, "ordinary-range-seed");
    const int damage = !strcmp(mode, "ordinary-range-damaged");
    int fd = open(path, (seed ? O_RDWR : O_RDONLY) | O_DIRECT | O_CLOEXEC);
    uint64_t bytes;
    if (fd < 0 || ioctl(fd, BLKGETSIZE64, &bytes) || bytes != CAPACITY)
        fail("ordinary range open/size");
    static unsigned char payload[RANGE_PAGES * BLOCK] __attribute__((aligned(BLOCK)));
    static unsigned char result[sizeof(payload)] __attribute__((aligned(BLOCK)));
    if (seed) {
        unsigned width = wide ? RANGE_PAGES : 16;
        unsigned passes = wide ? 8 : 1;
        for (unsigned pass = 0; pass < passes; pass++) {
            for (unsigned group = 0; group < RANGE_GROUPS; group++) {
                for (unsigned i = 0; i < RANGE_PAGES; i++)
                    memset(payload + i * BLOCK,
                           range_value(group * RANGE_STRIDE + i) ^ (passes - 1 - pass) ^
                           (updated ? 0x80 : 0), BLOCK);
                for (unsigned i = 0; i < RANGE_PAGES; i += width) {
                    off_t at = (off_t)(group * RANGE_STRIDE + i) * BLOCK;
                    if (pwrite(fd, payload + i * BLOCK, width * BLOCK, at) != (ssize_t)(width * BLOCK))
                        fail("ordinary range seed write");
                    if (wide && fdatasync(fd)) fail("ordinary wide range sync");
                }
            }
        }
        if (!wide && fdatasync(fd)) fail("ordinary range sync");
    } else if (damage) {
        memset(payload, 0x5e, sizeof(payload));
        memset(result, 0x5e, sizeof(result));
        if (pread(fd, result, sizeof(result), 0) != -1 || errno != EIO)
            fail("ordinary range damage read");
        if (memcmp(result, payload, sizeof(result))) fail("ordinary range damage copied bytes");
        puts("M3B:ordinary-range-damaged-no-bytes");
    } else {
        for (unsigned b = 0; b < CAPACITY / BLOCK; b++) {
            memset(expected, range_value(b) ^ (updated && b % RANGE_STRIDE < RANGE_PAGES ? 0x80 : 0), BLOCK);
            if (pread(fd, actual, BLOCK, (off_t)b * BLOCK) != BLOCK || memcmp(expected, actual, BLOCK))
                fail("ordinary range all blocks");
        }
        puts(updated ? "M3B:ordinary-range-updated-exact blocks=2048" :
                       "M3B:ordinary-range-exact blocks=2048");
        if (!strcmp(mode, "ordinary-range-cost")) {
            static uint64_t latency[SAMPLES];
            for (unsigned pages = 1; pages <= RANGE_PAGES; pages *= RANGE_PAGES) {
                size_t len = pages * BLOCK;
                uint64_t begin = stamp();
                for (unsigned i = 0; i < SAMPLES; i++) {
                    unsigned group = i * 19 % RANGE_GROUPS;
                    unsigned b = group * RANGE_STRIDE + (i / RANGE_GROUPS % 4) * 8;
                    uint64_t start = stamp();
                    if (pread(fd, result, len, (off_t)b * BLOCK) != (ssize_t)len)
                        fail("ordinary range timed read");
                    latency[i] = stamp() - start;
                    for (unsigned j = 0; j < pages; j++)
                        memset(payload + j * BLOCK, range_value(b + j), BLOCK);
                    if (memcmp(result, payload, len)) fail("ordinary range timed bytes");
                }
                uint64_t elapsed = stamp() - begin;
                qsort(latency, SAMPLES, sizeof(*latency), cmp);
                printf("M3B:ordinary-range-cost pages=%u reads=%u elapsed_ns=%" PRIu64 " p95_ns=%" PRIu64 "\n",
                       pages, SAMPLES, elapsed, latency[(95 * SAMPLES + 99) / 100 - 1]);
            }
        }
    }
    if (close(fd)) fail("ordinary range close");
    return 0;
}

/* Four allocations and intervening holes in one 128 KiB request. The
 * fourth object extends past the request, across an immutable map leaf. */
static int ordinary_scatter(const char *mode, const char *path)
{
    enum { SAMPLES = 2048, GROUPS = 7, LEAF = 256, PAGES = 32 };
    const unsigned offsets[] = {0, 7, 18, 30};
    const int seed = !strcmp(mode, "ordinary-scatter-seed");
    const int damage = !strcmp(mode, "ordinary-scatter-damaged");
    uint64_t latency[SAMPLES];
    static unsigned char payload[PAGES * BLOCK] __attribute__((aligned(BLOCK)));
    static unsigned char result[sizeof(payload)] __attribute__((aligned(BLOCK)));
    int fd = open(path, (seed ? O_RDWR : O_RDONLY) | O_DIRECT | O_CLOEXEC);
    uint64_t bytes;
    if (fd < 0 || ioctl(fd, BLKGETSIZE64, &bytes) || bytes != CAPACITY)
        fail("ordinary scatter open/size");
    if (seed) {
        for (unsigned group = 0; group < GROUPS; group++) {
            for (unsigned part = 0; part < 4; part++) {
                for (unsigned i = 0; i < 3; i++)
                    memset(payload + i * BLOCK, 0x80 + group * 16 + part * 3 + i, BLOCK);
                off_t at = (off_t)((group + 1) * LEAF - 16 + offsets[part]) * BLOCK;
                if (pwrite(fd, payload, 3 * BLOCK, at) != 3 * BLOCK || fdatasync(fd))
                    fail("ordinary scatter seed and sync");
            }
        }
    } else if (damage) {
        memset(payload, 0x5e, sizeof(payload));
        memset(result, 0x5e, sizeof(result));
        if (pread(fd, result, sizeof(result), (LEAF - 16) * BLOCK) != -1 || errno != EIO)
            fail("ordinary scatter damage read");
        if (memcmp(result, payload, sizeof(result))) fail("ordinary scatter damage copied bytes");
        puts("M3B:ordinary-scatter-damaged-no-bytes");
    } else {
        const int time = !strcmp(mode, "ordinary-scatter-cost");
        uint64_t begin = stamp();
        for (unsigned n = 0; n < (time ? SAMPLES : GROUPS); n++) {
            unsigned group = n % GROUPS;
            off_t at = (off_t)((group + 1) * LEAF - 16) * BLOCK;
            memset(payload, 0, sizeof(payload));
            for (unsigned part = 0; part < 4; part++)
                for (unsigned i = 0; i < 3 && offsets[part] + i < PAGES; i++)
                    memset(payload + (offsets[part] + i) * BLOCK,
                           0x80 + group * 16 + part * 3 + i, BLOCK);
            uint64_t start = stamp();
            if (pread(fd, result, sizeof(result), at) != sizeof(result)) fail("ordinary scatter read");
            if (time) latency[n] = stamp() - start;
            if (memcmp(result, payload, sizeof(result))) fail("ordinary scatter exact bytes");
        }
        if (time) {
            uint64_t elapsed = stamp() - begin;
            qsort(latency, SAMPLES, sizeof(*latency), cmp);
            printf("M3B:ordinary-scatter-cost reads=%u elapsed_ns=%" PRIu64 " p95_ns=%" PRIu64 "\n",
                   SAMPLES, elapsed, latency[(95 * SAMPLES + 99) / 100 - 1]);
        }
        puts("M3B:ordinary-scatter-exact");
    }
    if (close(fd)) fail("ordinary scatter close");
    return 0;
}

int main(int argc, char **argv)
{
    if (argc == 3 && (!strcmp(argv[1], "ordinary-scatter-seed") ||
                      !strcmp(argv[1], "ordinary-scatter-cost") ||
                      !strcmp(argv[1], "ordinary-scatter-verify") ||
                      !strcmp(argv[1], "ordinary-scatter-damaged")))
        return ordinary_scatter(argv[1], argv[2]);
    if (argc == 3 && (!strcmp(argv[1], "ordinary-range-seed") || !strcmp(argv[1], "ordinary-range-wide-seed") ||
                      !strcmp(argv[1], "ordinary-range-wide-update") || !strcmp(argv[1], "ordinary-range-verify-updated") ||
                      !strcmp(argv[1], "ordinary-range-cost") ||
                      !strcmp(argv[1], "ordinary-range-verify") || !strcmp(argv[1], "ordinary-range-damaged")))
        return ordinary_range(argv[1], argv[2]);
    if (argc == 3 && (!strcmp(argv[1], "ordinary-split-seed") || !strcmp(argv[1], "ordinary-split-verify") ||
                      !strcmp(argv[1], "ordinary-split-cost") || !strcmp(argv[1], "ordinary-split-damaged")))
        return ordinary_split(argv[1], argv[2]);
    if (argc == 3 && (!strcmp(argv[1], "ordinary-read-cost") || !strcmp(argv[1], "ordinary-read-damaged")))
        return ordinary_read_sample(argv[1], argv[2]);
    if (argc == 3 && (!strcmp(argv[1], "ordinary-seed") ||
                      !strcmp(argv[1], "ordinary-verify") ||
                      !strcmp(argv[1], "ordinary-empty") ||
                      !strcmp(argv[1], "ordinary-overwrite") ||
                      !strcmp(argv[1], "ordinary-verify-written") ||
                      !strcmp(argv[1], "ordinary-overwrite-repeat") ||
                      !strcmp(argv[1], "ordinary-verify-repeated") ||
                      !strcmp(argv[1], "ordinary-fill") ||
                      !strcmp(argv[1], "ordinary-reuse") ||
                      !strcmp(argv[1], "ordinary-attribute") ||
                      !strcmp(argv[1], "ordinary-rollover") ||
                      !strcmp(argv[1], "ordinary-rollover-fault"))) return ordinary(argv[1], argv[2], 0);
    if (argc == 4 && (!strcmp(argv[1], "ordinary-verify-full") ||
                      !strcmp(argv[1], "ordinary-retry-full") ||
                      !strcmp(argv[1], "ordinary-cycle"))) {
        char *end;
        unsigned long acknowledged = strtoul(argv[3], &end, 10);
        if (*end || acknowledged < 1 || acknowledged > ORDINARY_REUSE_WRITES ||
            (!strcmp(argv[1], "ordinary-retry-full") && acknowledged >= ORDINARY_FILL_LIMIT) ||
            (!strcmp(argv[1], "ordinary-cycle") && acknowledged % 512 != 0)) return 2;
        return ordinary(argv[1], argv[2], (unsigned)acknowledged);
    }
    if (argc == 3 && !strncmp(argv[1], "height-", 7)) return height(argv[1], argv[2]);
    if (argc == 3 && !strncmp(argv[1], "zero-", 5)) return zero_shape(argv[1], argv[2]);
    if (argc == 3 && !strncmp(argv[1], "promotion-", 10)) return promotion(argv[1], argv[2]);
    if (argc >= 3 && !strcmp(argv[1], "checkpoint")) return checkpoint(argv + 2, 0);
    if (argc >= 3 && !strcmp(argv[1], "checkpoint-sync")) return checkpoint(argv + 2, 1);
    if (argc == 3 && (!strcmp(argv[1], "reject-flush") || !strcmp(argv[1], "reject-read") ||
                      !strcmp(argv[1], "reject-write")))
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
    const int aio = argc > 1 && !strcmp(argv[1], "measure-aio");
    const int measure = aio || (argc > 1 && !strcmp(argv[1], "measure"));
    int trace = -1;
    if (argc == 5 && measure) {
        trace = open(argv[4], O_WRONLY | O_CLOEXEC);
        if (trace < 0) fail("open trace marker");
    } else if (argc != 4) {
        return 2;
    }
    unsigned blocks = !strcmp(argv[3], "small") ? 80 : !strcmp(argv[3], "large") ? 240 : 0;
    if (!blocks) return 2;
    int seed = !strcmp(argv[1], "seed");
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
        aio_context_t ctx = 0;
        if (aio && syscall(SYS_io_setup, 1U, &ctx)) fail("io_setup");
        trace_mark(trace, "tidefs-timed-writes");
        uint64_t latency[TRIALS], start = stamp();
        for (unsigned i = 0; i < TRIALS; ++i) {
            uint64_t before = stamp();
            // Same two existing chunks on every iteration, never an idempotent write.
            unsigned char pattern = (unsigned char)(0x81 + i);
            if (aio) put_dsync_aio(ctx, fd, CROSS, pattern);
            else put(fd, CROSS, pattern);
            latency[i] = stamp() - before;
        }
        trace_mark(trace, "tidefs-final-fdatasync");
        if (fdatasync(fd)) fail("timed fdatasync");
        trace_mark(trace, "tidefs-ack");
        uint64_t elapsed = stamp() - start;
        if (aio && syscall(SYS_io_destroy, ctx)) fail("io_destroy");
        printf("M3B:write-submit=%s\n", aio ? "aio-dsync" : "pwrite-dsync");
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

/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <linux/aio_abi.h>
#include <linux/fs.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <time.h>
#include <unistd.h>

#define UNIT 4096
#define BANKS 64
#define STRIDE (128 * 1024)
#define MEDIA_BYTES (32 * 1024 * 1024)
#define LIMIT 12288
static const size_t lengths[] = {2 * UNIT, UNIT, UNIT, UNIT};
static const size_t offsets[] = {0, 4 * UNIT, 8 * UNIT, 12 * UNIT};
static unsigned char data[2][4][2 * UNIT] __attribute__((aligned(UNIT)));
static unsigned char observed[2 * UNIT] __attribute__((aligned(UNIT)));
static uint64_t samples[LIMIT];
static aio_context_t ring;

static void require(int ok, const char *why)
{
    if (!ok) { fprintf(stderr, "%s\n", why); exit(1); }
}

static uint64_t now(void)
{
    struct timespec ts;
    require(clock_gettime(CLOCK_MONOTONIC, &ts) == 0, "clock failed");
    return (uint64_t)ts.tv_sec * 1000000000 + ts.tv_nsec;
}

static void pattern(unsigned char *dst, unsigned int range, unsigned int member,
                    unsigned int write)
{
    uint32_t v = (write * 8 + range * 2 + member) + 1;
    for (size_t i = 0; i < lengths[range]; i++) {
        v = (v ^ (v << 13)); v = (v ^ (v >> 17)); v = (v ^ (v << 5));
        dst[i] = v;
    }
}

static off_t location(unsigned int write, unsigned int range)
{
    return 1024 * 1024 + (write % BANKS) * STRIDE + offsets[range];
}

static void join(int fd[2], unsigned int write, int first, int last, int dsync)
{
    struct iocb io[4] = {0}, *queue[4];
    struct io_event events[4];
    unsigned int n = 0, seen = 0;
    for (int r = first; r <= last; r++) {
        for (int m = 0; m < 2; m++, n++) {
            queue[n] = &io[n];
            io[n].aio_data = n;
            io[n].aio_fildes = fd[m];
            io[n].aio_lio_opcode = r < 0 ? IOCB_CMD_FDSYNC : IOCB_CMD_PWRITE;
            if (r >= 0) {
                io[n].aio_rw_flags = dsync ? RWF_DSYNC : 0;
                io[n].aio_buf = (uintptr_t)data[m][r];
                io[n].aio_offset = location(write, r);
                io[n].aio_nbytes = lengths[r];
            }
        }
    }
    long rc = syscall(SYS_io_submit, ring, n, queue);
    if (rc != n) { fprintf(stderr, "submit %ld/%u: %s\n", rc, n, strerror(errno)); exit(1); }
    struct timespec timeout = {.tv_sec = 10};
    rc = syscall(SYS_io_getevents, ring, n, n, events, &timeout);
    require(rc == n, "AIO group did not complete");
    for (unsigned int i = 0; i < n; i++) {
        uint64_t k = events[i].data;
        require(k < n && !(seen & (1U << k)) && events[i].obj == (uintptr_t)&io[k],
                "invalid AIO completion identity");
        if (events[i].res != (int64_t)io[k].aio_nbytes || events[i].res2 != 0) {
            fprintf(stderr, "AIO completion %" PRIu64 " had %" PRId64 "/%" PRIu64 " bytes\n",
                    k, (int64_t)events[i].res, (uint64_t)io[k].aio_nbytes);
            exit(1);
        }
        seen |= 1U << k;
    }
}

static int by_time(const void *a, const void *b)
{
    uint64_t x = *(const uint64_t *)a, y = *(const uint64_t *)b;
    return (x > y) - (x < y);
}

int main(int argc, char **argv)
{
    require(argc == 5, "stages sync|scoped|verify count member-a member-b");
    int verify = !strcmp(argv[1], "verify"), dsync = !strcmp(argv[1], "scoped");
    require(verify || dsync || !strcmp(argv[1], "sync"), "unknown mode");
    char *end;
    long count = strtol(argv[2], &end, 10);
    require(*end == '\0' && count >= 32 && count <= LIMIT, "bad sample count");
    int fd[2]; struct stat st[2];
    for (int m = 0; m < 2; m++) {
        uint64_t bytes = 0;
        fd[m] = open(argv[m + 3], (verify ? O_RDONLY : O_RDWR | O_EXCL) | O_DIRECT | O_CLOEXEC);
        require(fd[m] >= 0 && fstat(fd[m], &st[m]) == 0 && S_ISBLK(st[m].st_mode),
                "not an exclusively opened raw member");
        require(ioctl(fd[m], BLKGETSIZE64, &bytes) == 0 && bytes == MEDIA_BYTES,
                "unexpected scratch member size");
    }
    require(st[0].st_rdev != st[1].st_rdev, "duplicate devices");
    if (verify) {
        unsigned int exact = 0;
        for (int64_t i = count - 1; i >= 0 && i >= count - BANKS; i--)
            for (int m = 0; m < 2; m++)
                for (int r = 0; r < 4; r++) {
                    pattern(data[m][r], r, m, i);
                    require(pread(fd[m], observed, lengths[r], location(i, r)) == (ssize_t)lengths[r],
                            "cold read failed");
                    require(!memcmp(data[m][r], observed, lengths[r]), "cold range changed");
                    exact++;
                }
        printf("M2:raw-stage-cold-exact %u\n", exact);
        return 0;
    }
    if (syscall(SYS_io_setup, 8, &ring) != 0) { perror("io_setup"); return 1; }
    uint64_t first = now();
    for (int64_t i = 0; i < count; i++) {
        for (int m = 0; m < 2; m++)
            for (int r = 0; r < 4; r++)
                pattern(data[m][r], r, m, i);
        uint64_t start = now();
        join(fd, i, 0, 1, dsync);
        if (!dsync) join(fd, i, -1, -1, 0);
        join(fd, i, 2, 2, dsync);
        join(fd, i, 3, 3, dsync);
        if (!dsync) join(fd, i, -1, -1, 0);
        samples[i] = now() - start;
    }
    uint64_t wall = now() - first, sum = 0;
    for (int i = 0; i < count; i++) sum += samples[i];
    qsort(samples, count, sizeof(samples[0]), by_time);
    printf("M2:raw-stage-times %ld %" PRIu64 " %" PRIu64 " %" PRIu64 "\n", count, wall, sum,
           samples[(95 * count + 99) / 100 - 1]);
    fflush(stdout);
    /* Keep devices open and let PID 1 expose the trace before the host cut. */
    for (;;) pause();
}

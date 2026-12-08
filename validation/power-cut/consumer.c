/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/aio_abi.h>
#include <linux/fs.h>
#include <sys/syscall.h>
#include <time.h>
#include <stdint.h>
#include <sys/ioctl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define FRAME 4096
static const char old[] = "target bytes before replacement";
static const char new[] = "M2 acknowledged replacement e71f3e8b: exact bytes";

#define CHECK(expr) do { if (!(expr)) { fprintf(stderr, "%s:%d: %s: %s\n", \
    __FILE__, __LINE__, #expr, strerror(errno)); exit(1); } } while (0)

static void content(int fd, const char *want)
{
    char data[128];
    CHECK(fd >= 0);
    CHECK(pread(fd, data, sizeof(data), 0) == (ssize_t)strlen(want));
    CHECK(memcmp(data, want, strlen(want)) == 0);
}

static void create(int dir, const char *name, const char *bytes)
{
    int fd = openat(dir, name, O_CREAT|O_EXCL|O_RDWR, 0600);
    CHECK(fd >= 0);
    CHECK(write(fd, bytes, strlen(bytes)) == (ssize_t)strlen(bytes));
    CHECK(fsync(fd) == 0);
    CHECK(close(fd) == 0);
}

static void file_case(const char *point, int write_mode)
{
    int dir = open(point, O_RDONLY|O_DIRECTORY);
    struct stat dest;
    struct stat prior;
    CHECK(dir >= 0);
    if (write_mode) {
        create(dir, "live", old);
        int stale = openat(dir, "live", O_RDONLY);
        CHECK(stale >= 0 && fstat(stale, &prior) == 0);
        create(dir, "staged", new);
        CHECK(renameat(dir, "staged", dir, "live") == 0);
        CHECK(fsync(dir) == 0);
        CHECK(fstatat(dir, "live", &dest, 0) == 0 && prior.st_ino != dest.st_ino);
        CHECK(fstat(stale, &dest) == 0 && dest.st_nlink == 0);
        content(stale, old);
        CHECK(close(stale) == 0);
    }
    CHECK(fstatat(dir, "staged", &dest, 0) == -1 && errno == ENOENT);
    int fd = openat(dir, "live", O_RDONLY);
    content(fd, new);
    CHECK(close(fd) == 0);
    CHECK(close(dir) == 0);
}

static void ordinary_file_case(const char *point, const char *phase)
{
    static const char original[] = "first durable file contents";
    static const char replacement[] = "not yet a durable overwrite";
    static const char guard[] = "independently durable guard";
    static const char next[] = "write after recovery";
    int dir = open(point, O_RDONLY|O_DIRECTORY);
    CHECK(dir >= 0);
    if (strcmp(phase, "fuse-seed") == 0) {
        create(dir, "live", original);
        create(dir, "guard", guard);
        CHECK(fsync(dir) == 0);
    } else {
        int cut = strcmp(phase, "fuse-cut") == 0;
        int fd = openat(dir, "live", cut ? O_RDWR : O_RDONLY);
        content(fd, original);
        if (cut) {
            CHECK(pwrite(fd, replacement, sizeof(replacement)-1, 0) == sizeof(replacement)-1);
            CHECK(fsync(fd) == 0);
            CHECK(lseek(fd, 0, SEEK_SET) == 0);
            content(fd, replacement);
        }
        CHECK(close(fd) == 0);
        fd = openat(dir, "guard", O_RDONLY);
        content(fd, guard);
        CHECK(close(fd) == 0);
        if (strcmp(phase, "fuse-verify") == 0) {
            create(dir, "after", next);
            CHECK(fsync(dir) == 0);
        } else if (strcmp(phase, "fuse-reopen") == 0) {
            fd = openat(dir, "after", O_RDONLY);
            content(fd, next);
            CHECK(close(fd) == 0);
        } else {
            CHECK(cut || strcmp(phase, "fuse-first-readonly") == 0);
        }
    }
    CHECK(close(dir) == 0);
}

static void block_case(const char *dev, const char *stats, int write_mode)
{
    _Alignas(FRAME) char expected[2*FRAME], data[2*FRAME];
    int fd = open(dev, (write_mode ? O_RDWR : O_RDONLY)|O_DIRECT);
    struct stat mode;
    CHECK(fd >= 0 && fstat(fd, &mode) == 0 && S_ISBLK(mode.st_mode));
    for (size_t i = 0; i < sizeof(expected); ++i)
        expected[i] = (char)((i*13+i/FRAME)%239);
    if (write_mode) {
        unsigned long long before = 0, after = 0;
        FILE *in = fopen(stats, "r");
        CHECK(in != NULL);
        for (int i = 0; i < 16; ++i)
            CHECK(fscanf(in, "%llu", &before) == 1);
        CHECK(fclose(in) == 0);
        CHECK(pwrite(fd, expected, sizeof(expected), 3*FRAME) == sizeof(expected));
        CHECK(fsync(fd) == 0);
        in = fopen(stats, "r");
        CHECK(in != NULL);
        for (int i = 0; i < 16; ++i)
            CHECK(fscanf(in, "%llu", &after) == 1);
        CHECK(after > before && fclose(in) == 0);
    }
    CHECK(pread(fd, data, sizeof(data), 3*FRAME) == sizeof(data));
    CHECK(memcmp(data, expected, sizeof(data)) == 0);
    CHECK(pread(fd, data, FRAME, 0) == FRAME);
    CHECK(memcmp(data, (char[FRAME]){0}, FRAME) == 0);
    CHECK(close(fd) == 0);
}

static void corrupt(const char *member)
{
    char page[FRAME];
    int fd = open(member, O_RDWR|O_NOFOLLOW);
    off_t match = -1;
    struct stat st;
    CHECK(fd >= 0 && fstat(fd, &st) == 0 && S_ISREG(st.st_mode));
    for (off_t pos = 1<<20; pos < st.st_size-(1<<20); pos += FRAME) {
        CHECK(pread(fd, page, FRAME, pos) == FRAME);
        char *hit = memmem(page, FRAME, new, strlen(new));
        if (hit != NULL) {
            CHECK(match == -1);
            match = pos + (hit-page);
        }
    }
    CHECK(match >= 0);
    char damaged = new[0] ^ 1;
    CHECK(pwrite(fd, &damaged, 1, match) == 1);
    CHECK(fsync(fd) == 0 && close(fd) == 0);
    printf("M2:corrupted-byte=%lld\n", (long long)match);
}

static void deny_corruption(const char *point, const char *member)
{
    int dir = open(point, O_RDONLY|O_DIRECTORY);
    CHECK(dir >= 0);
    int fd = openat(dir, "live", O_RDONLY);
    content(fd, new);
    /* The fixture mutates its own private image out of band after admission. */
    corrupt(member);
    char byte = 0;
    CHECK(pread(fd, &byte, 1, 0) == -1 && errno == EIO && byte == 0);
    CHECK(close(fd) == 0 && close(dir) == 0);
    puts("M2:corrupt-read-eio");
}

/* Hold a real carrier descriptor before telling init to pause the owner.
 * Start one operation only after the parent releases the local FIFO. */
static void owner_loss(const char *target, int block)
{
    int fd = open(target, O_RDWR | (block ? O_DIRECT : 0));
    CHECK(fd >= 0);
    int ready = open("/owner-client-ready", O_CREAT | O_EXCL | O_WRONLY, 0600);
    CHECK(ready >= 0 && close(ready) == 0);
    int go = open("/owner-client-go", O_RDONLY);
    char byte;
    CHECK(go >= 0 && read(go, &byte, 1) == 1 && close(go) == 0);
    _Alignas(FRAME) char data[FRAME];
    memset(data, 0x5a, sizeof(data));
    errno = 0;
    ssize_t result = block ? pwrite(fd, data, sizeof(data), 0) : fsync(fd);
    int error = errno;
    printf("M2:owner-loss-client %s result=%zd errno=%d\n", block ? "ublk" : "fuse", result, error);
    CHECK(result == -1 && (error == EIO ||
          (!block && (error == ECONNABORTED || error == ENOTCONN))));
    /* close need not report the same error again. */
    (void)close(fd);
}

static void fence_pages(int fd, unsigned char first)
{
    _Alignas(FRAME) unsigned char page[FRAME];
    CHECK(pread(fd, page, FRAME, 0) == FRAME);
    for (size_t i = 0; i < sizeof(page); ++i) CHECK(page[i] == first);
    CHECK(pread(fd, page, FRAME, 8 * FRAME) == FRAME);
    for (size_t i = 0; i < sizeof(page); ++i) CHECK(page[i] == 0x67);
}

// QD1: each asynchronous synchronous-write completion precedes the next
// submission. There is deliberately no post-write fsync by the test client.
static void volume_aio_dsync(int fd, void *aligned_page)
{
    aio_context_t ctx = 0;
    struct timespec begin, finish;
    CHECK(syscall(SYS_io_setup, 1, &ctx) == 0);
    CHECK(clock_gettime(CLOCK_MONOTONIC, &begin) == 0);
    for (unsigned i = 0; i < 48; ++i) {
        struct iocb cb = { .aio_lio_opcode = IOCB_CMD_PWRITE, .aio_fildes = (unsigned)fd,
                          .aio_buf = (uintptr_t)aligned_page, .aio_nbytes = FRAME };
        struct iocb *request = &cb;
        struct io_event event;
        CHECK(syscall(SYS_io_submit, ctx, 1, &request) == 1);
        CHECK(syscall(SYS_io_getevents, ctx, 1, 1, &event, NULL) == 1);
        CHECK(event.obj == (uintptr_t)&cb && event.res == FRAME && event.res2 == 0);
    }
    CHECK(clock_gettime(CLOCK_MONOTONIC, &finish) == 0);
    CHECK(syscall(SYS_io_destroy, ctx) == 0);
    printf("M2:ublk-aio-dsync writes=48 elapsed_ms=%.3f\n",
           (finish.tv_sec - begin.tv_sec) * 1000.0 + (finish.tv_nsec - begin.tv_nsec) / 1e6);
}

static void volume_fence(const char *phase, const char *path)
{
    const int dsync = strncmp(phase, "volume-fence-fua-", 17) == 0;
    int fd = open(path, O_RDWR | O_DIRECT | (dsync ? O_DSYNC : 0));
    CHECK(fd >= 0);
    _Alignas(FRAME) unsigned char page[FRAME];
    if (strcmp(phase, "volume-fence-fua-aio") == 0) {
        memset(page, 0x57, sizeof(page));
        volume_aio_dsync(fd, page);
    } else if (strcmp(phase, "volume-fence-fua-write") == 0 || strcmp(phase, "volume-fence-fua-fail") == 0) {
        memset(page, 0x57, sizeof(page));
        errno = 0;
        ssize_t result = pwrite(fd, page, FRAME, 0);
        if (strcmp(phase, "volume-fence-fua-write") == 0) CHECK(result == FRAME);
        else CHECK(result == -1 && errno == EIO);
    } else if (strcmp(phase, "volume-fence-zero") == 0) {
        uint64_t range[] = { FRAME, FRAME };
        CHECK(ioctl(fd, BLKZEROOUT, range) == 0);
        CHECK(fsync(fd) == 0);
    } else if (strcmp(phase, "volume-fence-zero-verify") == 0) {
        fence_pages(fd, 0x57);
        CHECK(pread(fd, page, FRAME, FRAME) == FRAME);
        for (size_t i = 0; i < sizeof(page); ++i) CHECK(page[i] == 0);
    } else if (strcmp(phase, "volume-fence-seed") == 0) {
        memset(page, 0x35, sizeof(page));
        CHECK(pwrite(fd, page, FRAME, 0) == FRAME);
        CHECK(pwrite(fd, page, FRAME, FRAME) == FRAME);
        memset(page, 0x67, sizeof(page));
        CHECK(pwrite(fd, page, FRAME, 8 * FRAME) == FRAME);
        CHECK(fsync(fd) == 0);
    } else if (strcmp(phase, "volume-fence-refuse") == 0) {
        fence_pages(fd, 0x35);
        errno = 0;
        int flush = fsync(fd), flush_error = errno;
        memset(page, 0x46, sizeof(page));
        errno = 0;
        ssize_t write_result = pwrite(fd, page, FRAME, 0);
        int write_error = errno;
        printf("M2:ublk-owner-fence-observation flush=%d errno=%d write=%zd errno=%d\n",
               flush, flush_error, write_result, write_error);
        if (flush == 0 || write_result >= 0) puts("M2:ublk-owner-fence-unexpected-success");
        CHECK(flush == -1 && flush_error == EIO && write_result == -1 && write_error == EIO);
        fence_pages(fd, 0x35);
    } else if (strcmp(phase, "volume-fence-recover") == 0) {
        fence_pages(fd, 0x35);
        memset(page, 0x57, sizeof(page));
        CHECK(pwrite(fd, page, FRAME, 0) == FRAME && fsync(fd) == 0);
    } else if (strcmp(phase, "volume-fence-after-refusal") == 0) {
        fence_pages(fd, 0x57);
        memset(page, 0x71, sizeof(page));
        CHECK(pwrite(fd, page, FRAME, 0) == FRAME && fsync(fd) == 0);
    } else if (strcmp(phase, "volume-fence-verify-after-refusal") == 0) {
        fence_pages(fd, 0x71);
    } else {
        CHECK(strcmp(phase, "volume-fence-verify") == 0);
        fence_pages(fd, 0x57);
    }
    CHECK(close(fd) == 0);
}

int main(int argc, char **argv)
{
    CHECK(argc >= 3);
    int record = strcmp(argv[1], "write") == 0;
    if (strcmp(argv[1], "owner-loss-fuse") == 0 && argc == 3)
        owner_loss(argv[2], 0);
    else if (strcmp(argv[1], "owner-loss-ublk") == 0 && argc == 3)
        owner_loss(argv[2], 1);
    else if (strcmp(argv[1], "volume-fence-held-verify") == 0 && argc == 3)
        fence_pages(9, 0x57);
    else if (strncmp(argv[1], "volume-fence-", 13) == 0 && argc == 3)
        volume_fence(argv[1], argv[2]);
    else if (strncmp(argv[1], "fuse-", 5) == 0 && argc == 3)
        ordinary_file_case(argv[2], argv[1]);
    else if (strcmp(argv[1], "corrupt") == 0 && argc == 4)
        deny_corruption(argv[2], argv[3]);
    else {
        CHECK(record || strcmp(argv[1], "verify") == 0);
        if (argc == 3)
            file_case(argv[2], record);
        else {
            CHECK(argc == 4);
            block_case(argv[2], argv[3], record);
        }
    }
}

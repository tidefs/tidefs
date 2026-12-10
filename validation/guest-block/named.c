/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/fs.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>

#define BLOCK 4096
#define CHECK(x) do { if (!(x)) { fprintf(stderr, "named block: %s: %s\n", #x, strerror(errno)); return 1; } } while (0)

static int expect(int fd, void *page, unsigned char byte, int index)
{
    const unsigned char *p = page;
    if (pread(fd, page, BLOCK, index * BLOCK) != BLOCK)
        return 0;
    for (size_t i = 0; i < BLOCK; ++i)
        if (p[i] != byte)
            return 0;
    return 1;
}

static unsigned long long flushes(void)
{
    FILE *f = fopen("/sys/class/block/vda/stat", "r");
    unsigned long long count = 0;
    if (!f)
        return 0;
    for (int i = 0; i < 16; ++i)
        if (fscanf(f, "%llu", &count) != 1) {
            count = 0;
            break;
        }
    fclose(f);
    return count;
}

int main(int argc, char **argv)
{
    CHECK(argc == 2);
    const int ro = strcmp(argv[1], "named-ro") == 0;
    const int inflight = strcmp(argv[1], "named-inflight") == 0;
    const int fail = strcmp(argv[1], "named-failed-barrier") == 0;
    CHECK(ro || inflight || fail || strcmp(argv[1], "named-rw") == 0);
    _Alignas(BLOCK) unsigned char page[BLOCK];
    unsigned long long size;
    int mode = -1;
    int fd = open("/dev/vda", (ro ? O_RDONLY : O_RDWR) | O_DIRECT);
    CHECK(fd >= 0 && ioctl(fd, BLKROGET, &mode) == 0 && mode == ro);
    CHECK(ioctl(fd, BLKGETSIZE64, &size) == 0 && size == (8ULL << 20));
    CHECK(expect(fd, page, 'A', 1) && expect(fd, page, 0, 0));
    if (ro) {
        CHECK(expect(fd, page, 0, 2));
        int write_fd = open("/dev/vda", O_RDWR | O_DIRECT);
        if (write_fd >= 0) {
            memset(page, 'X', sizeof(page));
            CHECK(pwrite(write_fd, page, BLOCK, 2 * BLOCK) == -1);
            CHECK(errno == EROFS || errno == EACCES || errno == EPERM ||
                  errno == EIO || errno == EOPNOTSUPP);
            close(write_fd);
        } else {
            CHECK(errno == EROFS || errno == EACCES || errno == EPERM);
        }
        CHECK(expect(fd, page, 'A', 1) && expect(fd, page, 0, 2));
        puts("named block: readonly and exact");
        return 0;
    }
    if (expect(fd, page, 'B', 2)) {
        CHECK(expect(fd, page, 0, 3));
        CHECK(!fail && expect(fd, page, inflight ? 0xcb : 0, 4));
        memset(page, 'C', sizeof(page));
        CHECK(pwrite(fd, page, BLOCK, 3 * BLOCK) == BLOCK);
        CHECK(expect(fd, page, 'C', 3));
        puts("named block: reset read exact; successor data completed");
    } else {
        CHECK(expect(fd, page, 0, 2));
        memset(page, 'B', sizeof(page));
        unsigned long long before = flushes();
        CHECK(pwrite(fd, page, BLOCK, 2 * BLOCK) == BLOCK);
        CHECK(fsync(fd) == 0 && flushes() > before);
        CHECK(expect(fd, page, 'B', 2));
        puts("named block: write and Linux flush completed");
        CHECK(fflush(stdout) == 0);
        if (inflight || fail) {
            memset(page, 0xcb, sizeof(page));
            // No separate fsync can hide a falsely successful write completion.
            ssize_t sent = pwrite(fd, page, BLOCK, 4 * BLOCK);
            int error = errno;
            if (inflight || sent != -1 || error != EIO) {
                fprintf(stderr, "named block: unexpected second write result %zd errno=%d\n", sent, error);
                return 1;
            }
            puts("named block: failed stable write returned EIO");
            return 0;
        }
    }
    CHECK(fflush(stdout) == 0);
    for (;;)
        pause();
}

/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <fcntl.h>
#include <linux/fs.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <unistd.h>

#define FRAME 4096
#define CAPACITY (32 * FRAME)
#define OFFSET (2 * FRAME)
#define SUCCESSOR_OFFSET (6 * FRAME)
#define CHECK(x) do { if (!(x)) { fprintf(stderr, "reset probe failed: %s\n", #x); return 1; } } while (0)

static int flushes(unsigned long long *count)
{
    FILE *f = fopen("/sys/class/block/vda/stat", "r");
    if (!f)
        return -1;
    int ok = 0;
    /* Linux block statistics field 16 is completed flush requests. */
    for (int i = 0; i < 16; ++i) {
        if (fscanf(f, "%llu", count) != 1) {
            ok = -1;
            break;
        }
    }
    return fclose(f) ? -1 : ok;
}

static int write_flush(int fd, const unsigned char *page, off_t offset)
{
    unsigned long long before = 0, after = 0;
    CHECK(flushes(&before) == 0);
    CHECK(pwrite(fd, page, FRAME, offset) == FRAME);
    CHECK(fsync(fd) == 0 && flushes(&after) == 0 && after > before);
    return 0;
}

int main(int argc, char **argv)
{
    CHECK(argc == 1 || (argc == 2 && strcmp(argv[1], "inflight") == 0));
    _Alignas(FRAME) unsigned char page[FRAME], expected[FRAME];
    const unsigned char hole[FRAME] = {0};
    unsigned long long bytes = 0;
    struct stat st;
    int fd = open("/dev/vda", O_RDWR | O_DIRECT);
    CHECK(fd >= 0 && fstat(fd, &st) == 0 && S_ISBLK(st.st_mode));
    CHECK(ioctl(fd, BLKGETSIZE64, &bytes) == 0 && bytes == CAPACITY);
    for (size_t i = 0; i < FRAME; ++i)
        expected[i] = (i * 29 + 23) % 251;
    CHECK(pread(fd, page, FRAME, OFFSET) == FRAME);
    if (memcmp(page, expected, FRAME) == 0) {
        puts("guest-block reset-read-exact");
        CHECK(pread(fd, page, FRAME, SUCCESSOR_OFFSET) == FRAME);
        CHECK(memcmp(page, hole, FRAME) == 0);
        memset(expected, 0x7d, FRAME);
        CHECK(write_flush(fd, expected, SUCCESSOR_OFFSET) == 0);
        CHECK(pread(fd, page, FRAME, SUCCESSOR_OFFSET) == FRAME);
        CHECK(memcmp(page, expected, FRAME) == 0);
        puts("guest-block reset-successor-flush-acked");
    } else {
        CHECK(memcmp(page, hole, FRAME) == 0);
        CHECK(write_flush(fd, expected, OFFSET) == 0);
        CHECK(pread(fd, page, FRAME, OFFSET) == FRAME && memcmp(page, expected, FRAME) == 0);
        puts("guest-block reset-flush-acked");
        CHECK(fflush(stdout) == 0);
        if (argc == 2) {
            memset(page, 0xcb, FRAME);
            ssize_t n = pwrite(fd, page, FRAME, 4 * FRAME);
            printf("guest-block unexpected-second-reply=%zd\n", n);
        }
    }
    CHECK(fflush(stdout) == 0);
    /* No close or clean shutdown before the harness resets the machine. */
    for (;;)
        pause();
}

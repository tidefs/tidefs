/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/* Private virtio-blk fixtures only. Keep one direct FD throughout. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/fs.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>

static unsigned char expected[4096] __attribute__((aligned(4096)));
static unsigned char actual[4096] __attribute__((aligned(4096)));
static int page_is(int fd, off_t offset, unsigned char byte)
{
    if (pread(fd, actual, sizeof(actual), offset) != sizeof(actual)) return 0;
    for (size_t i = 0; i < sizeof(actual); ++i)
        if (actual[i] != byte) return 0;
    return 1;
}

int main(int argc, char **argv)
{
    int pack = argc == 2 && !strcmp(argv[1], "sealed-pack");
    if (argc != 1 && !pack) return 1;
    unsigned char initial = pack ? 64 : 0x79;
    uint64_t capacity = 0;
    int fd = open("/dev/vda", O_RDWR | O_DIRECT | O_EXCL);
    if (fd < 0 || ioctl(fd, BLKGETSIZE64, &capacity) < 0 || capacity != (pack ? 20480u : 131072u) ||
        !page_is(fd, 0, initial) || (pack && !page_is(fd, 8192, 0x96)))
        return 1;
    unsigned int refused = 0;
    for (unsigned int v = 1; v <= 64; ++v) {
        unsigned char next = (pack ? 64 : 0) + v;
        memset(expected, next, sizeof(expected));
        for (unsigned int retry = 0;; ++retry) {
            ssize_t n = pwrite(fd, expected, sizeof(expected), 0);
            if (n == sizeof(expected)) break;
            if (n != -1 || errno != EIO || !page_is(fd, 0, v == 1 ? initial : next - 1)) return 1;
            if (retry == 0) ++refused;
            if (retry == 100) {
                fprintf(stderr, "guest reclaim: no progress at overwrite %u on original FD\n", v);
                return 1;
            }
            usleep(20000);
        }
        if (!page_is(fd, 0, next) || (pack && !page_is(fd, 8192, 0x96))) return 1;
    }
    if (!refused || fsync(fd) || close(fd)) return 1;
    printf("guest reclaim: 64 overwrites, %u EIO episodes followed by success on one direct FD\n", refused);
    return 0;
}

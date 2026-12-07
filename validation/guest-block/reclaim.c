/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/* Private 128 KiB virtio-blk fixture only. Keep one direct FD throughout. */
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
static int page_is(int fd, unsigned char byte)
{
    if (pread(fd, actual, sizeof(actual), 0) != sizeof(actual)) return 0;
    for (size_t i = 0; i < sizeof(actual); ++i)
        if (actual[i] != byte) return 0;
    return 1;
}

int main(void)
{
    uint64_t capacity = 0;
    int fd = open("/dev/vda", O_RDWR | O_DIRECT | O_EXCL);
    if (fd < 0 || ioctl(fd, BLKGETSIZE64, &capacity) < 0 || capacity != 131072 || !page_is(fd, 0x79))
        return 1;
    unsigned int refused = 0;
    for (unsigned int v = 1; v <= 64; ++v) {
        memset(expected, v, sizeof(expected));
        for (unsigned int retry = 0;; ++retry) {
            ssize_t n = pwrite(fd, expected, sizeof(expected), 0);
            if (n == sizeof(expected)) break;
            if (n != -1 || errno != EIO || !page_is(fd, v == 1 ? 0x79 : v - 1)) return 1;
            if (retry == 0) ++refused;
            if (retry == 100) {
                fprintf(stderr, "guest reclaim: no progress at overwrite %u on original FD\n", v);
                return 1;
            }
            usleep(20000);
        }
        if (!page_is(fd, v)) return 1;
    }
    if (!refused || fsync(fd) || close(fd)) return 1;
    printf("guest reclaim: 64 overwrites, %u EIO episodes followed by success on one direct FD\n", refused);
    return 0;
}

#define _FILE_OFFSET_BITS 64
#define _POSIX_C_SOURCE 200809L
#include <errno.h>
#include <fcntl.h>
#include <linux/fs.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <unistd.h>

int main(int argc, char **argv)
{
    const int fd = 3;
    struct stat source, disk;
    char *end;
    if (argc != 4 || (strcmp(argv[1], "write") && strcmp(argv[1], "read") &&
                      strcmp(argv[1], "scatter") && strcmp(argv[1], "verify-scatter") &&
                      strcmp(argv[1], "scatter-pack") && strcmp(argv[1], "verify-scatter-pack") &&
                      strcmp(argv[1], "discard")))
        return 2;
    errno = 0;
    unsigned long long offset = strtoull(argv[2], &end, 10);
    if (errno || *end || offset > INT64_MAX || fstat(fd, &disk) || !S_ISBLK(disk.st_mode))
        return 2;
    if (!strcmp(argv[1], "discard")) {
        errno = 0;
        unsigned long long bytes = strtoull(argv[3], &end, 10);
        if (errno || *end || !bytes || bytes > (uint64_t)INT64_MAX - offset ||
            (offset | bytes) % 4096)
            return 2;
        uint64_t range[] = { offset, bytes };
        if (ioctl(fd, BLKDISCARD, range) || fdatasync(fd)) {
            perror("attached discard or sync");
            return 4;
        }
        return 0;
    }
    int input = open(argv[3], O_RDONLY | O_CLOEXEC);
    if (input < 0 || fstat(input, &source) || source.st_size <= 0 || source.st_size > 65536)
        return 3;
    unsigned char expected[65536], actual[65536];
    size_t size = source.st_size;
    if (pread(input, expected, size, 0) != (ssize_t)size || close(input))
        return 3;
    int scatter = !strcmp(argv[1], "scatter"), scatter_pack = !strcmp(argv[1], "scatter-pack");
    int verify_scatter = !strcmp(argv[1], "verify-scatter");
    int verify_scatter_pack = !strcmp(argv[1], "verify-scatter-pack");
    if (scatter || scatter_pack || verify_scatter || verify_scatter_pack) {
        enum { block = 4096, stride = block * 2 };
        uint32_t count = (scatter_pack || verify_scatter_pack) ? 64 : 1056;
        if (size != stride || offset > (uint64_t)INT64_MAX - count * stride)
            return 3;
        if (scatter || scatter_pack) {
            for (uint32_t slot = 0; slot < count; ++slot) {
                uint32_t position = scatter_pack || verify_scatter_pack ?
                    (uint32_t)(offset / stride) + slot : slot;
                memcpy(expected, &position, sizeof(position));
                // A separate sync gives each block its own immutable raw key.
                if (pwrite(fd, expected, block, offset + slot * stride) != block || fdatasync(fd)) {
                    perror("attached sparse write or sync");
                    return 4;
                }
            }
        }
        memset(expected + block, 0, block);
        for (uint32_t slot = 0; slot < count; ++slot) {
            uint32_t position = scatter_pack || verify_scatter_pack ?
                (uint32_t)(offset / stride) + slot : slot;
            memcpy(expected, &position, sizeof(position));
            if (pread(fd, actual, stride, offset + slot * stride) != stride ||
                memcmp(expected, actual, stride)) {
                fprintf(stderr, "inherited block descriptor sparse readback differs at %u\n", slot);
                return 5;
            }
        }
        return 0;
    }
    if (!strcmp(argv[1], "write")) {
        if (pwrite(fd, expected, size, offset) != (ssize_t)size || fdatasync(fd)) {
            perror("attached write or sync");
            return 4;
        }
    }
    if (pread(fd, actual, size, offset) != (ssize_t)size || memcmp(expected, actual, size)) {
        fprintf(stderr, "inherited block descriptor readback differs at %llu\n", offset);
        return 5;
    }
    return 0;
}

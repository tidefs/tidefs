#define _FILE_OFFSET_BITS 64
#define _POSIX_C_SOURCE 200809L
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

int main(int argc, char **argv)
{
    const int fd = 3;
    struct stat source, disk;
    char *end;
    if (argc != 4 || (strcmp(argv[1], "write") && strcmp(argv[1], "read")))
        return 2;
    errno = 0;
    unsigned long long offset = strtoull(argv[2], &end, 10);
    if (errno || *end || offset > INT64_MAX || fstat(fd, &disk) || !S_ISBLK(disk.st_mode))
        return 2;
    int input = open(argv[3], O_RDONLY | O_CLOEXEC);
    if (input < 0 || fstat(input, &source) || source.st_size <= 0 || source.st_size > 65536)
        return 3;
    unsigned char expected[65536], actual[65536];
    size_t size = source.st_size;
    if (pread(input, expected, size, 0) != (ssize_t)size || close(input))
        return 3;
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

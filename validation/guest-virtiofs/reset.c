// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

int main(int argc, char **argv)
{
    if (argc == 2 && strcmp(argv[1], "inflight") == 0) {
        unsigned char pending[64];
        memset(pending, 0xcb, sizeof(pending));
        int fd = open("/mnt/fresh", O_WRONLY);
        if (fd < 0 || pwrite(fd, pending, sizeof(pending), 0) != sizeof(pending)) {
            perror("second write");
            return 1;
        }
        return close(fd);
    }
    unsigned char data[811];
    for (unsigned int i = 0; i < sizeof(data); ++i)
        data[i] = (unsigned char)(i * 29 + 17);
    int fd = open("/mnt/fresh", O_CREAT | O_EXCL | O_RDWR, 0600);
    int dir = open("/mnt", O_DIRECTORY | O_RDONLY);
    if (fd < 0 || dir < 0 || write(fd, data, sizeof(data)) != sizeof(data) ||
        fsync(fd) || fsync(dir) || close(fd) || close(dir)) {
        perror("guest file and directory sync");
        return 1;
    }
    return 0;
}

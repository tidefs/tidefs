/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

int main(void)
{
    const int fd = 9;
    _Alignas(4096) char page[4096];
    int flags = fcntl(fd, F_GETFL);
    if (flags < 0 || fcntl(fd, F_SETFL, flags | O_DIRECT) < 0) {
        perror("set O_DIRECT on the original descriptor");
        return 1;
    }
    ssize_t n = pread(fd, page, sizeof(page), 0);
    if (n > 0) {
        fprintf(stderr, "unexpected payload: %zd bytes\n", n);
        return 1;
    }
    if (n == 0) {
        puts("retired descriptor read EOF");
    } else {
        int error = errno;
        perror("pread existing block fd");
        if (error != EIO && error != ENXIO && error != ENODEV) return 1;
    }
    memset(page, 0x7f, sizeof(page));
    if (pwrite(fd, page, sizeof(page), 0) >= 0) {
        fputs("unexpected write success on retired descriptor\n", stderr);
        return 1;
    }
    int error = errno;
    perror("pwrite existing block fd");
    return error == EIO || error == ENXIO || error == ENODEV || error == ENOSPC ? 0 : 1;
}

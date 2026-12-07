/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/fs.h>
#include <stdio.h>
#include <sys/ioctl.h>
#include <unistd.h>
int main(void)
{
    int fd = open("/dev/tidefs", O_RDWR | O_DIRECT | O_CLOEXEC);
    if (fd < 0) return (errno == EROFS || errno == EACCES) ? 0 : 1;
    int zero = 0;
    unsigned char buf[4096] __attribute__((aligned(4096))) = {0xaa};
    if (pwrite(fd, buf, sizeof(buf), 0) >= 0) return 2;
    /* Even CAP_SYS_ADMIN clearing the block layer's bit cannot make the
       driver's authenticated read branch acknowledge a write. */
    if (ioctl(fd, BLKROSET, &zero) == 0 && pwrite(fd, buf, sizeof(buf), 0) >= 0) return 3;
    close(fd);
    return 0;
}

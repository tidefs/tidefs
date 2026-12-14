// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <fcntl.h>
#include <linux/fs.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <sys/xattr.h>
#include <unistd.h>

int main(int argc, char **argv)
{
    if (argc != 5 || strlen(argv[3]) != 32 || strlen(argv[4]) != 32) return 2;
    int project = atoi(argv[2]);
    if (project != 21 && project != 22) return 2;
    int fd = open(argv[1], O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW);
    struct fsxattr attr = {0};
    char marker[96];
    int len = snprintf(marker, sizeof marker, "v1:%s:%s:%d:24601", argv[3], argv[4], project);
    if (len <= 0 || (size_t)len >= sizeof marker) return 2;
    if (fd < 0 || ioctl(fd, FS_IOC_FSGETXATTR, &attr) || fchown(fd, 0, 24601) || fchmod(fd, 02700)) {
        perror("tier directory"); return 1;
    }
    attr.fsx_projid = (unsigned)project;
    attr.fsx_xflags |= FS_XFLAG_PROJINHERIT;
    if (ioctl(fd, FS_IOC_FSSETXATTR, &attr) || fsetxattr(fd, "user.tidefs.pack-quota-owner", marker, (size_t)len, 0)) {
        perror("tier enrollment"); return 1;
    }
    return close(fd) != 0;
}

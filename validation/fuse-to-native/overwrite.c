/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _POSIX_C_SOURCE 200809L
#include <errno.h>
#include <fcntl.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

int main(void)
{
    const char expected[] = "NATIVEhed through FUSE\n";
    struct stat a, b;
    char buf[sizeof(expected)];
    int held = open("/native/live", O_RDONLY);
    int writer = open("/native/alias", O_WRONLY);

    if (held < 0 || writer < 0 || fstat(held, &a) || fstat(writer, &b) ||
        a.st_ino != b.st_ino || a.st_nlink != 2 || a.st_size != sizeof(expected) - 1)
        return 2;
    if (pwrite(writer, "X", 1, a.st_size) != -1 || errno != EOPNOTSUPP)
        return 3;
    if (pwrite(writer, "NATIVE", 6, 0) != 6 || fsync(writer))
        return 4;
    if (pread(held, buf, sizeof(buf), 0) != sizeof(expected) - 1 ||
        memcmp(buf, expected, sizeof(expected) - 1) || fstat(held, &b) || a.st_ino != b.st_ino)
        return 5;
    return close(writer) || close(held);
}

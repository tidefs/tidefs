/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _POSIX_C_SOURCE 200809L
#include <errno.h>
#include <fcntl.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

int main(int argc, char **argv)
{
    char expected[] = "NATIVEhed through FUSE\n";
    if (argc > 2 || (argc == 2 && strlen(argv[1]) != 6))
        return 1;
    if (argc == 2)
        memcpy(expected, argv[1], 6);
    struct stat a, b;
    char buf[sizeof(expected)];
    int held = open("/native/live", O_RDONLY);
    int writer = open("/native/alias", O_WRONLY);

    if (held < 0 || writer < 0 || fstat(held, &a) || fstat(writer, &b) ||
        a.st_ino != b.st_ino || a.st_nlink != 2 || a.st_size != sizeof(expected) - 1)
        return 2;
    if (pwrite(writer, "X", 1, a.st_size) != -1 || errno != EOPNOTSUPP)
        return 3;
    if (pwrite(writer, expected, 6, 0) != 6 || fsync(writer))
        return 4;
    if (pread(held, buf, sizeof(buf), 0) != sizeof(expected) - 1 ||
        memcmp(buf, expected, sizeof(expected) - 1) || fstat(held, &b) || a.st_ino != b.st_ino)
        return 5;
    return close(writer) || close(held);
}

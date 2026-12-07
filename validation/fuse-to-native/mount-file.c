/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#include <errno.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/mount.h>
int main(int argc, char **argv)
{
    if (argc != 5) return 2;
    int want = atoi(argv[4]);
    if (!mount(argv[1], argv[2], "tidefs", MS_RDONLY | MS_NODEV | MS_NOSUID, argv[3])) return want != 0;
    int e = errno;
    fprintf(stderr, "native mount errno=%d (expected=%d)\n", e, want);
    return e != want;
}

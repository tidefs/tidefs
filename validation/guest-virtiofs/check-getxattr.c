/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/xattr.h>

int main(int argc, char **argv)
{
    if (argc != 3) return 2;
    for (int i = 1; i < argc; ++i) {
        char value[31];
        memset(value, 0x5a, sizeof value);
        errno = 0;
        if (getxattr(argv[i], "user.absent", NULL, 0) != -1 || errno != ENODATA)
            goto unexpected;
        errno = 0;
        if (getxattr(argv[i], "user.absent", value, sizeof value) != -1 || errno != ENODATA)
            goto unexpected;
        for (size_t j = 0; j < sizeof value; ++j) if (value[j] != 0x5a) goto unexpected;
        continue;
    unexpected:
        fprintf(stderr, "expected missing user.absent on %s, errno=%d\n", argv[i], errno);
        return 1;
    }
    return 0;
}

/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#include <stdio.h>
#include <sys/xattr.h>

int main(int argc, char **argv)
{
    if (argc != 3) return 2;
    for (int i = 1; i < argc; ++i) {
        char names[31];
        for (size_t j = 0; j < sizeof names; ++j) names[j] = 0x5a;
        if (listxattr(argv[i], NULL, 0) != 0 || listxattr(argv[i], names, sizeof names) != 0) {
            fprintf(stderr, "expected empty attribute list: %s\n", argv[i]);
            return 1;
        }
        for (size_t j = 0; j < sizeof names; ++j) if (names[j] != 0x5a) return 1;
    }
    return 0;
}

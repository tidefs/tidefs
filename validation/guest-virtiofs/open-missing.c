/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/* Guest probe: observe the open result, not a shell status or error string. */
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <unistd.h>

_Static_assert(ENOENT == 2, "Linux ENOENT differs from the checked model");
#include "probe-missing.inc"

int main(int argc, char **argv)
{
    if (argc != 2) {
        fputs("usage: open-missing PATH\n", stderr);
        return 2;
    }
    int fd = open(argv[1], O_RDONLY);
    int error = errno;
    if (is_missing(fd, error)) return 0;
    if (fd >= 0) {
        close(fd);
        fprintf(stderr, "open-missing: %s opened successfully\n", argv[1]);
    } else {
        fprintf(stderr, "open-missing: %s returned errno %d, expected ENOENT\n", argv[1], error);
    }
    return 1;
}

// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
/* Exercise the exact Linux VFS boundary in the canonical handoff guests. */
#include <errno.h>
#include <stdio.h>
#include <string.h>
#include <sys/mount.h>

static int copy_hex(char *out, const char *input, size_t count)
{
    if (strlen(input) != count)
        return -1;
    for (size_t i = 0; i < count; ++i) {
        char c = input[i];
        if (c >= 'A' && c <= 'F')
            c += 'a' - 'A';
        if (!(c >= '0' && c <= '9') && !(c >= 'a' && c <= 'f'))
            return -1;
        out[i] = c;
    }
    out[count] = '\0';
    return 0;
}

int main(int argc, char **argv)
{
    const char *mode;
    char pool[33], member[33], dataset[33], digest[65], options[192];
    unsigned long flags = MS_NODEV | MS_NOSUID | MS_NOEXEC;

    if (argc != 8)
        goto invalid;
    if (!strcmp(argv[1], "ro")) {
        mode = "canonical_ro";
        flags |= MS_RDONLY;
    } else if (!strcmp(argv[1], "overwrite")) {
        mode = "canonical_overwrite";
    } else if (!strcmp(argv[1], "recover")) {
        mode = "canonical_recover";
    } else {
        goto invalid;
    }
    if (copy_hex(pool, argv[4], 32) || copy_hex(member, argv[5], 32) ||
        copy_hex(dataset, argv[6], 32) || copy_hex(digest, argv[7], 64))
        goto invalid;
    int len = snprintf(options, sizeof(options), "%s=%s/%s/%s/%s",
                       mode, pool, member, dataset, digest);
    if (len < 0 || (size_t)len >= sizeof(options))
        goto invalid;

    /* Pass the original source path. The kernel checks the leaf is not a symlink. */
    if (mount(argv[2], argv[3], "tidefs", flags, options) == 0)
        return 0;
    int error = errno;
    fprintf(stderr, "native canonical mount: %s (os error %d)\n", strerror(error), error);
    return 1;

invalid:
    fprintf(stderr, "usage: canonical-mount ro|overwrite|recover FILE MOUNTPOINT POOL_ID MEMBER_ID DATASET_ID ROOT_DIGEST\n");
    return 2;
}

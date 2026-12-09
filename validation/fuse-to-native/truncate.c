/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _POSIX_C_SOURCE 200809L
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define LIVE "live"
#define ALIAS "alias"
#define MAX_SIZE 4032

static int check(int fd, ino_t ino, size_t size, const unsigned char *expected)
{
    struct stat st;
    unsigned char buf[MAX_SIZE + 1];

    return fstat(fd, &st) || st.st_ino != ino || st.st_nlink != 2 ||
           st.st_size != (off_t)size ||
           pread(fd, buf, size + 1, 0) != (ssize_t)size || memcmp(buf, expected, size);
}

int main(int argc, char **argv)
{
    const unsigned char old[] = "published through FUSE\n";
    const unsigned char final[] = {'T', 'I', 'D', 'E', 0, 0, 0, 0};
    const unsigned char zeros[MAX_SIZE] = {0};
    const char *phase = "open";
    struct stat st;
    int a, b, t;

    if (argc != 3 || chdir(argv[2]))
        return 2;
    a = open(LIVE, O_RDONLY);
    b = open(ALIAS, !strcmp(argv[1], "verify") ? O_RDONLY : O_RDWR);
    if (a < 0 || b < 0 || fstat(a, &st))
        goto fail;
    if (!strcmp(argv[1], "verify")) {
        phase = "verify cold bytes";
        if (check(a, st.st_ino, sizeof(final), final) || check(b, st.st_ino, sizeof(final), final))
            goto fail;
        return close(a) || close(b);
    }
    phase = "shrink";
    if (strcmp(argv[1], "resize") || check(a, st.st_ino, sizeof(old) - 1, old) ||
        ftruncate(b, 4) || check(a, st.st_ino, 4, old))
        goto fail;
    phase = "grow after shrink";
    unsigned char grown[MAX_SIZE] = {'p', 'u', 'b', 'l'};
    if (truncate(LIVE, MAX_SIZE) || check(b, st.st_ino, MAX_SIZE, grown) ||
        ftruncate(b, MAX_SIZE) || check(a, st.st_ino, MAX_SIZE, grown))
        goto fail;
    phase = "refusal leaves file unchanged";
    if (ftruncate(b, MAX_SIZE + 1) != -1 || errno != EFBIG ||
        fchmod(b, 0400) != -1 || errno != EOPNOTSUPP || check(a, st.st_ino, MAX_SIZE, grown))
        goto fail;
    phase = "open with O_TRUNC";
    t = open(ALIAS, O_WRONLY | O_TRUNC);
    if (t < 0 || check(a, st.st_ino, 0, zeros) || check(b, st.st_ino, 0, zeros) || close(t))
        goto fail;
    phase = "extend from empty, overwrite and sync";
    if (ftruncate(b, sizeof(final)) || check(a, st.st_ino, sizeof(final), zeros) ||
        pwrite(b, final, 4, 0) != 4 || fsync(b) || fsync(a) ||
        check(a, st.st_ino, sizeof(final), final) || check(b, st.st_ino, sizeof(final), final))
        goto fail;
    return close(a) || close(b);
fail:
    fprintf(stderr, "native truncate failed: %s (errno %d)\n", phase, errno);
    return 1;
}

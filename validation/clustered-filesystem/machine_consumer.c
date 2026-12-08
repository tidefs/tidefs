// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _POSIX_C_SOURCE 200809L
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define SOURCE "/mnt/source"
#define DEST "/mnt/destination"
static const char pattern[] = "canonical filesystem seed contents";

static int content(int fd)
{
    char buf[(sizeof(pattern) - 1) * 13 + 1];
    ssize_t n = pread(fd, buf, sizeof(buf), 0);
    if (n != (ssize_t)sizeof(buf) - 1)
        return -1;
    for (size_t i = 0; i < 13; i++)
        if (memcmp(buf + i * (sizeof(pattern) - 1), pattern, sizeof(pattern) - 1))
            return -1;
    return 0;
}

static int destination(int prior)
{
    struct stat a, b;
    int fd = open(DEST, O_RDONLY);
    if (fd < 0 || fstat(fd, &a) || content(fd))
        return -1;
    if (prior >= 0 && (content(prior) || fstat(prior, &b) || a.st_ino != b.st_ino))
        return -1;
    if (close(fd) || stat(SOURCE, &b) != -1 || errno != ENOENT)
        return -1;
    return 0;
}

static int require_command(const char *want)
{
    char cmd[64];
    return fgets(cmd, sizeof(cmd), stdin) && !strcmp(cmd, want) ? 0 : -1;
}

static void marker(const char *msg)
{
    puts(msg);
    fflush(stdout);
}

int main(int argc, char **argv)
{
    if (argc != 2)
        return 2;
    if (!strcmp(argv[1], "replacement")) {
        if (destination(-1))
            return 3;
        marker("FS-REPLACEMENT-EXACT");
        return 0;
    }
    int lost = !strcmp(argv[1], "lost");
    if (!lost && strcmp(argv[1], "first"))
        return 4;
    int fd = open(SOURCE, O_RDONLY);
    if (fd < 0 || content(fd))
        return 5;
    marker("FS-READY-WRITE");
    if (require_command("RENAME\n"))
        return 6;
    int result = rename(SOURCE, DEST);
    if (lost) {
        char byte;
        if (result != -1 || errno != EIO || pread(fd, &byte, 1, 0) != -1 || errno != EIO)
            return 9;
        marker("FS-RENAME-REPLY-LOST");
    } else {
        if (result || fsync(fd))
            return 6;
        marker("FS-ACKED-RENAME");
    }
    if (require_command("CHECK\n") || fsync(fd) || destination(fd))
        return 7;
    marker("FS-SURVIVING-QUORUM-EXACT");
    if (require_command("CHECK\n") || destination(fd) || fsync(fd) || close(fd))
        return 8;
    marker("FS-COLD-QUORUM-EXACT");
    return 0;
}

// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>
static void req(int ok, const char *what) {
    if (!ok) { fprintf(stderr, "%s: errno=%d (%s)\n", what, errno, strerror(errno)); exit(1); }
}
static void verify(const char *path, const char *expected, mode_t mode) {
    char buf[128]; struct stat st;
    int fd = open(path, O_RDONLY);
    req(fd >= 0, path);
    req(fstat(fd, &st) == 0 && S_ISREG(st.st_mode) && (st.st_mode & 0777) == mode, "file mode");
    ssize_t n = read(fd, buf, sizeof(buf));
    req(n == (ssize_t)strlen(expected) && !memcmp(buf, expected, (size_t)n), "exact bytes");
    req(close(fd) == 0, "close verified file");
}
int main(int argc, char **argv) {
    req(argc == 2, "mode argument");
    const char *base = "/mnt/subdir/ordinary";
    const char *fresh = "/mnt/subdir/guest";
    const char msg[] = "guest bytes after directory sync\n";
    umask(0);
    struct stat st;
    req(stat("/mnt/subdir", &st) == 0 && S_ISDIR(st.st_mode) && (st.st_mode & 0777) == 0701, "nested directory mode");
    verify(base, "ordinary named filesystem\n", 0640);
    const int cut = !strcmp(argv[1], "cut");
    if (!strcmp(argv[1], "rw") || cut) {
        if (cut) {
            static const char cutmsg[] = "named bytes acknowledged before VMM loss\n";
            int fd = open("/mnt/subdir/cut", O_WRONLY | O_CREAT | O_EXCL, 0620);
            req(fd >= 0 && write(fd, cutmsg, sizeof(cutmsg)-1) == (ssize_t)sizeof(cutmsg)-1,
                "write before VMM loss");
            req(fsync(fd) == 0 && close(fd) == 0, "file sync before VMM loss");
            int dfd = open("/mnt/subdir", O_RDONLY | O_DIRECTORY);
            req(dfd >= 0 && fsync(dfd) == 0 && close(dfd) == 0, "directory sync before VMM loss");
            verify("/mnt/subdir/cut", cutmsg, 0620);
            return 0;
        }
        int fd = open(fresh, O_WRONLY | O_CREAT | O_EXCL, 0620);
        req(fd >= 0, "create guest file");
        req(write(fd, msg, sizeof(msg)-1) == (ssize_t)sizeof(msg)-1, "write guest file");
        req(fsync(fd) == 0, "guest file fsync");
        req(close(fd) == 0, "close guest file");
        int dfd = open("/mnt/subdir", O_RDONLY | O_DIRECTORY);
        req(dfd >= 0 && fsync(dfd) == 0 && close(dfd) == 0, "guest directory fsync");
    } else {
        req(!strcmp(argv[1], "ro"), "unknown mode");
        req(open(fresh, O_WRONLY | O_TRUNC) == -1 && errno == EROFS, "truncate is EROFS");
        req(open("/mnt/subdir/refused", O_WRONLY | O_CREAT | O_EXCL, 0600) == -1 && errno == EROFS, "create is EROFS");
        req(unlink(base) == -1 && errno == EROFS, "unlink is EROFS");
    }
    verify(fresh, msg, 0620);
    return 0;
}

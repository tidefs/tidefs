/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { fprintf(stderr, "%s:%d: %s (%s)\n", \
    __FILE__, __LINE__, #x, strerror(errno)); exit(1); } } while (0)

static struct stat attr(int fd, const char *path)
{
    struct stat s;
    CHECK(fstatat(fd, path, &s, AT_SYMLINK_NOFOLLOW) == 0);
    return s;
}

static int later(struct timespec a, struct timespec b)
{
    return a.tv_sec > b.tv_sec || (a.tv_sec == b.tv_sec && a.tv_nsec > b.tv_nsec);
}

int main(int argc, char **argv)
{
    struct stat s, old, sibling;
    struct statx sx;
    int fd, file, is_fault, is_old, create;
    char buf[64];
    const char expected[] = "ordinary named filesystem\n";
    const char child[] = "mkdir-new";

    CHECK(argc == 3);
    fd = open(argv[2], O_RDONLY | O_DIRECTORY);
    CHECK(fd >= 0);
    is_fault = !strcmp(argv[1], "dirfault");
    is_old = !strcmp(argv[1], "dirold");
    create = is_fault || !strcmp(argv[1], "dircreate");
    file = openat(fd, "subdir/ordinary", O_RDONLY);
    CHECK(file >= 0);
    CHECK(read(file, buf, sizeof(buf)) == sizeof(expected) - 1);
    CHECK(!memcmp(buf, expected, sizeof(expected) - 1));
    sibling = attr(fd, "subdir/ordinary");
    CHECK((sibling.st_mode & 0777) == 0640 && sibling.st_nlink == 1);
    old = attr(fd, "subdir");
    if (is_old || create) {
        CHECK(fstatat(fd, "subdir/mkdir-new", &s, 0) == -1 && errno == ENOENT);
        if (is_old) {
            CHECK(old.st_nlink == 2);
            return 0;
        }
        umask(027);
        CHECK(mkdirat(fd, "subdir/raw-\xff", 0777) == -1 && errno == EOPNOTSUPP);
        CHECK(fstatat(fd, "subdir/raw-\xff", &s, 0) == -1 && errno == ENOENT);
        if (is_fault) {
            CHECK(mkdirat(fd, "subdir/mkdir-new", 0777) == -1 && errno == EIO);
            CHECK(fstatat(fd, "subdir/ordinary", &s, 0) == -1 && errno == EIO);
            CHECK(fstatat(fd, "subdir/mkdir-new", &s, 0) == -1 && errno == EIO);
            CHECK(fstat(fd, &s) == -1 && errno == EIO);
            CHECK(openat(fd, "subdir", O_RDONLY | O_DIRECTORY) == -1 && errno == EIO);
            CHECK(lseek(file, 0, SEEK_SET) == 0);
            CHECK(read(file, buf, sizeof(buf)) == -1 && errno == EIO);
            return 0;
        }
        CHECK(mkdirat(fd, "subdir/mkdir-new", 0777) == 0);
        s = attr(fd, "subdir");
        CHECK(s.st_size == old.st_size + 1);
        CHECK(later(s.st_mtim, old.st_mtim) && later(s.st_ctim, old.st_ctim));
        CHECK(mkdirat(fd, "subdir/mkdir-new", 0777) == -1 && errno == EEXIST);
        s = attr(fd, "subdir/ordinary");
        CHECK(s.st_ino == sibling.st_ino && s.st_size == sibling.st_size);
        CHECK(!later(s.st_mtim, sibling.st_mtim) && !later(sibling.st_mtim, s.st_mtim));
    }
    s = attr(fd, "subdir");
    CHECK(s.st_nlink == 3);
    s = attr(fd, "subdir/mkdir-new");
    CHECK(S_ISDIR(s.st_mode) && (s.st_mode & 07777) == 0750);
    CHECK(s.st_nlink == 2 && s.st_uid == 0 && s.st_gid == 0);
    CHECK(statx(fd, "subdir/mkdir-new", 0, STATX_BTIME, &sx) == 0);
    if (strcmp(argv[1], "dirfuse")) {
        CHECK(sx.stx_mask & STATX_BTIME);
        CHECK(sx.stx_btime.tv_sec == s.st_mtim.tv_sec && sx.stx_btime.tv_nsec == s.st_mtim.tv_nsec);
    }
    int sub = openat(fd, "subdir", O_RDONLY | O_DIRECTORY);
    CHECK(sub >= 0);
    DIR *dir = fdopendir(sub);
    CHECK(dir);
    int dirs = 0, files = 0;
    struct dirent *entry;
    errno = 0;
    while ((entry = readdir(dir))) {
        if (!strcmp(entry->d_name, child)) {
            CHECK(entry->d_ino == s.st_ino && entry->d_type == DT_DIR);
            dirs++;
        }
        if (!strcmp(entry->d_name, "ordinary"))
            files++;
    }
    CHECK(errno == 0 && dirs == 1 && files == 1);
    CHECK(closedir(dir) == 0);
    printf("M3:ordinary-directory-inode=%llu\n", (unsigned long long)s.st_ino);
    return 0;
}

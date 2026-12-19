/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <unistd.h>

#define CHECK(x) do { if (!(x)) { fprintf(stderr, "%s:%d: %s (%s)\n", \
    __FILE__, __LINE__, #x, strerror(errno)); exit(1); } } while (0)

static struct stat attr(int fd, const char *path)
{
    struct stat s;
    CHECK(fstatat(fd, path, &s, AT_SYMLINK_NOFOLLOW) == 0);
    return s;
}

static int create_child(int fd, const char *path, int regular)
{
    if (!regular)
        return mkdirat(fd, path, 0777);
    int child = openat(fd, path, O_WRONLY | O_CREAT | O_TRUNC, 0666);
    return child < 0 ? child : close(child);
}

static int later(struct timespec a, struct timespec b)
{
    return a.tv_sec > b.tv_sec || (a.tv_sec == b.tv_sec && a.tv_nsec > b.tv_nsec);
}

static void seeded_files(int fd, int count, int seed)
{
    const size_t width = count >= 16 ? 225 : 222;
    char path[7 + 225 + 1];
    memcpy(path, "subdir/", 7);
    memset(path + 7, 'z', width);
    path[7 + width] = 0;
    for (int i = 0; i < count; ++i) {
        path[7 + width - 2] = (char)('0' + i / 10);
        path[7 + width - 1] = (char)('0' + i % 10);
        if (seed)
            CHECK(create_child(fd, path, 1) == 0);
        struct stat s = attr(fd, path);
        CHECK(S_ISREG(s.st_mode) && s.st_size == 0 && s.st_nlink == 1);
    }
}

static void read_moved(int fd)
{
    const char expected[] = "ordinary named filesystem\n";
    char buf[64];
    CHECK(pread(fd, buf, sizeof(buf), 0) == sizeof(expected) - 1);
    CHECK(!memcmp(buf, expected, sizeof(expected) - 1));
}

static int check_rename(int fd, const char *phase, int fill)
{
    const char *from = "subdir/ordinary";
    const char *to = "subdir/moved-new";
    struct stat s, file, before, parent;
    int fault = !strcmp(phase, "dirfault");
    int old = !strcmp(phase, "dirold");
    int live = fault || !strcmp(phase, "dircreate");
    int pin = -1;

    if (live || old) {
        CHECK(fstatat(fd, to, &s, 0) == -1 && errno == ENOENT);
        pin = openat(fd, from, O_RDONLY);
        CHECK(pin >= 0 && fstat(pin, &before) == 0);
        read_moved(pin);
        if (old) {
            printf("M3:ordinary-old-inode=%llu\n", (unsigned long long)before.st_ino);
            return 0;
        }
        parent = attr(fd, "subdir");
        CHECK(parent.st_size == 1 + fill);
        CHECK(renameat2(fd, from, fd, "subdir/z", RENAME_EXCHANGE) == -1);
        if (fault) {
            CHECK(renameat(fd, from, fd, to) == -1 && errno == EIO);
            CHECK(fstat(pin, &s) == -1 && errno == EIO);
            CHECK(fstatat(fd, to, &s, 0) == -1 && errno == EIO);
            return 0;
        }
        CHECK(renameat2(fd, from, fd, to, RENAME_NOREPLACE) == 0);
        s = attr(fd, "subdir");
        CHECK(s.st_size == parent.st_size && s.st_nlink == parent.st_nlink);
        CHECK(later(s.st_mtim, parent.st_mtim) && later(s.st_ctim, parent.st_ctim));
    }
    CHECK(fstatat(fd, from, &s, 0) == -1 && errno == ENOENT);
    s = attr(fd, to);
    CHECK(S_ISREG(s.st_mode) && (s.st_mode & 0777) == 0640 && s.st_nlink == 1);
    int moved = openat(fd, to, O_RDONLY);
    CHECK(moved >= 0);
    read_moved(moved);
    if (pin >= 0) {
        read_moved(pin);
        CHECK(fstat(pin, &file) == 0 && file.st_ino == s.st_ino && s.st_ino == before.st_ino);
        CHECK(s.st_size == before.st_size && !later(s.st_mtim, before.st_mtim));
        CHECK(later(s.st_ctim, before.st_ctim));
        CHECK(close(pin) == 0);
    }
    CHECK(close(moved) == 0);
    printf("M3:ordinary-created-inode=%llu\n", (unsigned long long)s.st_ino);
    return 0;
}

static int check_unlink(int fd, const char *phase, int fill)
{
    const char *name = "subdir/ordinary";
    int fault = !strcmp(phase, "dirfault");
    int old = !strcmp(phase, "dirold");
    int live = fault || !strcmp(phase, "dircreate");
    struct stat s, before, parent;
    unsigned long long id = 3; /* seed uses the root, subdir, then ordinary */

    if (live || old) {
        int pin = openat(fd, name, O_RDONLY);
        CHECK(pin >= 0 && fstat(pin, &before) == 0);
        read_moved(pin);
        id = before.st_ino;
        if (old) {
            printf("M3:ordinary-old-inode=%llu\n", id);
            CHECK(close(pin) == 0);
            return 0;
        }
        parent = attr(fd, "subdir");
        CHECK(parent.st_size == 1 + fill);
        int writer = openat(fd, name, O_WRONLY);
        CHECK(writer >= 0);
        if (fault) {
            // A failed selector write fences the mount; it never installs
            // a writable detached pin for either held descriptor.
            CHECK(unlinkat(fd, name, 0) == -1 && errno == EIO);
            CHECK(fstat(pin, &s) == -1 && errno == EIO);
            CHECK(fstat(writer, &s) == -1 && errno == EIO);
            CHECK(close(writer) == 0 && close(pin) == 0);
            return 0;
        }
        CHECK(unlinkat(fd, name, 0) == 0);
        CHECK(fstatat(fd, name, &s, 0) == -1 && errno == ENOENT);
        CHECK(fstat(pin, &s) == 0 && s.st_nlink == 0 && s.st_ino == before.st_ino);
        CHECK(s.st_size == before.st_size && !later(s.st_mtim, before.st_mtim));
        CHECK(later(s.st_ctim, before.st_ctim));
        read_moved(pin);
        CHECK(fstat(writer, &s) == 0 && s.st_nlink == 0 && s.st_ino == before.st_ino);
        CHECK(fsync(writer) == 0 && close(writer) == 0);
        CHECK(fsync(pin) == 0 && close(pin) == 0);
        s = attr(fd, "subdir");
        CHECK(s.st_size == fill && s.st_nlink == parent.st_nlink);
        CHECK(later(s.st_mtim, parent.st_mtim) && later(s.st_ctim, parent.st_ctim));
    }
    CHECK(openat(fd, name, O_RDONLY) == -1 && errno == ENOENT);
    if (strcmp(phase, "dirfuse"))
        CHECK(attr(fd, "subdir").st_size == fill);
    printf("M3:ordinary-created-inode=%llu\n", id);
    return 0;
}

static const char empty_dir[] = "subdir/remove-empty";

static int check_rmdir(int fd, const char *phase, int fill)
{
    const int fault = !strcmp(phase, "dirfault");
    const int old = !strcmp(phase, "dirold");
    const int live = fault || !strcmp(phase, "dircreate");
    unsigned long long id = 4 + fill;
    struct stat s, before, parent;
    int sibling = openat(fd, "subdir/ordinary", O_RDONLY);
    CHECK(sibling >= 0);
    read_moved(sibling);
    CHECK(close(sibling) == 0);

    if (live || old) {
        int pin = openat(fd, empty_dir, O_RDONLY | O_DIRECTORY);
        CHECK(pin >= 0 && fstat(pin, &before) == 0);
        CHECK(S_ISDIR(before.st_mode) && before.st_nlink == 2);
        id = before.st_ino;
        parent = attr(fd, "subdir");
        CHECK(parent.st_size == 2 + fill && parent.st_nlink == 3);
        if (old) {
            printf("M3:ordinary-old-inode=%llu\n", id);
            CHECK(close(pin) == 0);
            return 0;
        }
        CHECK(unlinkat(fd, "subdir", AT_REMOVEDIR) == -1 && errno == ENOTEMPTY);
        CHECK(unlinkat(fd, "subdir/ordinary", AT_REMOVEDIR) == -1 && errno == ENOTDIR);
        CHECK(unlinkat(fd, "subdir/absent-empty", AT_REMOVEDIR) == -1 && errno == ENOENT);
        CHECK(attr(fd, "subdir").st_nlink == 3);
        if (fault) {
            CHECK(unlinkat(fd, empty_dir, AT_REMOVEDIR) == -1 && errno == EIO);
            CHECK(fstat(pin, &s) == -1 && errno == EIO);
            CHECK(close(pin) == 0);
            return 0;
        }
        CHECK(unlinkat(fd, empty_dir, AT_REMOVEDIR) == 0);
        CHECK(fstat(pin, &s) == 0 && s.st_nlink == 0 && s.st_ino == before.st_ino);
        CHECK(later(s.st_ctim, before.st_ctim));
        /* glibc readdir hides ENOENT on a dead directory. Check Linux. */
        char entries[1024];
        CHECK(syscall(SYS_getdents64, pin, entries, sizeof(entries)) == -1 && errno == ENOENT);
        CHECK(close(pin) == 0);
        s = attr(fd, "subdir");
        CHECK(later(s.st_mtim, parent.st_mtim) && later(s.st_ctim, parent.st_ctim));
    }
    CHECK(fstatat(fd, empty_dir, &s, 0) == -1 && errno == ENOENT);
    s = attr(fd, "subdir");
    CHECK(s.st_nlink == 2);
    if (strcmp(phase, "dirfuse"))
        CHECK(s.st_size == 1 + fill);
    printf("M3:ordinary-created-inode=%llu\n", id);
    return 0;
}

static const char replaced_path[] = "subdir/replace-new";

static void check_displaced(int fd)
{
    char data[8192];
    CHECK(pread(fd, data, sizeof(data), 0) == sizeof(data));
    for (size_t i = 0; i < sizeof(data); ++i)
        CHECK(data[i] == 'V');
}

static int check_replace(int fd, const char *phase, int fill)
{
    const char *from = "subdir/ordinary";
    struct stat s, source_before, victim_before, parent;
    int fault = !strcmp(phase, "dirfault");
    int old = !strcmp(phase, "dirold");
    int live = fault || !strcmp(phase, "dircreate");
    int victim = -1, source = -1;

    if (live || old) {
        source = openat(fd, from, O_RDONLY);
        victim = openat(fd, replaced_path, O_RDONLY);
        CHECK(source >= 0 && victim >= 0);
        CHECK(fstat(source, &source_before) == 0 && fstat(victim, &victim_before) == 0);
        CHECK(source_before.st_ino != victim_before.st_ino && victim_before.st_nlink == 1);
        read_moved(source);
        check_displaced(victim);
        if (old) {
            printf("M3:ordinary-old-inode=%llu\n", (unsigned long long)source_before.st_ino);
            return 0;
        }
        parent = attr(fd, "subdir");
        CHECK(parent.st_size == 2 + fill);
        CHECK(renameat2(fd, from, fd, replaced_path, RENAME_NOREPLACE) == -1 && errno == EEXIST);
        int writer = openat(fd, replaced_path, O_WRONLY);
        CHECK(writer >= 0 && renameat(fd, from, fd, replaced_path) == -1 && errno == EOPNOTSUPP);
        CHECK(close(writer) == 0 && attr(fd, replaced_path).st_ino == victim_before.st_ino);
        if (fault) {
            CHECK(renameat(fd, from, fd, replaced_path) == -1 && errno == EIO);
            CHECK(fstat(victim, &s) == -1 && errno == EIO);
            CHECK(fstat(source, &s) == -1 && errno == EIO);
            return 0;
        }
        CHECK(renameat(fd, from, fd, replaced_path) == 0);
        CHECK(fstat(victim, &s) == 0 && s.st_ino == victim_before.st_ino && s.st_nlink == 0);
        CHECK(s.st_size == victim_before.st_size && later(s.st_ctim, victim_before.st_ctim));
        check_displaced(victim);
        CHECK(fsync(victim) == 0 && close(victim) == 0);
        s = attr(fd, "subdir");
        CHECK(s.st_size == 1 + fill && s.st_nlink == parent.st_nlink);
        CHECK(later(s.st_mtim, parent.st_mtim) && later(s.st_ctim, parent.st_ctim));
        CHECK(fstat(source, &s) == 0 && s.st_ino == source_before.st_ino && s.st_nlink == 1);
        CHECK(later(s.st_ctim, source_before.st_ctim));
        read_moved(source);
        CHECK(close(source) == 0);
    }
    CHECK(openat(fd, from, O_RDONLY) == -1 && errno == ENOENT);
    s = attr(fd, replaced_path);
    CHECK(s.st_nlink == 1 && (s.st_mode & 0777) == 0640);
    if (live)
        CHECK(s.st_ino == source_before.st_ino);
    source = openat(fd, replaced_path, O_RDONLY);
    CHECK(source >= 0);
    read_moved(source);
    CHECK(close(source) == 0);
    if (strcmp(phase, "dirfuse"))
        CHECK(attr(fd, "subdir").st_size == 1 + fill);
    printf("M3:ordinary-created-inode=%llu\n", (unsigned long long)s.st_ino);
    return 0;
}

static int create_node(int fd, const char *path, int regular, const char *target)
{
    return target ? symlinkat(target, fd, path) : create_child(fd, path, regular);
}

int main(int argc, char **argv)
{
    struct stat s, old, sibling;
    struct statx sx;
    int fd, file, is_fault, is_old, create, regular;
    char buf[64];
    const char expected[] = "ordinary named filesystem\n";
    const char *child, *path;

    if (argc == 3 && !strcmp(argv[1], "dirsync")) {
        /* A fenced mount also fails getattr; don't mask the fsync result. */
        if (strcmp(argv[2], "fenced"))
            CHECK(fstat(8, &s) == 0 && S_ISDIR(s.st_mode));
        int rc = fsync(8);
        int error = rc < 0 ? errno : 0;
        fprintf(stderr, "M3:dirsync rc=%d errno=%d (%s)\n", rc, error, strerror(error));
        if (!strcmp(argv[2], "fenced"))
            CHECK(rc == -1 && error == EIO);
        else
            CHECK(!strcmp(argv[2], "ready") && rc == 0);
        return 0;
    }

    CHECK(argc == 5);
    int fill = atoi(argv[4]);
    CHECK(fill == 0 || fill == 4 || fill == 5 || fill == 16 || fill == 20 || fill == 36);
    regular = !strcmp(argv[3], "regular");
    int symbolic = !strcmp(argv[3], "symlink");
    char max_target[4096];
    const char *target = NULL;
    if (symbolic) {
        memset(max_target, 'z', sizeof(max_target)-1);
        max_target[0] = (char)0xff;
        max_target[sizeof(max_target)-1] = 0;
        target = fill ? max_target : "./ordinary";
    }
    int rename = !strcmp(argv[3], "rename");
    int unlink = !strcmp(argv[3], "unlink");
    int replace = !strcmp(argv[3], "replace");
    int rmdir = !strcmp(argv[3], "rmdir");
    CHECK(regular || symbolic || rename || unlink || replace || rmdir || !strcmp(argv[3], "directory"));
    child = symbolic ? "symlink-new" : regular ? "create-new" : "mkdir-new";
    path = symbolic ? "subdir/symlink-new" : regular ? "subdir/create-new" : "subdir/mkdir-new";
    fd = open(argv[2], O_RDONLY | O_DIRECTORY);
    CHECK(fd >= 0);
    if (!strcmp(argv[1], "dirseed")) {
        seeded_files(fd, fill, 1);
        if (replace) {
            char data[8192];
            memset(data, 'V', sizeof(data));
            int victim = openat(fd, replaced_path, O_CREAT | O_EXCL | O_WRONLY, 0600);
            CHECK(victim >= 0 && write(victim, data, sizeof(data)) == sizeof(data));
            CHECK(fsync(victim) == 0 && close(victim) == 0);
        }
        if (rmdir)
            CHECK(mkdirat(fd, empty_dir, 0750) == 0);
        CHECK(attr(fd, "subdir").st_size == 1 + fill + replace + rmdir);
        return 0;
    }
    seeded_files(fd, fill, 0);
    if (rmdir)
        return check_rmdir(fd, argv[1], fill);
    if (replace)
        return check_replace(fd, argv[1], fill);
    if (unlink)
        return check_unlink(fd, argv[1], fill);
    if (rename)
        return check_rename(fd, argv[1], fill);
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
        CHECK(fstatat(fd, path, &s, AT_SYMLINK_NOFOLLOW) == -1 && errno == ENOENT);
        if (is_old) {
            CHECK(old.st_nlink == 2);
            return 0;
        }
        umask(027);
        if (symbolic) {
            char overlong[4097];
            memset(overlong, 'z', sizeof(overlong)-1);
            overlong[sizeof(overlong)-1] = 0;
            CHECK(symlinkat(overlong, fd, path) == -1 && errno == ENAMETOOLONG);
            /* Linux rejects an empty target during the pathname copy. */
            CHECK(symlinkat("", fd, path) == -1 && errno == ENOENT);
            CHECK(fstatat(fd, path, &s, AT_SYMLINK_NOFOLLOW) == -1 && errno == ENOENT);
        }
        CHECK(create_node(fd, "subdir/raw-\xff", regular, target) == -1 && errno == EOPNOTSUPP);
        CHECK(fstatat(fd, "subdir/raw-\xff", &s, 0) == -1 && errno == ENOENT);
        if (is_fault) {
            CHECK(create_node(fd, path, regular, target) == -1 && errno == EIO);
            CHECK(fstatat(fd, "subdir/ordinary", &s, 0) == -1 && errno == EIO);
            CHECK(fstatat(fd, path, &s, 0) == -1 && errno == EIO);
            CHECK(fstat(fd, &s) == -1 && errno == EIO);
            CHECK(openat(fd, "subdir", O_RDONLY | O_DIRECTORY) == -1 && errno == EIO);
            CHECK(lseek(file, 0, SEEK_SET) == 0);
            CHECK(read(file, buf, sizeof(buf)) == -1 && errno == EIO);
            return 0;
        }
        CHECK(create_node(fd, path, regular, target) == 0);
        s = attr(fd, "subdir");
        CHECK(s.st_size == old.st_size + 1);
        CHECK(later(s.st_mtim, old.st_mtim) && later(s.st_ctim, old.st_ctim));
        if (regular) {
            CHECK(openat(fd, path, O_WRONLY | O_CREAT | O_EXCL, 0666) == -1 && errno == EEXIST);
        } else {
            CHECK(create_node(fd, path, regular, target) == -1 && errno == EEXIST);
        }
        s = attr(fd, "subdir/ordinary");
        CHECK(s.st_ino == sibling.st_ino && s.st_size == sibling.st_size);
        CHECK(!later(s.st_mtim, sibling.st_mtim) && !later(sibling.st_mtim, s.st_mtim));
    }
    s = attr(fd, "subdir");
    CHECK(s.st_size == 2 + fill);
    CHECK(s.st_nlink == (regular || symbolic ? 2 : 3));
    s = attr(fd, path);
    CHECK(symbolic ? S_ISLNK(s.st_mode) : regular ? S_ISREG(s.st_mode) : S_ISDIR(s.st_mode));
    CHECK((s.st_mode & 07777) == (symbolic ? 0777 : regular ? 0640 : 0750));
    CHECK(s.st_nlink == (regular || symbolic ? 1 : 2) && s.st_uid == 0 && s.st_gid == 0);
    if (regular) {
        CHECK(s.st_size == 0 && s.st_blocks == 0);
        int empty = openat(fd, path, O_RDONLY);
        CHECK(empty >= 0 && read(empty, buf, sizeof(buf)) == 0);
        if (create)
            CHECK(fsync(empty) == 0);
        CHECK(close(empty) == 0);
    }
    if (symbolic) {
        char link_bytes[sizeof(max_target)];
        size_t len = strlen(target);
        CHECK(s.st_size == (off_t)len && s.st_blocks == 0);
        memset(link_bytes, 0x55, sizeof(link_bytes));
        CHECK(readlinkat(fd, path, link_bytes, sizeof(link_bytes)) == (ssize_t)len);
        CHECK(!memcmp(link_bytes, target, len) && link_bytes[len] == 0x55);
        int handle = openat(fd, path, O_PATH | O_NOFOLLOW);
        CHECK(handle >= 0 && fstat(handle, &old) == 0 && old.st_ino == s.st_ino);
        CHECK(readlinkat(handle, "", link_bytes, 2) == 2 && !memcmp(link_bytes, target, 2));
        CHECK(close(handle) == 0);
        if (!fill) {
            struct stat followed;
            CHECK(fstatat(fd, path, &followed, 0) == 0 && followed.st_ino == sibling.st_ino);
        }
    }
    CHECK(statx(fd, path, AT_SYMLINK_NOFOLLOW, STATX_BTIME, &sx) == 0);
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
            CHECK(entry->d_ino == s.st_ino && entry->d_type == (symbolic ? DT_LNK : regular ? DT_REG : DT_DIR));
            dirs++;
        }
        if (!strcmp(entry->d_name, "ordinary"))
            files++;
    }
    CHECK(errno == 0 && dirs == 1 && files == 1);
    CHECK(closedir(dir) == 0);
    printf("M3:ordinary-created-inode=%llu\n", (unsigned long long)s.st_ino);
    return 0;
}

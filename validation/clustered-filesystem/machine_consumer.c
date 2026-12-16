// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <string.h>
#include <stdint.h>
#include <limits.h>
#include <dirent.h>
#include <sys/syscall.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

#define SOURCE "/mnt/source"
#define DEST "/mnt/destination"
static const char pattern[] = "canonical filesystem seed contents";

static const char patch[] = "QUORUM";
#define AT 7
#define SEED_LEN ((sizeof(pattern) - 1) * 13)
#define GROW 33

enum edit { RENAME, OVERWRITE, RESIZE };

static int content(int fd, enum edit operation, const char *check)
{
    char buf[SEED_LEN + GROW + 1], expected[sizeof(buf) - 1] = {0};
    size_t size = SEED_LEN + (operation == RESIZE ? GROW : 0);
    ssize_t n = pread(fd, buf, sizeof(buf), 0);
    if (n < 0) {
        perror(check);
        return -1;
    }
    if (n != (ssize_t)size) {
        fprintf(stderr, "%s: read %zd bytes, expected %zu\n", check, n, size);
        return -1;
    }
    for (size_t i = 0; i < 13; i++)
        memcpy(expected + i * (sizeof(pattern) - 1), pattern, sizeof(pattern) - 1);
    if (operation == OVERWRITE)
        memcpy(expected + AT, patch, sizeof(patch) - 1);
    if (memcmp(buf, expected, size)) {
        fprintf(stderr, "%s: payload mismatch\n", check);
        return -1;
    }
    return 0;
}

static int after_edit(int prior, enum edit operation)
{
    struct stat a, b;
    int fd = open(operation != RENAME ? SOURCE : DEST, O_RDONLY);
    if (fd < 0) {
        perror("open edited file");
        return -1;
    }
    if (fstat(fd, &a)) {
        perror("fstat fresh descriptor");
        return -1;
    }
    if (content(fd, operation, "pread fresh descriptor"))
        return -1;
    if (prior >= 0) {
        if (content(prior, operation, "pread retained descriptor"))
            return -1;
        if (fstat(prior, &b)) {
            perror("fstat retained descriptor");
            return -1;
        }
        if (a.st_ino != b.st_ino) {
            fputs("fresh and retained inode numbers differ\n", stderr);
            return -1;
        }
    }
    if (close(fd)) {
        perror("close fresh descriptor");
        return -1;
    }
    if (stat(operation != RENAME ? DEST : SOURCE, &b) != -1) {
        fputs("unexpected name present after edit\n", stderr);
        return -1;
    }
    if (errno != ENOENT) {
        perror("stat expected missing name");
        return -1;
    }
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

static int rejected(const char *op, ssize_t rc)
{
    const int error = errno;
    if (rc == -1 && error == EIO)
        return 0;
    fprintf(stderr, "minority %s: expected EIO, got result %zd with errno %d\n", op, rc, error);
    return -1;
}

static int stopped(const char *op, ssize_t rc)
{
    const int error = errno;
    if (rc == -1 && (error == EIO || error == ESHUTDOWN))
        return 0;
    fprintf(stderr, "stopped %s: got result %zd with errno %d\n", op, rc, error);
    return -1;
}

static int blocked_directory(int dir, int recalled);

static int native_owner_loss(void)
{
    struct stat attr;
    char byte = 'X';
    int fd = open(SOURCE, O_RDONLY);
    int dir = open("/mnt", O_RDONLY | O_DIRECTORY);

    if (fd < 0 || dir < 0 || stat(SOURCE, &attr) || stat(DEST, &attr) != -1
        || errno != ENOENT || content(fd, RENAME, "pread seed file"))
        return 1;
    marker("FS-READY-WRITE");
    if (require_command("MUTATE\n") || stopped("rename", rename(SOURCE, DEST))
        || require_command("CHECK\n") || stopped("held pread", pread(fd, &byte, 1, 0))
        || byte != 'X' || stopped("held fstat", fstat(fd, &attr))
        || stopped("positive name", stat(SOURCE, &attr))
        || stopped("negative name", stat(DEST, &attr))
        || stopped("held directory sync", fsync(dir)) || close(fd) || close(dir))
        return 1;
    return 0;
}

#include "fault-native-dirent.h"

static int native_recall(int fault)
{
    int fd = open(SOURCE, O_RDONLY);
    int dir = open("/mnt", O_RDONLY | O_DIRECTORY);

    if (fd < 0 || dir < 0 || content(fd, RENAME, "pread seed file"))
        return 1;
    marker("FS-READY-WRITE");
    if (require_command("MUTATE\n") || rename(SOURCE, DEST) || fsync(dir)
        || after_edit(fd, RENAME) || close(fd))
        return 1;
    marker("FS-ACKED-EDIT");
    if ((fault ? deferred_dirent_fault(dir) : require_command("DETACHED\n"))
        || stopped("detached directory sync", fsync(dir))
        || blocked_directory(dir, 1))
        return 1;
    marker("FS-NATIVE-DETACHED-DIR-REFUSED");
    if (require_command("CLOSE\n") || close(dir))
        return 1;
    marker("FS-NATIVE-DIR-CLOSED");
    return 0;
}

/* Exercise the Linux ABI, including short buffers and opaque resume cookies. */
struct record64 {
    uint64_t ino;
    int64_t next;
    unsigned short len;
    unsigned char type;
    char name[];
};

static int one_entry(int dir, const char *want, unsigned char type, uint64_t ino,
                     int64_t *next_inout)
{
    union {
        char bytes[32];
        struct record64 entry;
    } u;
    const size_t count = strlen(want) <= 2 ? 24 : sizeof(u.bytes);
    errno = 0;
    long n = syscall(SYS_getdents64, dir, u.bytes, count);
    if (n != (long)count || u.entry.len != count || u.entry.type != type
        || u.entry.ino != ino || memchr(u.entry.name, 0, count - 19) == NULL
        || strcmp(u.entry.name, want) || u.entry.next <= *next_inout) {
        fprintf(stderr, "getdents64 expected %s (%zu bytes), got %ld, errno %d\n",
                want, count, n, errno);
        return -1;
    }
    *next_inout = u.entry.next;
    return 0;
}

static int blocked_directory(int dir, int recalled)
{
    unsigned char bytes[32];
    const off_t prior = recalled ? 0 : lseek(dir, 0, SEEK_CUR);
    if (prior < 0)
        return -1;
    memset(bytes, 0xa5, sizeof(bytes));
    const ssize_t result = syscall(SYS_getdents64, dir, bytes, sizeof(bytes));
    if (recalled ? stopped("held getdents64", result) : rejected("held getdents64", result))
        return -1;
    for (size_t i = 0; i < sizeof(bytes); ++i)
        if (bytes[i] != 0xa5)
            return -1;
    return recalled || lseek(dir, 0, SEEK_CUR) == prior ? 0 : -1;
}

/* The dot record crosses two pages. Neither needs to be present in the
 * destination beforehand, and faulting its tail must not consume a cookie. */
static int directory_user_pages(int dir, uint64_t ino)
{
    const long page = sysconf(_SC_PAGESIZE);
    if (page < 24)
        return -1;
    char *map = mmap(NULL, 2 * page, PROT_READ | PROT_WRITE,
                     MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
    if (map == MAP_FAILED)
        return -1;
    char *dest = map + page - 8;
    int rc = -1;
    if (mprotect(map + page, page, PROT_NONE))
        goto out;
    errno = 0;
    if (syscall(SYS_getdents64, dir, dest, 24) != -1 || errno != EFAULT
        || lseek(dir, 0, SEEK_CUR) != 0 || mprotect(map + page, page, PROT_READ | PROT_WRITE))
        goto out;
    if (syscall(SYS_getdents64, dir, dest, 24) != 24)
        goto out;
    struct record64 *r = (void *)dest;
    if (r->ino != ino || r->type != DT_DIR || r->len != 24 || r->next != 1
        || r->name[0] != '.' || r->name[1] || lseek(dir, 0, SEEK_SET) != 0)
        goto out;
    rc = 0;
out:
    if (munmap(map, 2 * page))
        return -1;
    return rc;
}

static int directory_cursor(int native)
{
    int64_t cookie = 0;
    char bytes[32];
    struct stat attr, root;
    int dir = open("/mnt", O_RDONLY | O_DIRECTORY);

    if (dir < 0 || fstat(dir, &root) || stat(SOURCE, &attr)
        || (native && directory_user_pages(dir, root.st_ino)) || one_entry(dir, ".", DT_DIR, root.st_ino, &cookie)
        || one_entry(dir, "..", DT_DIR, root.st_ino, &cookie))
        return 1;
    const int64_t resume = cookie;
    marker("FS-READY-WRITE");
    if (require_command("MUTATE\n") || rename(SOURCE, DEST) || fsync(dir))
        return 1;
    marker("FS-ACKED-EDIT");
    if (require_command("MINORITY\n") || blocked_directory(dir, 0))
        return 1;
    marker("FS-MINORITY-REFUSED");
    if (require_command("CHECK\n") || one_entry(dir, "source", DT_REG, attr.st_ino, &cookie)
        || syscall(SYS_getdents64, dir, bytes, sizeof(bytes)) != 0
        || lseek(dir, resume, SEEK_SET) != resume)
        return 1;
    cookie = resume;
    if (one_entry(dir, "source", DT_REG, attr.st_ino, &cookie) || after_edit(-1, RENAME))
        return 1;
    marker("FS-SURVIVING-QUORUM-EXACT");
    if (require_command("CHECK\n") || close(dir))
        return 1;
    dir = open("/mnt", O_RDONLY | O_DIRECTORY);
    cookie = 0;
    if (dir < 0 || one_entry(dir, ".", DT_DIR, root.st_ino, &cookie)
        || one_entry(dir, "..", DT_DIR, root.st_ino, &cookie)
        || one_entry(dir, "destination", DT_REG, attr.st_ino, &cookie)
        || syscall(SYS_getdents64, dir, bytes, sizeof(bytes)) != 0 || close(dir))
        return 1;
    marker("FS-COLD-QUORUM-EXACT");
    return 0;
}

int main(int argc, char **argv)
{
    if (argc < 2 || argc > 4 || (argc == 4 && strcmp(argv[3], "reuse")
                                      && strcmp(argv[3], "split")
                                      && strcmp(argv[3], "warm-reply")
                                      && strcmp(argv[3], "minority")
                                      && strcmp(argv[3], "native-minority")))
        return 2;
    int reuse = argc == 4 && !strcmp(argv[3], "reuse");
    int split = argc == 4 && !strcmp(argv[3], "split");
    int warm_reply = argc == 4 && !strcmp(argv[3], "warm-reply");
    int minority = argc == 4 && !strcmp(argv[3], "minority");
    int native_minority = argc == 4 && !strcmp(argv[3], "native-minority");
    enum edit operation = RENAME;
    if (argc >= 3 && !strcmp(argv[2], "overwrite"))
        operation = OVERWRITE;
    else if (argc >= 3 && !strcmp(argv[2], "resize"))
        operation = RESIZE;
    else if (argc >= 3 && strcmp(argv[2], "rename"))
        return 2;
    if (!strcmp(argv[1], "native-owner-loss"))
        return native_owner_loss();
    if (!strcmp(argv[1], "directory-cursor"))
        return directory_cursor(0);
    if (!strcmp(argv[1], "native-directory-cursor"))
        return directory_cursor(1);
    if (!strcmp(argv[1], "native-recall"))
        return native_recall(0);
    if (!strcmp(argv[1], "native-recall-fault"))
        return native_recall(1);
    if (!strcmp(argv[1], "replacement")) {
        if (after_edit(-1, operation))
            return 3;
        marker("FS-REPLACEMENT-EXACT");
        return 0;
    }
    int replay = !strcmp(argv[1], "lost-replay");
    int lost = replay || !strcmp(argv[1], "lost");
    if (!lost && strcmp(argv[1], "first"))
        return 4;
    int fd = open(SOURCE, operation != RENAME ? O_RDWR : O_RDONLY);
    if (fd < 0 || content(fd, RENAME, "pread seed file"))
        return 5;
    int syncfd = operation == RENAME ? open("/mnt", O_RDONLY | O_DIRECTORY) : fd;
    if (syncfd < 0 || (minority && (operation != OVERWRITE || lost)))
        return 5;
    if (native_minority && (operation != RENAME || lost))
        return 5;
    int dir = minority ? open("/mnt", O_RDONLY | O_DIRECTORY) : -1;
    if (minority && dir < 0)
        return 5;
    marker("FS-READY-WRITE");
    if (reuse || split) {
        if (operation != OVERWRITE || (lost && !replay) || require_command("WARM\n"))
            return 11;
        for (int i = 1; i <= (split ? 5 : 7); ++i) {
            char data[6] = {'P', 'R', 'E', 'F', 'I', '0' + i};
            if (pwrite(fd, data, sizeof(data), AT) != sizeof(data) || fsync(fd))
                return 11;
        }
        marker("FS-PREFIX-SYNCED");
        if (split) {
            if (require_command("CROSS\n") || pwrite(fd, "PREFI6", 6, AT) != 6 || fsync(fd))
                return 11;
            marker("FS-CROSS-SYNCED");
        }
    }
    if (warm_reply) {
        if (operation != OVERWRITE || !lost || require_command("WARM\n")
            || pwrite(fd, "FIRST!", 6, AT) != 6 || fsync(fd))
            return 12;
        marker("FS-WARM-REPLY");
    } else if (require_command("MUTATE\n")) {
        return 6;
    }
    ssize_t result;
    switch (operation) {
    case OVERWRITE: result = pwrite(fd, patch, sizeof(patch) - 1, AT); break;
    case RESIZE: result = ftruncate(fd, SEED_LEN + GROW); break;
    default: result = rename(SOURCE, DEST); break;
    }
    if (lost) {
        char byte;
        if (result != -1 || errno != EIO || pread(fd, &byte, 1, 0) != -1 || errno != EIO)
            return 9;
        marker("FS-EDIT-REPLY-LOST");
        if (replay) {
            if (require_command("MINORITY\n") || rejected("pending fsync", fsync(syncfd))
                || rejected("pending pread", pread(fd, &byte, 1, 0)))
                return 14;
            marker("FS-PENDING-MINORITY-REFUSED");
        }
    } else {
        if (result != (operation == OVERWRITE ? (ssize_t)sizeof(patch) - 1 : 0) || fsync(syncfd))
            return 6;
        if (native_minority && after_edit(fd, operation))
            return 6;
        marker("FS-ACKED-EDIT");
    }
    if (native_minority) {
        char byte = 'X';
        struct stat attr;
        if (require_command("MINORITY\n")
            || rejected("warm positive name", stat(DEST, &attr))
            || rejected("warm negative name", stat(SOURCE, &attr))
            || rejected("held pread", pread(fd, &byte, 1, AT)) || byte != 'X'
            || rejected("held fstat", fstat(fd, &attr))
            || rejected("held file fsync", fsync(fd))
            || rejected("held directory fsync", fsync(syncfd)))
            return 13;
        marker("FS-MINORITY-REFUSED");
    }
    if (minority) {
        char byte = 'X';
        if (require_command("MINORITY\n")
            || rejected("pread", pread(fd, &byte, 1, AT)) || byte != 'X'
            || rejected("pwrite", pwrite(fd, "BROKEN", 6, AT))
            || rejected("fsync(file)", fsync(fd))
            || rejected("fsync(directory)", fsync(dir)))
            return 13;
        marker("FS-MINORITY-REFUSED");
    }
    if (require_command("CHECK\n"))
        return 7;
    if (fsync(syncfd)) {
        perror("fsync after quorum recovery");
        return 7;
    }
    if (minority && fsync(dir)) {
        perror("fsync directory after quorum recovery");
        return 7;
    }
    if (lost && operation == RESIZE) {
        errno = 0;
        if (pwrite(fd, "NO", 2, 0) != -1 || errno != EIO)
            return 10;
    }
    if (after_edit(fd, operation))
        return 7;
    marker("FS-SURVIVING-QUORUM-EXACT");
    if (require_command("CHECK\n") || after_edit(fd, operation) || fsync(syncfd)
        || (dir >= 0 && close(dir)) || (syncfd != fd && close(syncfd)) || close(fd))
        return 8;
    marker("FS-COLD-QUORUM-EXACT");
    return 0;
}

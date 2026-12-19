/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define expect(x) do { if (!(x)) { perror(#x); return 1; } } while (0)

/* Only the test writes to ttyS1; printk can split a marker on ttyS0. */
static int writer_fenced(const char *marker)
{
    int fd = open("/dev/ttyS1", O_WRONLY | O_NOCTTY | O_CLOEXEC);
    expect(fd >= 0);
    ssize_t n = write(fd, marker, strlen(marker));
    int rc = close(fd);
    expect(n == (ssize_t)strlen(marker) && rc == 0);
    return 0;
}

static int payload(int fd)
{
    const char expected[] = "cross parent durable bytes\n";
    char buf[64];
    ssize_t n = pread(fd, buf, sizeof(buf), 0);
    return n == sizeof(expected) - 1 && memcmp(buf, expected, n) == 0;
}

static int original_victim(int fd, struct stat *st, nlink_t links)
{
    const char expected[] = "displaced victim bytes\n";
    char buf[64];
    ssize_t n = pread(fd, buf, sizeof(buf), 0);
    return n == sizeof(expected) - 1 && memcmp(buf, expected, n) == 0 &&
        fstat(fd, st) == 0 && (st->st_mode & 0777) == 0604 && st->st_nlink == links;
}

static int advanced(struct timespec a, struct timespec b)
{
    return a.tv_sec > b.tv_sec || (a.tv_sec == b.tv_sec && a.tv_nsec > b.tv_nsec);
}

static int check_link(int da, int db, int held, struct stat initial,
                      struct stat pa, struct stat pb, int live, int fault, int after)
{
    struct stat alias, a, b, current;
    if (live || fault) {
        expect(linkat(da, "source", db, "sentinel", 0) == -1 && errno == EEXIST);
        int rc = linkat(da, "source", db, "destination", 0), err = rc < 0 ? errno : 0;
        fprintf(stderr, "M3:native-linkat rc=%d errno=%d\n", rc, err);
        if (fault) {
            expect(rc == -1 && (err == EIO || err == EUCLEAN));
            expect(fsync(db) == -1 && errno == EIO);
            return 0;
        }
        expect(rc == 0 && fsync(db) == 0 && fsync(held) == 0);
        expect(fstat(da, &a) == 0 && fstat(db, &b) == 0);
        expect(pb.st_size + 1 == b.st_size && pb.st_nlink == b.st_nlink);
        expect((pa.st_ino == pb.st_ino || pa.st_size == a.st_size) && pa.st_nlink == a.st_nlink);
        expect(advanced(b.st_mtim, pb.st_mtim) && advanced(b.st_ctim, pb.st_ctim));
        expect(fstat(held, &current) == 0 && advanced(current.st_ctim, initial.st_ctim));
        after = 1;
    }
    expect(fstat(held, &current) == 0 && current.st_ino == initial.st_ino && payload(held));
    expect(current.st_nlink == (after ? 2 : 1));
    expect(fstatat(da, "source", &a, 0) == 0 && a.st_ino == current.st_ino && a.st_nlink == current.st_nlink);
    if (after) {
        int fd = openat(db, "destination", O_RDONLY);
        expect(fd >= 0 && payload(fd) && fstat(fd, &alias) == 0);
        expect(alias.st_ino == current.st_ino && alias.st_nlink == 2 && (alias.st_mode & 0777) == 0640);
        close(fd);
    } else {
        expect(fstatat(db, "destination", &alias, 0) == -1 && errno == ENOENT);
    }
    fprintf(stderr, "M3:cross-inode=%ju\n", (uintmax_t)current.st_ino);
    return 0;
}

static int check_unlink(int da, int db, int held, struct stat initial,
                        struct stat parent, int live, int fault, int after)
{
    struct stat alias, survivor, changed;
    int removed = -1;
    if (!after) {
        removed = openat(db, "destination", O_RDONLY);
        expect(removed >= 0 && payload(removed) && fstat(removed, &alias) == 0);
        expect(alias.st_ino == initial.st_ino && alias.st_nlink == 2);
    }
    if (live || fault) {
        int rc = unlinkat(db, "destination", 0), err = rc ? errno : 0;
        fprintf(stderr, "M3:unlinkat rc=%d errno=%d\n", rc, err);
        if (fault) {
            expect(rc == -1 && (err == EIO || err == EUCLEAN));
            expect(fsync(db) == -1 && errno == EIO);
            return 0;
        }
        expect(rc == 0 && fsync(db) == 0 && fsync(removed) == 0);
        expect(fstat(db, &changed) == 0 && parent.st_size == changed.st_size + 1);
        expect(parent.st_nlink == changed.st_nlink);
        expect(advanced(changed.st_mtim, parent.st_mtim) && advanced(changed.st_ctim, parent.st_ctim));
        expect(fstat(removed, &alias) == 0 && alias.st_ino == initial.st_ino && alias.st_nlink == 1);
        expect(advanced(alias.st_ctim, initial.st_ctim) && payload(removed));
        after = 1;
    }
    expect(fstat(held, &changed) == 0 && payload(held) && changed.st_ino == initial.st_ino);
    expect(changed.st_nlink == (after ? 1 : 2) && (changed.st_mode & 0777) == 0640);
    expect(fstatat(da, "source", &survivor, 0) == 0 && survivor.st_ino == changed.st_ino);
    expect(survivor.st_nlink == changed.st_nlink);
    if (after)
        expect(fstatat(db, "destination", &alias, 0) == -1 && errno == ENOENT);
    fprintf(stderr, "M3:cross-inode=%ju\n", (uintmax_t)changed.st_ino);
    if (removed >= 0) close(removed);
    return 0;
}

static int appended(int fd)
{
    const char expected[] = "cross parent durable bytes\nafter alias unlink\n";
    char buf[64];
    ssize_t n = pread(fd, buf, sizeof(buf), 0);
    return n == sizeof(expected) - 1 && memcmp(buf, expected, n) == 0;
}

static int check_clean_last_unlink(int dir)
{
    const char name[] = "orphan";
    struct stat old, replacement;
    const char want[] = {'W', 'r', 0, 0, 0, 0, 0, 0, 'X'};
    char buf[16];
    int writer = openat(dir, name, O_CREAT | O_EXCL | O_RDWR, 0600);
    expect(writer >= 0 && write(writer, "original", 8) == 8 && fsync(writer) == 0);
    int reader = openat(dir, name, O_RDONLY);
    expect(reader >= 0 && fstat(reader, &old) == 0 && old.st_nlink == 1);
    expect(unlinkat(dir, name, 0) == 0);
    int fresh = openat(dir, name, O_CREAT | O_EXCL | O_RDWR, 0600);
    expect(fresh >= 0 && write(fresh, "new", 3) == 3 && fsync(fresh) == 0);
    expect(fstat(fresh, &replacement) == 0 && replacement.st_nlink == 1);
    expect(replacement.st_dev == old.st_dev && replacement.st_ino != old.st_ino);
    expect(pwrite(writer, "W", 1, 0) == 1 && ftruncate(writer, 2) == 0);
    expect(ftruncate(writer, 6) == 0 && pwrite(writer, "X", 1, 8) == 1);
    expect(ftruncate(writer, 64 << 20) == -1 && errno == EFBIG);
    expect(linkat(writer, "", dir, "resurrect", AT_EMPTY_PATH) == -1 && errno == ENOENT);
    expect(fdatasync(writer) == 0 && fsync(writer) == 0);
    expect(pread(reader, buf, sizeof(buf), 0) == sizeof(want) && !memcmp(buf, want, sizeof(want)));
    expect(fstat(writer, &replacement) == 0 && replacement.st_ino == old.st_ino);
    expect(replacement.st_nlink == 0 && replacement.st_size == sizeof(want));
    expect(pread(fresh, buf, sizeof(buf), 0) == 3 && !memcmp(buf, "new", 3));
    expect(close(fresh) == 0 && close(reader) == 0 && close(writer) == 0);
    expect(unlinkat(dir, name, 0) == 0 && fsync(dir) == 0);
    puts("M3:clean-last-writer-unlink-verified");
    return 0;
}

static int check_writer(int da, int db, int held, struct stat initial,
                        int pending, int after)
{
    const char addition[] = "after alias unlink\n";
    struct stat alias, current, survivor;
    if (!after) {
        int writer = openat(db, "destination", O_RDWR | O_DSYNC);
        expect(writer >= 0 && payload(writer) && fstat(writer, &alias) == 0);
        expect(alias.st_dev == initial.st_dev && alias.st_ino == initial.st_ino && alias.st_nlink == 2);
        if (pending) {
            char byte = 0;
            expect(pwrite(writer, "C", 1, 0) == 1);
            expect(system("/bin/busybox sha256sum /dev/vda > /before-unlink") == 0);
            expect(unlinkat(db, "sentinel", 0) == -1 && errno == EOPNOTSUPP);
            expect(linkat(da, "source", db, "new-alias", 0) == -1 && errno == EOPNOTSUPP);
            expect(system("/bin/busybox sha256sum -c /before-unlink") == 0);
            expect(fstatat(db, "destination", &current, 0) == 0 && current.st_ino == initial.st_ino);
            expect(current.st_nlink == 2 && pread(held, &byte, 1, 0) == 1 && byte == 'C');
            puts("M3:pending-other-edits-refused-member-unchanged");
            return 0;
        }
        expect(unlinkat(db, "destination", 0) == 0 && fsync(db) == 0);
        expect(fstat(writer, &current) == 0 && current.st_ino == initial.st_ino);
        expect(current.st_dev == initial.st_dev && current.st_nlink == 1 && payload(writer));
        expect(pwrite(writer, addition, sizeof(addition) - 1, initial.st_size) == sizeof(addition) - 1);
        expect(fsync(writer) == 0 && appended(writer));
        /* An acknowledged but unfolded range still bars the last unlink.
         * Preserve the payload the cold comparison expects. */
        expect(pwrite(writer, "c", 1, 0) == 1 && fdatasync(writer) == 0);
        expect(system("/bin/busybox sha256sum /dev/vda > /before-unlink") == 0);
        expect(unlinkat(da, "source", 0) == -1 && errno == EOPNOTSUPP);
        expect(system("/bin/busybox sha256sum -c /before-unlink") == 0);
        puts("M3:pending-last-writer-unlink-refused-member-unchanged");
        expect(fsync(writer) == 0 && close(writer) == 0);
        if (check_clean_last_unlink(da))
            return 1;
    }
    expect(fstatat(db, "destination", &alias, 0) == -1 && errno == ENOENT);
    expect(fstat(held, &current) == 0 && current.st_ino == initial.st_ino && current.st_nlink == 1);
    expect(current.st_dev == initial.st_dev && (current.st_mode & 0777) == 0640 && appended(held));
    expect(fstatat(da, "source", &survivor, 0) == 0 && survivor.st_ino == current.st_ino);
    expect(survivor.st_dev == current.st_dev && survivor.st_nlink == current.st_nlink);
    fprintf(stderr, "M3:cross-inode=%ju\n", (uintmax_t)current.st_ino);
    return 0;
}

static int checkpoint_bytes(int fd)
{
    const char expected[] = "Cross parent durable bytes\n";
    char buf[64];
    ssize_t n = pread(fd, buf, sizeof(buf), 0);
    return n == sizeof(expected) - 1 && memcmp(buf, expected, n) == 0;
}

static int check_checkpoint(const char *phase, int db, int held)
{
    struct stat source, alias;
    int live = !strcmp(phase, "crosssync"), fault = !strcmp(phase, "crosssyncfault");
    int pending = !strcmp(phase, "crosssyncpending") || !strcmp(phase, "crosssyncpendingfault");
    int remove = !strcmp(phase, "crosssyncunlink") || pending;
    int gone = !strcmp(phase, "crosssyncgone");
    int writer = -1;
    fault = fault || !strcmp(phase, "crosssyncpendingfault");
    expect(fstat(held, &source) == 0);
    if (live || fault || remove) {
        expect(payload(held));
        writer = openat(db, "destination", O_RDWR | O_DSYNC);
        expect(writer >= 0 && fstat(writer, &alias) == 0 && alias.st_dev == source.st_dev);
        expect(alias.st_ino == source.st_ino && alias.st_nlink == 2);
        expect(pwrite(writer, "C", 1, 0) == 1 && fdatasync(writer) == 0);
        expect(checkpoint_bytes(held));
        // A pending alias edit is a single publication; no preceding full sync.
        int rc = pending ? unlinkat(db, "destination", 0) : fsync(writer);
        int err = rc ? errno : 0;
        fprintf(stderr, "M3:linked-%s rc=%d errno=%d\n", pending ? "pending-unlink" : "fsync", rc, err);
        if (fault) {
            expect(rc == -1 && (err == EIO || err == EUCLEAN));
            expect(fsync(db) == -1 && errno == EIO);
            return 0;
        }
        expect(rc == 0 && fstat(writer, &alias) == 0 && checkpoint_bytes(writer));
        expect(alias.st_nlink == (pending ? 1 : 2) && alias.st_ino == source.st_ino);
        expect(alias.st_dev == source.st_dev);
        expect(advanced(alias.st_mtim, source.st_mtim) && advanced(alias.st_ctim, source.st_ctim));
        if (remove) {
            if (!pending) expect(unlinkat(db, "destination", 0) == 0);
            expect(fsync(db) == 0);
            expect(fstat(writer, &alias) == 0 && alias.st_ino == source.st_ino);
            expect(alias.st_nlink == 1 && checkpoint_bytes(writer));
            gone = 1;
        }
    }
    if (!strcmp(phase, "crosssyncreuse")) {
        expect(source.st_nlink == 1 && checkpoint_bytes(held));
        writer = openat(AT_FDCWD, "a/source", O_RDWR | O_DSYNC);
        expect(writer >= 0 && pwrite(writer, "R", 1, 1) == 1 && fdatasync(writer) == 0);
    }
    if (!strcmp(phase, "crosssyncreuse") || !strcmp(phase, "crosssyncread")) {
        const char expected[] = "CRoss parent durable bytes\n";
        char bytes[64];
        expect(pread(held, bytes, sizeof(bytes), 0) == sizeof(expected) - 1);
        expect(memcmp(bytes, expected, sizeof(expected) - 1) == 0);
        expect(fstat(held, &source) == 0 && source.st_nlink == 1);
        expect(fstatat(db, "destination", &alias, 0) == -1 && errno == ENOENT);
        fprintf(stderr, "M3:linked-reused ino=%ju\n", (uintmax_t)source.st_ino);
        if (writer >= 0) expect(close(writer) == 0);
        return 0;
    }
    expect(fstat(held, &source) == 0 && checkpoint_bytes(held));
    expect(source.st_nlink == (gone ? 1 : 2) && (source.st_mode & 0777) == 0640);
    if (gone) {
        expect(fstatat(db, "destination", &alias, 0) == -1 && errno == ENOENT);
    } else {
        int fd = openat(db, "destination", O_RDONLY);
        expect(fd >= 0 && checkpoint_bytes(fd) && fstat(fd, &alias) == 0);
        expect(alias.st_dev == source.st_dev && alias.st_ino == source.st_ino && alias.st_nlink == 2);
        expect(!advanced(alias.st_mtim, source.st_mtim) && !advanced(source.st_mtim, alias.st_mtim));
        expect(!advanced(alias.st_ctim, source.st_ctim) && !advanced(source.st_ctim, alias.st_ctim));
        expect(close(fd) == 0);
    }
    fprintf(stderr, "M3:linked-checkpoint ino=%ju nlink=%ju times=%jd.%09ld:%jd.%09ld\n",
            (uintmax_t)source.st_ino, (uintmax_t)source.st_nlink,
            (intmax_t)source.st_mtim.tv_sec, source.st_mtim.tv_nsec,
            (intmax_t)source.st_ctim.tv_sec, source.st_ctim.tv_nsec);
    if (writer >= 0) expect(close(writer) == 0);
    return 0;
}

static int source_binding(int dir, const char *name, ino_t ino)
{
    struct stat st;
    int fd = openat(dir, name, O_RDONLY | O_NOFOLLOW);
    expect(fd >= 0 && payload(fd) && fstat(fd, &st) == 0);
    expect(st.st_ino == ino && st.st_nlink == 3 && (st.st_mode & 0777) == 0640);
    expect(close(fd) == 0);
    return 0;
}

static int check_source_move(int da, int db, int dest, int live, int fault, int after)
{
    struct stat st, a, b;
    int fd = openat(after ? dest : da, after ? "destination" : "source",
                    live || fault ? O_RDWR | O_DSYNC : O_RDONLY);
    expect(fd >= 0 && fstat(fd, &st) == 0 && st.st_nlink == 3 && payload(fd));
    ino_t ino = st.st_ino;
    expect(source_binding(da, "alias-a", ino) == 0 && source_binding(db, "alias-b", ino) == 0);
    if (live || fault) {
        expect(renameat2(da, "source", da, "alias-a", RENAME_NOREPLACE) == -1 && errno == EEXIST);
        expect(renameat(da, "source", da, "alias-a") == 0);
        expect(source_binding(da, "source", ino) == 0 && source_binding(da, "alias-a", ino) == 0);
        expect(fstat(da, &a) == 0 && fstat(db, &b) == 0);
        int rc = renameat(da, "source", dest, "destination"), err = rc < 0 ? errno : 0;
        fprintf(stderr, "M3:cross-rename rc=%d errno=%d\n", rc, err);
        if (fault) {
            expect(rc == -1 && (err == EIO || err == EUCLEAN));
            expect(fsync(da) == -1 && errno == EIO);
            expect(fsync(db) == -1 && errno == EIO);
            expect(pwrite(fd, "!", 1, 0) == -1 && errno == EIO);
            expect(fsync(fd) == -1 && errno == EIO);
            return writer_fenced("M3:cross-source-writer-fenced\n");
        }
        expect(rc == 0 && fsync(da) == 0 && fsync(db) == 0 && fsync(fd) == 0);
        expect(fstat(da, &st) == 0 && a.st_size == st.st_size + (da != dest));
        expect(fstat(db, &st) == 0 && b.st_size + (da != dest) == st.st_size);
        after = 1;
    }
    expect(fstat(fd, &st) == 0 && st.st_nlink == 3 && st.st_ino == ino && payload(fd));
    expect(source_binding(da, "alias-a", ino) == 0 && source_binding(db, "alias-b", ino) == 0);
    expect(source_binding(after ? dest : da, after ? "destination" : "source", ino) == 0);
    expect(fstatat(after ? da : dest, after ? "source" : "destination", &st, 0) == -1 && errno == ENOENT);
    fprintf(stderr, "M3:cross-inode=%ju\n", (uintmax_t)ino);
    expect(close(fd) == 0);
    return 0;
}

int main(int argc, char **argv)
{
    struct stat pa, pb, a, b, file, moved, tmp, old_victim;
    if ((argc != 4 && argc != 5) || chdir(argv[2])) return 2;
    int replace = !strcmp(argv[3], "1"), victim = -1;
    int retained = argc == 5 && (!strcmp(argv[4], "replacealiasone") || !strcmp(argv[4], "replacealiastwo"));
    int source_move = argc == 5 && (!strcmp(argv[4], "movealiasone") || !strcmp(argv[4], "movealiastwo"));
    int link = argc == 5 && !retained && !source_move;
    int unlink = link && (!strcmp(argv[4], "unlinksame") || !strcmp(argv[4], "unlinkcross"));
    int same = link && (!strcmp(argv[4], "same") || !strcmp(argv[4], "unlinksame"));
    const char *phase = argv[1];
    int live = !strcmp(phase, "crosslive"), fault = !strcmp(phase, "crossfault");
    int after = !strcmp(phase, "crossnew");
    int da = open("a", O_DIRECTORY | O_RDONLY), db = open("b", O_DIRECTORY | O_RDONLY);
    if (source_move) {
        expect(!replace && da >= 0 && db >= 0 && fstat(da, &pa) == 0 && fstat(db, &pb) == 0);
        expect(pa.st_ino != pb.st_ino);
        expect(fstatat(da, "sentinel", &tmp, 0) == 0 && (tmp.st_mode & 0777) == 0601);
        expect(fstatat(db, "sentinel", &tmp, 0) == 0 && (tmp.st_mode & 0777) == 0602);
        return check_source_move(da, db, !strcmp(argv[4], "movealiasone") ? da : db, live, fault, after);
    }
    int target_dir = retained && !strcmp(argv[4], "replacealiasone") ? da : db;
    int held = after && !link ? openat(target_dir, "destination", O_RDONLY) : openat(da, "source", O_RDONLY);
    if (!strncmp(phase, "crosssync", 9)) {
        expect(unlink && da >= 0 && db >= 0 && held >= 0);
        return check_checkpoint(phase, same ? da : db, held);
    }
    int writer_new = !strcmp(phase, "crosswritenew");
    expect(da >= 0 && db >= 0 && held >= 0 && (writer_new ? appended(held) : payload(held)));
    expect(fstat(held, &file) == 0 && (file.st_mode & 0777) == 0640);
    expect(file.st_nlink == (unlink ? ((after || writer_new) ? 1 : 2) : (link && after ? 2 : 1)));
    expect(fstat(da, &pa) == 0 && fstat(db, &pb) == 0 && pa.st_ino != pb.st_ino);
    expect(fstatat(da, "sentinel", &tmp, 0) == 0 && (tmp.st_mode & 0777) == 0601);
    expect(fstatat(db, "sentinel", &tmp, 0) == 0 && (tmp.st_mode & 0777) == 0602);
    if (unlink && (writer_new || !strcmp(phase, "crosswrite") || !strcmp(phase, "crosspending")))
        return check_writer(da, same ? da : db, held, file, !strcmp(phase, "crosspending"), writer_new);
    if (unlink)
        return check_unlink(da, same ? da : db, held, file, same ? pa : pb, live, fault, after);
    if (link)
        return check_link(da, same ? da : db, held, file, pa, same ? pa : pb, live, fault, after);
    if (retained) {
        expect(replace);
        int alias = openat(db, "survives", O_RDONLY);
        expect(alias >= 0 && original_victim(alias, &old_victim, after ? 1 : 2));
        expect(old_victim.st_ino != file.st_ino);
        fprintf(stderr, "M3:cross-victim=%ju\n", (uintmax_t)old_victim.st_ino);
        if (live || fault) {
            victim = openat(target_dir, "destination", O_RDWR | O_DSYNC);
            expect(victim >= 0 && original_victim(victim, &tmp, 2));
            expect(tmp.st_ino == old_victim.st_ino);
            expect(renameat2(da, "source", target_dir, "destination", RENAME_NOREPLACE) == -1 && errno == EEXIST);
            int rc = renameat(da, "source", target_dir, "destination"), err = rc < 0 ? errno : 0;
            fprintf(stderr, "M3:cross-rename rc=%d errno=%d\n", rc, err);
            if (fault) {
                expect(rc == -1 && (err == EIO || err == EUCLEAN));
                expect(fsync(da) == -1 && errno == EIO);
                expect(fsync(db) == -1 && errno == EIO);
                expect(pwrite(victim, "!", 1, 0) == -1 && errno == EIO);
                expect(fsync(victim) == -1 && errno == EIO);
                expect(writer_fenced("M3:cross-victim-writer-fenced\n") == 0);
                return 0;
            }
            expect(rc == 0 && fsync(da) == 0 && fsync(db) == 0);
            expect(original_victim(victim, &tmp, 1) && tmp.st_ino == old_victim.st_ino);
            expect(advanced(tmp.st_ctim, old_victim.st_ctim) && !advanced(tmp.st_mtim, old_victim.st_mtim)
                   && !advanced(old_victim.st_mtim, tmp.st_mtim));
            expect(original_victim(alias, &tmp, 1) && tmp.st_ino == old_victim.st_ino);
            after = 1;
        } else if (!after) {
            int named = openat(target_dir, "destination", O_RDONLY);
            expect(named >= 0 && original_victim(named, &tmp, 2) && tmp.st_ino == old_victim.st_ino);
            expect(close(named) == 0);
        }
        expect(close(alias) == 0);
        if (after) {
            expect(fstatat(da, "source", &tmp, 0) == -1 && errno == ENOENT);
            int named = openat(target_dir, "destination", O_RDONLY);
            expect(named >= 0 && payload(named) && fstat(named, &tmp) == 0);
            expect(tmp.st_ino == file.st_ino && tmp.st_nlink == 1 && close(named) == 0);
        }
        fprintf(stderr, "M3:cross-inode=%ju\n", (uintmax_t)file.st_ino);
        return 0;
    }
    if (replace && !after) {
        /* The fault arm stays linked; use an admitted overwrite profile so
         * pwrite checks the fence rather than the ordinary write flags. */
        int flags = fault ? O_RDWR | O_DSYNC : live ? O_RDWR : O_RDONLY;
        victim = openat(db, "destination", flags);
        expect(victim >= 0 && original_victim(victim, &old_victim, 1));
        expect(old_victim.st_ino != file.st_ino);
        fprintf(stderr, "M3:cross-victim=%ju\n", (uintmax_t)old_victim.st_ino);
    }
    if (live || fault) {
        const char *occupied = replace ? "destination" : "sentinel";
        expect(renameat2(da, "source", db, occupied, RENAME_NOREPLACE) == -1 && errno == EEXIST);
        int rc = renameat(da, "source", db, "destination"), err = rc < 0 ? errno : 0;
        fprintf(stderr, "M3:cross-rename rc=%d errno=%d\n", rc, err);
        if (fault) {
            expect(rc == -1 && (err == EIO || err == EUCLEAN));
            expect(fsync(da) == -1 && errno == EIO);
            expect(fsync(db) == -1 && errno == EIO);
            if (replace) {
                expect(pwrite(victim, "!", 1, 0) == -1 && errno == EIO);
                expect(fsync(victim) == -1 && errno == EIO);
                expect(writer_fenced("M3:cross-victim-writer-fenced\n") == 0);
            }
            return 0;
        }
        expect(rc == 0 && payload(held));
        expect(fstat(da, &a) == 0 && fstat(db, &b) == 0);
        expect(pa.st_size == a.st_size + 1 && pb.st_size + !replace == b.st_size);
        if (replace) {
            expect(original_victim(victim, &tmp, 0) && tmp.st_ino == old_victim.st_ino);
            const char changed[] = {'!', 'i', 0, 0, 0, 0, 'X'};
            char bytes[16];
            expect(pwrite(victim, "!", 1, 0) == 1 && ftruncate(victim, 2) == 0);
            expect(pwrite(victim, "X", 1, 6) == 1 && fdatasync(victim) == 0 && fsync(victim) == 0);
            expect(pread(victim, bytes, sizeof(bytes), 0) == sizeof(changed));
            expect(memcmp(changed, bytes, sizeof(changed)) == 0);
            expect(fstat(victim, &tmp) == 0 && tmp.st_ino == old_victim.st_ino && tmp.st_nlink == 0);
            int named = openat(db, "destination", O_RDONLY);
            expect(named >= 0 && payload(named) && close(named) == 0);
            fputs("M3:cross-victim-pin-verified\n", stderr);
        }
        expect(pa.st_nlink == a.st_nlink && pb.st_nlink == b.st_nlink);
        expect(advanced(a.st_mtim, pa.st_mtim) && advanced(b.st_mtim, pb.st_mtim));
        expect(advanced(a.st_ctim, pa.st_ctim) && advanced(b.st_ctim, pb.st_ctim));
        after = 1;
    }
    if (after || !replace)
        expect(fstatat(after ? da : db, after ? "source" : "destination", &tmp, 0) == -1 && errno == ENOENT);
    expect(fstatat(after ? db : da, after ? "destination" : "source", &moved, 0) == 0);
    expect(moved.st_ino == file.st_ino && moved.st_nlink == 1);
    fprintf(stderr, "M3:cross-inode=%ju\n", (uintmax_t)file.st_ino);
    return 0;
}

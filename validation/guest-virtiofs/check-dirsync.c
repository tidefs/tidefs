/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>
#include <sys/stat.h>
#include <sys/syscall.h>
#include <linux/fs.h>

/* A namespace edit must not acquire file-data writes, even on a rw mount. */
static int reject_write_open(int dir)
{
    errno = 0;
    int fd = openat(dir, "records", O_WRONLY);
    if (fd < 0 && errno == EROFS) return 0;
    if (fd >= 0) close(fd);
    fputs("namespace-only grant did not refuse write-open with EROFS\n", stderr);
    return 1;
}

/* Keep both descriptors open across the last unlink. */
static int unlink_and_sync(void)
{
    int dir = open("/mnt", O_RDONLY | O_DIRECTORY);
    if (dir < 0) { perror("open root"); return 1; }
    if (reject_write_open(dir)) return 1;
    int fd = openat(dir, "other", O_RDONLY);
    if (fd < 0) { perror("open other"); return 1; }
    errno = 0;
    if (renameat(dir, "other", dir, "records") != -1 || errno != EPERM) {
        perror("unlink-only rename"); return 1;
    }
    if (unlinkat(dir, "other", 0)) { perror("unlink other"); return 1; }
    errno = 0;
    if (openat(dir, "other", O_RDONLY) != -1 || errno != ENOENT) {
        fputs("unlinked name still present or wrong errno\n", stderr); return 1;
    }
    char bytes[8];
    if (read(fd, bytes, sizeof(bytes)) != 6 || memcmp(bytes, "second", 6)) {
        fputs("wrong data on detached descriptor\n", stderr); return 1;
    }
    if (fsync(dir)) { perror("sync changed root"); return 1; }
    return close(fd) || close(dir);
}

/* Keep both source and replaced inode open. PID 1 remains mounted after the
   helper reports completion, so recovery cannot depend on unmount. */
static int replace_and_sync(void)
{
    int dir = open("/mnt", O_RDONLY | O_DIRECTORY);
    if (dir < 0) { perror("open root"); return 1; }
    int src = openat(dir, "records", O_RDONLY), dst = openat(dir, "other", O_RDONLY);
    struct stat ss, ds, ns;
    if (src < 0 || dst < 0 || fstat(src, &ss) || fstat(dst, &ds) || ss.st_ino == ds.st_ino) return 1;
    if (reject_write_open(dir)) return 1;
    errno = 0;
    if (linkat(dir, "records", dir, "alias", 0) != -1 || errno != EPERM) {
        perror("rename-only link"); return 1;
    }
    /* This grant must not silently acquire UNLINK. */
    errno = 0;
    if (unlinkat(dir, "other", 0) != -1 || errno != EPERM) { perror("rename-only unlink"); return 1; }
    errno = 0;
    if (syscall(SYS_renameat2, dir, "records", dir, "other", RENAME_NOREPLACE) != -1 || errno != EEXIST) {
        perror("RENAME_NOREPLACE"); return 1;
    }
    if (renameat(dir, "records", dir, "other")) { perror("replace"); return 1; }
    errno = 0;
    if (fstatat(dir, "records", &ns, 0) != -1 || errno != ENOENT) return 1;
    int installed = openat(dir, "other", O_RDONLY);
    char a[64], b[64], old[8];
    if (installed < 0 || fstat(installed, &ns) || ns.st_ino != ss.st_ino ||
        read(installed, a, sizeof(a)) != sizeof(a) || read(src, b, sizeof(b)) != sizeof(b) ||
        memcmp(a, b, sizeof(a)) || memcmp(a, "0000\0", 5) ||
        read(dst, old, sizeof(old)) != 6 || memcmp(old, "second", 6)) return 1;
    if (fsync(dir)) { perror("fsync after replace"); return 1; }
    return close(installed) || close(dst) || close(src) || close(dir);
}

/* Stop with the writable descriptor still open. No RELEASE or unmount may
   make a missing file barrier look successful. */
static int overwrite_and_wait(void)
{
    int fd = open("/mnt/records", O_RDWR);
    if (fd < 0) { perror("open records O_RDWR"); return 1; }
    errno = 0;
    if (ftruncate(fd, 17) != -1 || errno != EPERM) { perror("write-only grant ftruncate"); return 1; }
    errno = 0;
    if (rename("/mnt/records", "/mnt/other") != -1 || errno != EPERM) {
        perror("write-only grant: rename"); return 1;
    }
    errno = 0;
    if (unlink("/mnt/other") != -1 || errno != EPERM) {
        perror("write-only grant: unlink"); return 1;
    }
    unsigned char patch[97], actual[97];
    for (unsigned i = 0; i < sizeof(patch); i++) patch[i] = (unsigned char)(i * 43);
    if (pwrite(fd, patch, sizeof(patch), 193) != sizeof(patch)) { perror("pwrite records"); return 1; }
    if (fsync(fd)) { perror("fsync records"); return 1; }
    if (pread(fd, actual, sizeof(actual), 193) != sizeof(actual) || memcmp(actual, patch, sizeof(patch))) {
        fputs("wrong data on read/write descriptor\n", stderr); return 1;
    }
    puts("TIDEFS-MOUNT:write-synced"); fflush(stdout);
    for (;;) pause();
}

/* No close or unmount between fsync and the supervisor's worker cut. */
static int resize_and_wait(void)
{
    int fd = open("/mnt/records", O_RDWR);
    if (fd < 0) { perror("open records for resize"); return 1; }
    unsigned char original[4032], grown[1027];
    if (pread(fd, original, sizeof(original), 0) != sizeof(original)) return 1;
    if (lseek(fd, 311, SEEK_SET) != 311) return 1;
    errno = 0;
    if (pwrite(fd, "X", 1, 0) != -1 || errno != EROFS) { perror("resize-only pwrite"); return 1; }
    errno = 0;
    if (truncate("/mnt/records", 5) != -1 || errno != EOPNOTSUPP) { perror("path resize"); return 1; }
    if (ftruncate(fd, 157)) { perror("shrink records"); return 1; }
    struct stat st;
    if (fstat(fd, &st) || st.st_size != 157 || lseek(fd,0,SEEK_CUR) != 311 || pread(fd,grown,1,157) != 0) return 1;
    if (ftruncate(fd, sizeof(grown))) { perror("regrow records"); return 1; }
    if (fsync(fd) || fstat(fd,&st) || st.st_size != sizeof(grown) || lseek(fd,0,SEEK_CUR) != 311) return 1;
    if (pread(fd,grown,sizeof(grown),0) != sizeof(grown) || memcmp(original,grown,157)) return 1;
    for (size_t i=157;i<sizeof(grown);i++) if (grown[i] != 0) return 1;
    puts("TIDEFS-MOUNT:resize-synced"); fflush(stdout);
    for (;;) pause();
}

/* Keep the pre-link source descriptor open until the worker is killed. */
static int link_and_wait(void)
{
    int dir = open("/mnt", O_RDONLY | O_DIRECTORY);
    if (dir < 0) { perror("open link parent"); return 1; }
    int src = openat(dir, "records", O_RDONLY);
    struct stat before, after, alias;
    if (src < 0 || fstat(src, &before) || before.st_nlink != 1) return 1;
    if (reject_write_open(dir)) return 1;
    errno = 0;
    if (renameat(dir, "records", dir, "other") != -1 || errno != EPERM) {
        perror("link-only rename"); return 1;
    }
    if (linkat(dir, "records", dir, "alias", 0)) { perror("link records as alias"); return 1; }
    errno = 0;
    if (linkat(dir, "records", dir, "other", 0) != -1 || errno != EEXIST) return 1;
    errno = 0;
    if (unlinkat(dir, "alias", 0) != -1 || errno != EPERM) return 1;
    int dst = openat(dir, "alias", O_RDONLY);
    if (dst < 0 || fstat(dst, &alias) || fstat(src, &after)) return 1;
    if (after.st_ino != before.st_ino || alias.st_ino != after.st_ino ||
        after.st_nlink != 2 || alias.st_nlink != 2 || alias.st_size != 4032) return 1;
    unsigned char a[4032], b[4032];
    if (read(src,a,sizeof(a)) != sizeof(a) || read(dst,b,sizeof(b)) != sizeof(b) || memcmp(a,b,sizeof(a))) return 1;
    if (fsync(dir)) { perror("fsync link parent"); return 1; }
    puts("TIDEFS-MOUNT:link-synced"); fflush(stdout);
    for (;;) pause();
}

/* Use existing, distinct files: create and open-time truncation are not part
   of this grant. Stop at a different acknowledged boundary in each run. */
static int save_and_wait(int before_rename)
{
    int dir = open("/mnt", O_RDONLY | O_DIRECTORY);
    if (dir < 0) { perror("open save directory"); return 1; }
    int stage = openat(dir, "records", O_RDWR);
    int old = openat(dir, "other", O_RDONLY);
    struct stat ss, os, ns;
    if (stage < 0 || old < 0 || fstat(stage,&ss) || fstat(old,&os) || ss.st_ino==os.st_ino) return 1;
    unsigned char next[1301], actual[1302];
    for (size_t i=0; i<sizeof(next); ++i) next[i]=(unsigned char)(i*19+5);
    if (ftruncate(stage,0) || pwrite(stage,next,701,0)!=701 ||
        pwrite(stage,next+701,600,701)!=600 || fsync(stage)) { perror("stage and sync"); return 1; }
    if (pread(stage,actual,sizeof(actual),0)!=sizeof(next) || memcmp(actual,next,sizeof(next))) return 1;
    errno=0;
    if (linkat(dir,"records",dir,"alias",0)!=-1 || errno!=EPERM) { perror("ungranted link");return 1; }
    errno=0;
    if (unlinkat(dir,"other",0)!=-1 || errno!=EPERM) { perror("ungranted unlink");return 1; }
    if (fstatat(dir,"other",&ns,0) || ns.st_ino!=os.st_ino || pread(old,actual,sizeof(actual),0)!=6 || memcmp(actual,"second",6)) return 1;
    errno=0;
    if (openat(dir,"fresh",O_CREAT|O_EXCL|O_RDWR,0600)!=-1 || errno!=EPERM) { perror("save grant: create"); return 1; }
    if (before_rename) { puts("TIDEFS-MOUNT:stage-synced"); fflush(stdout); for (;;) pause(); }
    if (renameat(dir,"records",dir,"other") || fsync(dir)) { perror("install and sync");return 1; }
    int installed=openat(dir,"other",O_RDONLY);
    if (installed<0 || fstat(installed,&ns) || ns.st_ino!=ss.st_ino || ns.st_nlink!=1 ||
        pread(installed,actual,sizeof(actual),0)!=sizeof(next) || memcmp(actual,next,sizeof(next))) return 1;
    if (fstat(old,&ns) || ns.st_ino!=os.st_ino || ns.st_nlink!=0 || pread(old,actual,sizeof(actual),0)!=6 || memcmp(actual,"second",6)) return 1;
    puts("TIDEFS-MOUNT:install-synced"); fflush(stdout); for (;;) pause();
}

static int create_and_sync(int handoff)
{
    int dir = open("/mnt", O_RDONLY | O_DIRECTORY);
    if (dir < 0) { perror("open create parent"); return 1; }
    int fd = openat(dir,"fresh", O_CREAT | O_EXCL | O_RDWR, 0600);
    if (fd < 0) { perror("exclusive create fresh"); return 1; }
    struct stat created, named;
    if (fstat(fd,&created) || created.st_size != 0 || created.st_nlink != 1 ||
        (created.st_mode & 07777) != 0600) return 1;
    errno=0;
    if (renameat(dir,"fresh",dir,"other")!=-1 || errno!=EPERM) { perror("create,write grant: rename"); return 1; }
    errno=0;
    if (ftruncate(fd,1)!=-1 || errno!=EPERM) { perror("create,write grant: resize"); return 1; }
    unsigned char data[811], readback[812];
    for (size_t i=0;i<sizeof(data);i++) data[i]=(unsigned char)(i*13+1);
    if (pwrite(fd,data,sizeof(data),0)!=sizeof(data)) { perror("write through CREATE handle"); return 1; }
    errno=0;
    if (openat(dir,"fresh",O_CREAT|O_EXCL|O_RDWR,0600)!=-1 || errno!=EEXIST) { perror("duplicate create"); return 1; }
    int second=openat(dir,"fresh",O_RDONLY);
    if (second<0 || fstat(second,&named) || named.st_ino!=created.st_ino ||
        pread(second,readback,sizeof(readback),0)!=sizeof(data) || memcmp(data,readback,sizeof(data))) return 1;
    if (fsync(fd) || fsync(dir)) { perror("sync created file and name"); return 1; }
    if (handoff) {
        printf("TIDEFS-HANDOFF-INODE:%" PRIuMAX "\n", (uintmax_t)created.st_ino);
        return close(second) || close(fd) || close(dir);
    }
    puts("TIDEFS-MOUNT:create-synced"); fflush(stdout); for (;;) pause();
}

int main(int argc, char **argv)
{
    if (argc != 2) return 2;
    if (!strcmp(argv[1], "--create-and-wait")) return create_and_sync(0);
    if (!strcmp(argv[1], "--create-for-handoff")) return create_and_sync(1);
    if (!strcmp(argv[1], "--stage-and-wait")) return save_and_wait(1);
    if (!strcmp(argv[1], "--install-and-wait")) return save_and_wait(0);
    if (!strcmp(argv[1], "--link-and-wait")) return link_and_wait();
    if (!strcmp(argv[1], "--resize-and-wait")) return resize_and_wait();
    if (!strcmp(argv[1], "--overwrite-and-wait")) return overwrite_and_wait();
    if (!strcmp(argv[1], "--replace-and-sync")) return replace_and_sync();
    if (!strcmp(argv[1], "--unlink-and-sync")) return unlink_and_sync();
    int fd = open(argv[1], O_RDONLY | O_DIRECTORY);
    if (fd < 0) { perror("open directory"); return 1; }
    if (fsync(fd) || fdatasync(fd)) { perror("sync directory"); return 1; }
    /* Open the stream after syncing: libc has not buffered any names. */
    DIR *dir = fdopendir(fd);
    if (!dir) { perror("fdopendir"); return 1; }
    const char *names[] = {".", "..", "other", "records"};
    long cookies[4];
    for (unsigned i = 0; i < 4; ++i) {
        struct dirent *entry = readdir(dir);
        if (!entry || strcmp(entry->d_name, names[i])) return 1;
        cookies[i] = telldir(dir);
        if (cookies[i] < 0) return 1;
    }
    errno = 0;
    if (readdir(dir) || errno) return 1;
    /* The canonical root uses row indices. A cookie beyond this stream's
       end must not masquerade as EOF, even after libc discarded its buffer. */
    seekdir(dir, cookies[3] + 1);
    errno = 0;
    if (readdir(dir) || errno != EINVAL) return 1;
    seekdir(dir, cookies[1]);
    for (unsigned i = 2; i < 4; ++i) {
        struct dirent *entry = readdir(dir);
        if (!entry || strcmp(entry->d_name, names[i])) return 1;
    }
    errno = 0;
    if (readdir(dir) || errno) return 1;
    return closedir(dir) != 0;
}

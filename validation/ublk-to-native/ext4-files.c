/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _POSIX_C_SOURCE 200809L
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define BLOCK 4096

static void require(int ok, const char *what)
{
    if (!ok) {
        fprintf(stderr, "ext4-files: %s: %s\n", what, errno ? strerror(errno) : "unexpected result");
        exit(1);
    }
}

static void fill(unsigned char block[BLOCK], unsigned seed, size_t index)
{
    for (size_t i = 0; i < BLOCK; ++i)
        block[i] = (unsigned char)((i % 251 + index * 19) ^ seed);
}

static void check_file(int fd, unsigned seed, size_t blocks, mode_t mode)
{
    struct stat s;
    unsigned char actual[BLOCK], expected[BLOCK];
    require(fd >= 0, "open expected file");
    require(fstat(fd, &s) == 0, "stat expected file");
    require(S_ISREG(s.st_mode) && (s.st_mode & 0777) == mode &&
            s.st_uid == 0 && s.st_gid == 0 && s.st_nlink == 1 &&
            (uint64_t)s.st_size == blocks * BLOCK, "metadata mismatch");
    for (size_t b = 0; b < blocks; ++b) {
        fill(expected, seed, b);
        require(pread(fd, actual, BLOCK, b * BLOCK) == BLOCK, "read expected file");
        require(!memcmp(actual, expected, BLOCK), "data mismatch");
    }
}

static void check_name(int dir, const char *name, unsigned seed, size_t blocks, mode_t mode)
{
    int fd = openat(dir, name, O_RDONLY | O_NOFOLLOW);
    check_file(fd, seed, blocks, mode);
    require(close(fd) == 0, "close verified file");
}

static void check_entries(int dir)
{
    // dup would share the previous getdents offset with the caller.
    int scan = openat(dir, ".", O_RDONLY | O_DIRECTORY | O_NOFOLLOW);
    require(scan >= 0, "open independent scan of fixture directory");
    DIR *d = fdopendir(scan);
    struct dirent *entry;
    unsigned count = 0;
    require(d != NULL, "enumerate fixture directory");
    errno = 0;
    while ((entry = readdir(d)) != NULL) {
        const char *p = entry->d_name;
        if (!strcmp(p, ".") || !strcmp(p, "..")) continue;
        require(!strcmp(p, "target") || !strcmp(p, "guard"), "unexpected directory entry");
        ++count;
    }
    require(errno == 0 && count == 2, "directory entry count");
    require(closedir(d) == 0, "close directory stream");
}

static void write_file(int dir, const char *name, unsigned seed, size_t blocks, mode_t mode)
{
    unsigned char bytes[BLOCK];
    int fd = openat(dir, name, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW, mode);
    require(fd >= 0, "create file");
    for (size_t b = 0; b < blocks; ++b) {
        fill(bytes, seed, b);
        require(write(fd, bytes, BLOCK) == BLOCK, "write file data");
    }
    int rc = fsync(fd);
    if (rc < 0 && errno == EOPNOTSUPP) {
        fputs("ext4-files: fsync file returned EOPNOTSUPP\n", stderr);
        exit(42);
    }
    require(rc == 0, "fsync file");
    require(close(fd) == 0, "close written file");
}

#define REUSE_WRITES 4096u

static void reuse_block(unsigned char bytes[BLOCK], uint32_t sequence)
{
    fill(bytes, sequence, 0);
    memcpy(bytes, &sequence, sizeof(sequence));
}

static void check_reuse(int dir, int write)
{
    unsigned char actual[BLOCK], expected[BLOCK];
    int fd = openat(dir, "target", (write ? O_RDWR : O_RDONLY) | O_NOFOLLOW);
    require(fd >= 0, "open fixed overwrite target");
    check_name(dir, "guard", 0x31, 2, 0640);
    if (write) {
        check_file(fd, 0x57, 1, 0600);
        for (uint32_t i = 1; i <= REUSE_WRITES; ++i) {
            reuse_block(expected, i);
            if (pwrite(fd, expected, BLOCK, 0) != BLOCK || fsync(fd) != 0) {
                fprintf(stderr, "ext4-files: overwrite %u did not sync: %s\n", i, strerror(errno));
                exit(1);
            }
        }
        require(fsync(dir) == 0, "sync overwrite directory");
    }
    struct stat s;
    reuse_block(expected, REUSE_WRITES);
    require(fstat(fd, &s) == 0 && S_ISREG(s.st_mode) && (s.st_mode & 0777) == 0600 &&
            s.st_uid == 0 && s.st_gid == 0 && s.st_nlink == 1 && s.st_size == BLOCK,
            "overwrite target metadata");
    require(pread(fd, actual, BLOCK, 0) == BLOCK && !memcmp(actual, expected, BLOCK),
            "final durable overwrite");
    require(close(fd) == 0, "close overwrite target");
    printf("M3B:ext4-reuse-%s-exact writes=%u\n", write ? "live" : "cold", REUSE_WRITES);
}

int main(int argc, char **argv)
{
    if (argc != 3) return 2;
    umask(0);
    int root = open(argv[2], O_RDONLY | O_DIRECTORY | O_NOFOLLOW);
    require(root >= 0, "open mounted ext4");
    int seed = !strcmp(argv[1], "seed");
    int change = !strcmp(argv[1], "replace");
    int original = seed || !strcmp(argv[1], "verify-seed");
    int reuse = !strcmp(argv[1], "reuse");
    int verify_reuse = !strcmp(argv[1], "verify-reuse");
    if (!original && !change && !reuse && !verify_reuse && strcmp(argv[1], "verify")) return 2;
    if (seed) require(mkdirat(root, "check", 0750) == 0, "mkdir fixture");
    int dir = openat(root, "check", O_RDONLY | O_DIRECTORY | O_NOFOLLOW);
    require(dir >= 0, "open fixture directory");
    if (seed) {
        write_file(dir, "guard", 0x31, 2, 0640);
        write_file(dir, "target", 0x57, 1, 0600);
        require(fsync(dir) == 0 && fsync(root) == 0, "sync seeded directory and parent");
    } else if (change) {
        int old = openat(dir, "target", O_RDONLY | O_NOFOLLOW);
        check_file(old, 0x57, 1, 0600);
        check_name(dir, "guard", 0x31, 2, 0640);
        check_entries(dir);
        write_file(dir, "next", 0xb9, 8, 0644);
        require(renameat(dir, "next", dir, "target") == 0, "replace target");
        require(fsync(dir) == 0, "sync renamed directory entry");
        struct stat s;
        unsigned char actual[BLOCK], expected[BLOCK];
        fill(expected, 0x57, 0);
        require(fstat(old, &s) == 0 && s.st_size == BLOCK && s.st_nlink == 0 &&
                pread(old, actual, BLOCK, 0) == BLOCK && !memcmp(actual, expected, BLOCK),
                "open predecessor lost identity across rename");
        require(close(old) == 0, "close displaced inode");
    }
    check_entries(dir);
    check_name(dir, "guard", 0x31, 2, 0640);
    if (reuse || verify_reuse)
        check_reuse(dir, reuse);
    else
        check_name(dir, "target", original ? 0x57 : 0xb9, original ? 1 : 8, original ? 0600 : 0644);
    require(close(dir) == 0 && close(root) == 0, "close verification directories");
    printf("M3B:ext4-%s-files-exact\n", argv[1]);
    return 0;
}

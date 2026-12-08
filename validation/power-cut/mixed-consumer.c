/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/fs.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <unistd.h>

enum { PAGE = 4096, FILE_PAGES = 80, VOLUME_PAGES = 2048 };
static unsigned char got[PAGE] __attribute__((aligned(PAGE)));
static unsigned char expected[PAGE] __attribute__((aligned(PAGE)));
static void fail(const char *s) { perror(s); exit(1); }
static void fill(unsigned key) {
    uint32_t x = key;
    for (size_t i = 0; i < PAGE; ++i) {
        x ^= x << 13; x ^= x >> 17; x ^= x << 5; expected[i] = x;
    }
}
static void put(int fd, int page, unsigned key) {
    fill(key); if (pwrite(fd, expected, PAGE, (off_t)page * PAGE) != PAGE) fail("pwrite");
}
static void barrier(int fd) { if (fsync(fd) < 0) fail("fsync"); }
static void verify(int fd, int volume, int later) {
    int pages = volume ? VOLUME_PAGES : FILE_PAGES;
    for (int p = 0; p < pages; ++p) {
        unsigned key = 0;
        if (volume && p == 3) key = 31;
        if (volume && p == 257) key = 32;
        if (!volume && p == 0) key = 11;
        if (!volume && p == FILE_PAGES-1) key = 12;
        if (p == 47 && later == 1) key = volume ? 34 : 14;
        if (p == 47 && later == 2) key = volume ? 83 : 81;
        fill(key);
        if (pread(fd, got, PAGE, (off_t)p * PAGE) != PAGE) fail("pread");
        if (memcmp(expected, got, PAGE)) {
            fprintf(stderr, "%s byte mismatch at page %d, stage %d\n", volume?"volume":"file", p, later); exit(1);
        }
    }
}
int main(int argc, char **argv) {
    if (argc != 3) return 2;
    if (!strcmp(argv[1], "old-disk")) {
        int flags = fcntl(9, F_GETFL);
        if (flags < 0 || fcntl(9, F_SETFL, flags | O_DIRECT)) fail("bypass old disk page cache");
        errno = 0;
        ssize_t n = pread(9, got, PAGE, 3 * PAGE);
        const int error = errno;
        if (n == -1 && error == EIO) return 0;
        // If Linux removed the gendisk before the read, its retained fd
        // can report EOF. Require that the old fd now has zero capacity.
        uint64_t size = UINT64_MAX;
        if (n == 0 && !ioctl(9, BLKGETSIZE64, &size) && size == 0) return 0;
        fprintf(stderr, "old disk read: result=%zd errno=%d capacity=%llu\n",
                n, error, (unsigned long long)size);
        return 1;
    }
    const int busy = !strcmp(argv[1], "busy-seed");
    const int seed = busy || !strcmp(argv[1], "seed"), advance = !strcmp(argv[1], "advance");
    const int interrupt = !strcmp(argv[1], "interrupt");
    const int verify_seed = !strcmp(argv[1], "verify-seed");
    const int selected = !strcmp(argv[1], "selected");
    if (!seed && !advance && !interrupt && !verify_seed && !selected && !verify_seed && strcmp(argv[1], "final")) return 2;
    const int volume_first = !strcmp(argv[2], "volume-first");
    if (!volume_first && strcmp(argv[2], "file-first")) return 2;
    const int mode = (seed || advance || interrupt || selected ? O_RDWR : O_RDONLY) | O_DIRECT | O_NOFOLLOW;
    int f = open("/mnt/data", mode | (seed ? O_CREAT|O_EXCL : 0), 0600);
    if (f < 0) fail("open mounted file");
    const char *disk = getenv("M2_MIXED_DISK");
    int v = open(disk ? disk : "/dev/ublkb0", mode); if (v < 0) fail("open named volume");
    uint64_t len = 0; struct stat st;
    if (ioctl(v, BLKGETSIZE64, &len) || len != (uint64_t)VOLUME_PAGES*PAGE) fail("volume geometry");
    if (seed) {
        put(f, 0, 11); put(f, FILE_PAGES-1, 12); put(v, 3, 31); put(v, 257, 32);
        barrier(volume_first ? v : f); barrier(volume_first ? f : v);
        int dir = open("/mnt", O_RDONLY|O_DIRECTORY); if (dir < 0) fail("open mounted directory");
        barrier(dir); if (close(dir)) fail("close directory");
        if (busy) goto close_consumers;
        puts("M2:mixed-file-volume-acked"); fflush(stdout);
        for (;;) pause(); /* no close, export, or unmount before the cut */
    }
    if (fstat(f, &st) || st.st_size != FILE_PAGES*PAGE) fail("file geometry");
    if (selected) {
        verify(f, 0, volume_first ? 0 : 2);
        verify(v, 1, volume_first ? 2 : 0);
    } else {
        verify(f,0,!advance && !interrupt && !verify_seed); verify(v,1,!advance && !interrupt && !verify_seed);
    }
    if (interrupt) {
        int fd = volume_first ? v : f;
        put(fd, 47, volume_first ? 83 : 81);
        int arm = open("/arm", O_CREAT | O_EXCL | O_WRONLY, 0600);
        if (arm < 0 || close(arm)) fail("arm checkpoint cut");
        puts("M2:mixed-sync-issued"); fflush(stdout);
        barrier(fd);
        puts("M2:mixed-unexpected-ack"); return 1;
    }
    if (advance || selected) {
        put(f,47,14); put(v,47,34); barrier(volume_first ? f : v); barrier(volume_first ? v : f);
        puts("M2:mixed-recovered-and-advanced");
    } else puts("M2:mixed-successor-exact");
close_consumers:
    if (close(v) || close(f)) fail("close consumer");
    return 0;
}

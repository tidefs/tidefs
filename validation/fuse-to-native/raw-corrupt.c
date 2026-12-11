/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <linux/fiemap.h>
#include <linux/fs.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>

static int invalidate(int fd, uint64_t logical)
{
    int error = posix_fadvise(fd, (off_t)(logical & ~4095ULL), 4096,
                              POSIX_FADV_DONTNEED);
    if (error)
        errno = error;
    return error;
}

int main(int argc, char **argv)
{
    uint64_t logical = 0, physical = 0;
    unsigned int original = 0;
    int member, device;

    if (argc != 5 || (strcmp(argv[1], "damage") && strcmp(argv[1], "restore")))
        return 2;
    member = open(argv[2], O_RDONLY | O_CLOEXEC);
    device = open(argv[3], O_RDWR | O_SYNC | O_CLOEXEC);
    if (member < 0 || device < 0) {
        perror("open raw corruption fixture");
        return 3;
    }
    if (!strcmp(argv[1], "damage")) {
        unsigned char frame[4096], byte;
        size_t needle = strlen(argv[4]);
        int found = 0;

        for (off_t offset = 4096;
             pread(member, frame, sizeof(frame), offset) == sizeof(frame);
             offset += 4096) {
            if (!memcmp(frame, "TIDEFRM\0", 8) && needle < sizeof(frame) - 65 &&
                !memcmp(frame + 64, argv[4], needle) && frame[64 + needle] == '\n') {
                logical = (uint64_t)offset + 64;
                found++;
            }
        }
        if (found != 1) {
            fprintf(stderr, "selected payload matches: %d\n", found);
            return 4;
        }
        struct fiemap *map = calloc(1, sizeof(*map) + sizeof(map->fm_extents[0]));
        if (!map)
            return 5;
        map->fm_start = logical;
        map->fm_length = 1;
        map->fm_extent_count = 1;
        if (ioctl(member, FS_IOC_FIEMAP, map) || map->fm_mapped_extents != 1) {
            perror("fiemap selected frame");
            free(map);
            return 6;
        }
        if (map->fm_extents[0].fe_flags &
            (FIEMAP_EXTENT_UNKNOWN | FIEMAP_EXTENT_DELALLOC | FIEMAP_EXTENT_UNWRITTEN)) {
            free(map);
            return 7;
        }
        physical = map->fm_extents[0].fe_physical + logical - map->fm_extents[0].fe_logical;
        free(map);
        if (pread(device, &byte, 1, physical) != 1 || byte != (unsigned char)argv[4][0])
            return 8;
        original = byte;
        byte ^= 0x80;
        printf("%" PRIu64 ",%" PRIu64 ",%u\n", logical, physical, original);
        if (fflush(stdout) || pwrite(device, &byte, 1, physical) != 1 || fsync(device))
            return 9;
    } else {
        unsigned char byte;
        if (sscanf(argv[4], "%" SCNu64 ",%" SCNu64 ",%u",
                   &logical, &physical, &original) != 3 || original > 255)
            return 10;
        if (pread(device, &byte, 1, physical) != 1 ||
            byte != (unsigned char)(original ^ 0x80))
            return 11;
        byte = original;
        if (pwrite(device, &byte, 1, physical) != 1 || fsync(device))
            return 12;
    }
    if (invalidate(member, logical)) {
        perror("invalidate member page");
        return 13;
    }
    return close(device) || close(member);
}

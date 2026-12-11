// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
// Report the sector of one complete, initialized, aligned ext4 file block.
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <linux/fiemap.h>
#include <linux/fs.h>
#include <stdio.h>
#include <stdlib.h>
#include <sys/ioctl.h>
#include <unistd.h>

int main(int argc, char **argv)
{
    const uint64_t block = 4096;
    if (argc != 3) return 2;
    errno = 0;
    char *end;
    uint64_t at = strtoull(argv[2], &end, 10);
    if (errno || end == argv[2] || *end || at % block) return 2;
    int fd = open(argv[1], O_RDONLY | O_CLOEXEC | O_NOFOLLOW);
    if (fd < 0) { perror("pack open"); return 1; }
    struct fiemap *map = calloc(1, sizeof(*map) + sizeof(struct fiemap_extent));
    if (!map) { perror("fiemap allocation"); close(fd); return 1; }
    map->fm_start = at;
    map->fm_length = block;
    map->fm_flags = FIEMAP_FLAG_SYNC;
    map->fm_extent_count = 1;
    int rc = ioctl(fd, FS_IOC_FIEMAP, map);
    if (rc < 0) perror("FIEMAP");
    close(fd);
    struct fiemap_extent *e = &map->fm_extents[0];
    if (rc == 0 && map->fm_mapped_extents == 1 && !(e->fe_flags & ~FIEMAP_EXTENT_LAST) &&
        e->fe_physical && !(e->fe_physical % block) && !(e->fe_logical % block) &&
        e->fe_logical <= at && e->fe_length >= block && at - e->fe_logical <= e->fe_length - block &&
        at - e->fe_logical <= UINT64_MAX - e->fe_physical) {
        printf("%" PRIu64 "\n", (uint64_t)(e->fe_physical + (at - e->fe_logical)) / 512);
    } else {
        fprintf(stderr, "missing or unsuitable pack extent\n");
        rc = 1;
    }
    free(map);
    return rc;
}

/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#include <inttypes.h>
#include <stdio.h>
#include <sys/statvfs.h>

int main(int argc, char **argv)
{
    if (argc != 3) return 2;
    struct statvfs s;
    uintmax_t free_frames = 0;
    for (int i = 1; i < argc; ++i) {
        if (statvfs(argv[i], &s)) { perror("statvfs"); return 1; }
        /* Fixture: 1 MiB data area, two distinct inodes, 55 inode slots. */
        if (s.f_blocks != 256 || s.f_bfree >= s.f_blocks || !s.f_bfree || s.f_bavail != 0 ||
            s.f_bsize != 4096 || s.f_frsize != 4096 || s.f_namemax != 255 ||
            s.f_files != 56 || s.f_ffree != 53 || !(s.f_flag & ST_RDONLY)) {
            fprintf(stderr, "unexpected statvfs on %s: blocks=%ju free=%ju available=%ju files=%ju ffree=%ju\n",
                    argv[i], (uintmax_t)s.f_blocks, (uintmax_t)s.f_bfree, (uintmax_t)s.f_bavail,
                    (uintmax_t)s.f_files, (uintmax_t)s.f_ffree);
            return 1;
        }
        if (i == 2 && s.f_bfree != free_frames) return 1;
        free_frames = s.f_bfree;
    }
    printf("TIDEFS-SPACE:free=%ju\n", free_frames);
    return 0;
}

// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#include <errno.h>
#include <limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/quota.h>

int main(int argc, char **argv)
{
    int type = PRJQUOTA;
    if (argc > 1 && strcmp(argv[1], "--group") == 0) {
        type = GRPQUOTA;
        --argc;
        ++argv;
    }
    int inodes = argc > 1 && strcmp(argv[1], "--inodes") == 0;
    if (inodes) {
        --argc;
        ++argv;
    }
    if (argc != 3 && argc != 4) return 2;
    char *end;
    errno = 0;
    unsigned long id = strtoul(argv[2], &end, 10);
    if (errno || *end || !id || id > INT_MAX) return 2;
    struct dqblk q = {0};
    if (argc == 4) {
        errno = 0;
        unsigned long limit = strtoul(argv[3], &end, 10);
        if (errno || *end || end == argv[3]) return 2;
        if (inodes) {
            q.dqb_ihardlimit = limit;
            q.dqb_valid = QIF_ILIMITS;
        } else {
            q.dqb_bhardlimit = limit;
            q.dqb_valid = QIF_BLIMITS;
        }
        if (quotactl(QCMD(Q_SETQUOTA, type), argv[1], (int)id, (void *)&q)) {
            perror("Q_SETQUOTA");
            return 1;
        }
    }
    if (quotactl(QCMD(Q_GETQUOTA, type), argv[1], (int)id, (void *)&q)) {
        perror("Q_GETQUOTA");
        return 1;
    }
    printf("%llu %llu\n", (unsigned long long)(inodes ? q.dqb_ihardlimit : q.dqb_bhardlimit),
           (unsigned long long)(inodes ? q.dqb_curinodes : q.dqb_curspace));
    return 0;
}

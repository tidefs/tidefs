// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
/* Query or limit only the test guest's disposable pack project. */
#include <fcntl.h>
#include <inttypes.h>
#include <linux/capability.h>
#include <linux/fs.h>
#include <stdio.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/prctl.h>
#include <sys/quota.h>
#include <unistd.h>

int main(int argc, char **argv)
{
    const int project = 42;
    const char *device = "/dev/vdb";
    struct dqblk quota = {0};

    if (argc > 2 && !strcmp(argv[1], "serve")) {
        /* The attachment still needs root and CAP_SYS_ADMIN, not quota override. */
        if (prctl(PR_CAPBSET_DROP, CAP_SYS_RESOURCE, 0L, 0L, 0L) < 0)
            goto error;
        execv(argv[2], &argv[2]);
        goto error;
    }
    if (argc != 2)
        return 2;
    if (!strcmp(argv[1], "project")) {
        struct fsxattr attr;
        int dir = open("/backing/packs", O_RDONLY | O_DIRECTORY);
        if (dir < 0 || ioctl(dir, FS_IOC_FSGETXATTR, &attr) < 0)
            goto error;
        attr.fsx_projid = project;
        attr.fsx_xflags |= FS_XFLAG_PROJINHERIT;
        if (ioctl(dir, FS_IOC_FSSETXATTR, &attr) < 0 || fsync(dir) < 0 || close(dir) < 0)
            goto error;
        return 0;
    }
    if (quotactl(QCMD(Q_GETQUOTA, PRJQUOTA), device, project, (void *)&quota) < 0)
        goto error;
    if (!strcmp(argv[1], "limit")) {
        quota.dqb_bhardlimit = quota.dqb_curspace / 1024 + 9 * 4;
        quota.dqb_valid = QIF_BLIMITS;
        if (quotactl(QCMD(Q_SETQUOTA, PRJQUOTA), device, project, (void *)&quota) < 0)
            goto error;
        return 0;
    }
    if (strcmp(argv[1], "free") || !quota.dqb_bhardlimit ||
        quota.dqb_bhardlimit * 1024 < quota.dqb_curspace)
        return 2;
    printf("%" PRIuMAX "\n", (uintmax_t)(quota.dqb_bhardlimit * 1024 - quota.dqb_curspace) / 4096);
    return 0;
error:
    perror("pack project quota");
    return 1;
}

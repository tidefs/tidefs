/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <sys/stat.h>
#include <stdio.h>
#include <string.h>
#include <unistd.h>

static int seal_writer = -1;

int fsync(int fd)
{
    int (*sync_real)(int) = dlsym(RTLD_NEXT, "fsync");
    if (!sync_real) _exit(70);
    int rc = sync_real(fd);
    int saved = errno;
    if (rc) return rc;
    if (access("/arm-pack-seal", R_OK) && access("/arm-pack-stage", R_OK) &&
        access("/arm-pack-retirement", R_OK) && access("/release-pack-seal", R_OK) &&
        access("/hold-pack-coalesce", R_OK)) goto unarmed;
    char proc[64], actual[128], stage[32], key[65], path[192];
    snprintf(proc, sizeof proc, "/proc/self/fd/%d", fd);
    ssize_t len = readlink(proc, actual, sizeof actual - 1);
    if (len < 0) goto unarmed;
    actual[len] = '\0';
    /* Keep a writer on just this temporary inode so the real kernel verity
     * ioctl returns ETXTBSY. The guest releases it before the live retry. */
    if (!strncmp(actual, "/backing/packs/#", sizeof "/backing/packs/#" - 1) &&
        !unlink("/arm-pack-seal")) {
        struct stat st;
        if (fstat(fd, &st) || st.st_nlink != 0 || seal_writer >= 0) _exit(76);
        seal_writer = open(proc, O_WRONLY | O_CLOEXEC);
        if (seal_writer < 0) _exit(77);
    }
    if (!strcmp(actual, "/backing/packs") && !unlink("/release-pack-seal")) {
        if (seal_writer < 0 || close(seal_writer)) _exit(78);
        seal_writer = -1;
    }
    /* Fail after the staging directory sync, before the move can bind a
     * custody name. The next command runs on the same owner. */
    if (!strcmp(actual, "/backing/packs") && !unlink("/arm-pack-stage")) {
        errno = EIO;
        return -1;
    }
    // Hold only after the actual custody fsync completed.
    if (!strcmp(actual, "/backing/packs/.selected") && !unlink("/hold-pack-coalesce")) {
        int witness = creat("/pack-coalesce-held", 0600);
        if (witness < 0 || close(witness)) _exit(79);
        for (int i = 0; access("/release-pack-coalesce", R_OK); ++i) {
            if (i == 500) _exit(80);
            usleep(20000);
        }
    }
    if (access("/arm-pack-retirement", R_OK)) goto unarmed;
    FILE *arm = fopen("/arm-pack-retirement", "re");
    if (!arm) _exit(71);
    if (fscanf(arm, "%31s %64[0123456789abcdef]", stage, key) != 2 || strlen(key) != 64 || fclose(arm))
        _exit(72);
    int staging = !strcmp(stage, "staging-cut");
    if (strcmp(actual, staging ? "/backing/packs" : "/backing/packs/.selected"))
        goto unarmed;
    snprintf(path, sizeof path, "/backing/packs/%s", key);
    if (!access(path, F_OK) || errno != ENOENT) _exit(73);
    snprintf(path, sizeof path, "/backing/packs/.selected/%s", key);
    int present = !access(path, F_OK);
    if (staging != present || (!present && errno != ENOENT)) _exit(74);
    int console = open("/dev/console", O_WRONLY | O_CLOEXEC);
    if (console < 0 || dprintf(console, "PACK-RETIRE-CUT %s\n", stage) < 0 || close(console))
        _exit(75);
    for (;;) pause();
unarmed:
    errno = saved;
    return rc;
}

// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/mount.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/syscall.h>
#include <unistd.h>

static void check(int ok, const char *why)
{
	if (!ok) {
		perror(why);
		exit(1);
	}
}

static int fsconfig(int ctx, unsigned int command, const char *key,
		    const void *value, int aux)
{
	return syscall(SYS_fsconfig, ctx, command, key, value, aux);
}

static void probe(int member, const char *name, int keyfd, int ro, int expected)
{
	int ctx = syscall(SYS_fsopen, "tidefs", FSOPEN_CLOEXEC);
	int rc;

	check(ctx >= 0, "fsopen");
	if (ro)
		check(!fsconfig(ctx, FSCONFIG_SET_FLAG, "ro", NULL, 0), "ro");
	check(!fsconfig(ctx, FSCONFIG_SET_FD, "ordinary_member", NULL, member), "member");
	check(!fsconfig(ctx, FSCONFIG_SET_STRING, "ordinary_name", name, 0), "name");
	if (keyfd >= 0)
		check(!fsconfig(ctx, FSCONFIG_SET_FD, "ordinary_key", NULL, keyfd), "key descriptor");
	rc = fsconfig(ctx, FSCONFIG_CMD_CREATE, NULL, NULL, 0);
	if (rc != -1 || errno != expected) {
		fprintf(stderr, "%s: wanted errno=%d, got rc=%d errno=%d\n", name, expected, rc, errno);
		exit(1);
	}
	check(!close(ctx), "close context");
}

int main(int argc, char **argv)
{
	unsigned char good[32], bad[32];
	int member, key, wrong, ctx, writer;
	const int seals = F_SEAL_WRITE | F_SEAL_SHRINK | F_SEAL_GROW | F_SEAL_SEAL;

	check(argc == 2 || (argc == 3 && !strcmp(argv[2], "corrupt")),
	      "usage: check-root member [corrupt]");
	memset(good, 0x42, sizeof(good)); /* Public fixture, not a deployed key. */
	memcpy(bad, good, sizeof(bad));
	bad[31] ^= 1;
	member = open(argv[1], O_RDONLY | O_CLOEXEC);
	check(member >= 0, "open member");
	key = memfd_create("fixture-key", MFD_CLOEXEC | MFD_ALLOW_SEALING);
	wrong = memfd_create("fixture-wrong-key", MFD_CLOEXEC | MFD_ALLOW_SEALING);
	check(key >= 0 && wrong >= 0, "memfd_create");
	check(write(key, good, sizeof(good)) == sizeof(good), "write fixture key");
	check(write(wrong, bad, sizeof(bad)) == sizeof(bad), "write wrong fixture key");
	check(!fcntl(wrong, F_ADD_SEALS, seals), "seal wrong key");
	if (argc == 3) {
		check(!fcntl(key, F_ADD_SEALS, seals), "seal fixture key");
		probe(member, "nativeqa/home", wrong, 1, EKEYREJECTED);
		probe(member, "nativeqa/home", key, 1, EUCLEAN);
		return 0;
	}
	ctx = syscall(SYS_fsopen, "tidefs", FSOPEN_CLOEXEC);
	check(ctx >= 0, "fsopen text refusal");
	check(fsconfig(ctx, FSCONFIG_SET_STRING, "ordinary_key", "0", 0) < 0 &&
	      errno == EINVAL, "refuse text key");
	check(!close(ctx), "close context");
	probe(member, "nativeqa/home", -1, 1, EINVAL);
	probe(member, "nativeqa/home", key, 1, EINVAL);
	check(!fcntl(key, F_ADD_SEALS, seals), "seal fixture key");
	probe(member, "nativeqa/home", key, 0, EROFS);
	writer = open(argv[1], O_RDWR | O_CLOEXEC);
	check(writer >= 0, "open live writer");
	probe(member, "nativeqa/home", key, 1, EBUSY);
	check(!close(writer), "close writer");
	probe(member, "nativeqa/missing", key, 1, ENOENT);
	probe(member, "nativeqa/volume", key, 1, EOPNOTSUPP);
	probe(member, "nativeqa/home", wrong, 1, EKEYREJECTED);
	check(lseek(key, 1, SEEK_SET) == 1, "move shared key offset");
	probe(member, "nativeqa/home", key, 1, EOPNOTSUPP);
	check(lseek(key, 0, SEEK_CUR) == 1, "key offset unchanged");
	writer = open(argv[1], O_RDWR | O_EXCL | O_CLOEXEC);
	check(writer >= 0, "release exclusive custody with no namespace");
	return 0;
}

/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

#define MUST(test, phase) do { if (!(test)) { \
	fprintf(stderr, "native links failed: %s (errno %d)\n", phase, errno); \
	exit(1); } } while (0)

static ino_t held(int fd, const char *bytes, nlink_t links)
{
	char got[64];
	struct stat st;

	MUST(fd >= 0 && !fstat(fd, &st), "open inode");
	MUST(S_ISREG(st.st_mode) && st.st_nlink == links &&
	     st.st_size == (off_t)strlen(bytes), "inode shape");
	MUST(pread(fd, got, sizeof(got), 0) == st.st_size &&
	     !memcmp(got, bytes, st.st_size), "inode bytes");
	return st.st_ino;
}

static ino_t named(const char *path, const char *bytes, nlink_t links)
{
	int fd = open(path, O_RDONLY);
	ino_t ino = held(fd, bytes, links);

	MUST(!close(fd), "close observation");
	return ino;
}

static void absent(const char *path)
{
	struct stat st;

	MUST(lstat(path, &st) == -1 && errno == ENOENT, "removed binding");
}

int main(int argc, char **argv)
{
	static const char old[] = "published through FUSE\n";
	static const char changed[] = "Published through FUSE\n";
	int fd, alias, next, parent;
	ino_t prior, later;

	MUST(argc >= 3 && !chdir(argv[2]), "enter mount");
	if (argc == 4 && !strcmp(argv[1], "verify")) {
		later = named("live", "new", 2);
		MUST(later == strtoull(argv[3], NULL, 10) &&
		     named("current", "new", 2) == later, "recovered aliases and identity");
		absent("alias");
		absent("extra");
		absent("revived");
		absent("relinked");
		return 0;
	}
	MUST(argc == 3 && !strcmp(argv[1], "links"), "unknown mode");
	fd = open("live", O_RDWR);
	prior = held(fd, old, 2);
	MUST(!link("live", "extra"), "first hard link");
	alias = open("extra", O_RDWR);
	MUST(held(fd, old, 3) == prior && held(alias, old, 3) == prior, "third link shares inode");
	MUST(link("live", "alias") == -1 && errno == EEXIST, "occupied name unchanged");
	MUST(!unlink("live") && !unlink("alias"), "remove two names");
	absent("live");
	absent("alias");
	MUST(held(fd, old, 1) == prior && pwrite(alias, "P", 1, 0) == 1 &&
	     named("extra", changed, 1) == prior, "surviving alias remains writable");
	MUST(!linkat(fd, "", AT_FDCWD, "relinked", AT_EMPTY_PATH) &&
	     named("relinked", changed, 2) == prior && !unlink("relinked"),
	     "relink held inode with another remaining alias");
	MUST(!unlink("extra"), "remove last link");
	absent("extra");
	MUST(held(fd, changed, 0) == prior && held(alias, changed, 0) == prior, "last unlink preserves held bytes");
	MUST(pwrite(fd, "!", 1, 0) == 1 && held(alias, "!ublished through FUSE\n", 0) == prior,
	     "both descriptors see a detached write");
	MUST(!ftruncate(alias, 3) && held(fd, "!ub", 0) == prior, "detached truncate");
	MUST(pwrite(alias, "end", 3, 5) == 3, "extend detached file through a hole");
	struct stat detached;
	char bytes[16];
	MUST(!fstat(fd, &detached) && detached.st_nlink == 0 && detached.st_size == 8 &&
	     detached.st_ino == prior && pread(fd, bytes, sizeof(bytes), 0) == 8 &&
	     !memcmp(bytes, "!ub\0\0end", 8), "hole zeroes and no discarded suffix");
	MUST(!ftruncate(fd, 3) && !fdatasync(alias) && held(alias, "!ub", 0) == prior,
	     "detached data barrier and identical inode");
	MUST(linkat(fd, "", AT_FDCWD, "revived", AT_EMPTY_PATH) == -1 && errno == ENOENT,
	     "no revival through detached fd");
	absent("revived");
	next = open("live", O_CREAT | O_EXCL | O_RDWR | O_APPEND, 0600);
	later = held(next, "", 1);
	MUST(later != prior && write(next, "new", 3) == 3 && !link("live", "current"), "new identity at old name");
	MUST(named("current", "new", 2) == later && held(fd, "!ub", 0) == prior, "no retargeting old fd");
	parent = open(".", O_RDONLY | O_DIRECTORY);
	MUST(parent >= 0 && !fsync(parent) && !fsync(next) && !fsync(fd), "sync parent and held inodes");
	MUST(!close(parent) && !close(next) && !close(alias) && !close(fd), "close probes");
	printf("M3:linked-inode=%lu\n", (unsigned long)later);
	return 0;
}

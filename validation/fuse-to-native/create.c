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
	fprintf(stderr, "native create failed: %s (errno %d)\n", phase, errno); \
	exit(1); } } while (0)

static ino_t held(int fd, const char *bytes, nlink_t links)
{
	char buf[64];
	struct stat st;

	MUST(fd >= 0 && !fstat(fd, &st), "open inode");
	MUST(S_ISREG(st.st_mode) && st.st_nlink == links &&
	     st.st_size == (off_t)strlen(bytes), "inode shape");
	MUST(pread(fd, buf, sizeof(buf), 0) == st.st_size &&
	     !memcmp(buf, bytes, st.st_size), "inode bytes");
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

	MUST(lstat(path, &st) == -1 && errno == ENOENT, "no new binding");
}

static int birth(const char *path)
{
	return open(path, O_CREAT | O_EXCL | O_RDWR | O_APPEND, 0600);
}

int main(int argc, char **argv)
{
	ino_t ino, prior, empty, live;
	int a, b, parent;
	char name[16];

	MUST(argc >= 3 && !chdir(argv[2]), "enter mount");
	if (argc == 5 && !strcmp(argv[1], "verify")) {
		MUST(named("born", "new inode\n", 1) == strtoull(argv[3], NULL, 10), "exact born identity");
		MUST(named("empty", "", 1) == strtoull(argv[4], NULL, 10), "exact empty identity");
		MUST(named("current", "", 1) != 0, "last replacement survives");
		for (int i = 0; i < 9; i++) {
			MUST(snprintf(name, sizeof(name), "fill-%d", i) > 0, "fill name");
			MUST(named(name, "", 1) != 0, "full leaf survives");
		}
		absent("incoming");
		absent("over-limit");
		absent("unrepresentable");
		return 0;
	}
	MUST(argc == 3 && !strcmp(argv[1], "create"), "unknown mode");
	umask(0);
	live = named("live", "published through FUSE\n", 2);
	a = birth("born");
	MUST(a >= 0, "first vacant create");
	ino = held(a, "", 1);
	MUST(ino > live && named("born", "", 1) == ino, "fresh linked inode");
	MUST(birth("born") == -1 && errno == EEXIST, "exclusive collision");
	MUST(open("unrepresentable", O_CREAT | O_EXCL | O_RDWR, 0644) == -1 &&
	     errno == EOPNOTSUPP, "unsupported permission mode");
	absent("unrepresentable");
	MUST(write(a, "new inode\n", 10) == 10 && !fsync(a), "existing append uses created inode");
	b = open("born", O_CREAT | O_RDWR, 0600);
	MUST(held(b, "new inode\n", 1) == ino && !close(b), "nonexclusive writable reopen");
	MUST(!close(a), "close created inode");
	/* Replacing names must not exhaust the live slots once their inodes
	 * have drained. A still-open victim must retain its prior identity. */
	prior = 0;
	for (int i = 0; i < 16; i++) {
		a = birth("incoming");
		b = open("current", O_RDONLY);
		empty = held(a, "", 1);
		MUST(empty > prior && !rename("incoming", "current"), "publish successive birth and replacement");
		if (i)
			MUST(held(b, "", 0) == prior && !close(b), "detached descriptor retains original slot");
		else
			MUST(b < 0, "current initially absent");
		MUST(!close(a), "close successor");
		prior = empty;
	}
	a = birth("empty");
	empty = held(a, "", 1);
	MUST(empty > prior && !close(a), "durable empty birth");
	/* Five live names now: live, alias, born, current, and empty. */
	for (int i = 0; i < 9; i++) {
		MUST(snprintf(name, sizeof(name), "fill-%d", i) > 0, "fill name");
		a = birth(name);
		MUST(a >= 0 && !close(a), "fill bounded directory");
	}
	MUST(birth("over-limit") == -1 && errno == ENOSPC, "full directory rejects new birth");
	MUST(birth("born") == -1 && errno == EEXIST, "full directory preserves exclusive collision");
	MUST(named("born", "new inode\n", 1) == ino && named("empty", "", 1) == empty, "refusals leave prior files");
	parent = open(".", O_RDONLY | O_DIRECTORY);
	MUST(parent >= 0 && !fsync(parent) && !close(parent), "sync parent");
	printf("M3:birth-inodes=%lu,%lu\n", (unsigned long)ino, (unsigned long)empty);
	return 0;
}

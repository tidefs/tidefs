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
	fprintf(stderr, "native rename failed: %s (errno %d)\n", phase, errno); \
	exit(1); } } while (0)

static ino_t held(int fd, const char *bytes, nlink_t links)
{
	char buf[64];
	struct stat st;

	MUST(fd >= 0 && !fstat(fd, &st), "open inode");
	MUST(st.st_nlink == links && st.st_size == (off_t)strlen(bytes), "inode shape");
	MUST(pread(fd, buf, sizeof(buf), 0) == st.st_size &&
	     !memcmp(buf, bytes, st.st_size), "inode bytes");
	return st.st_ino;
}

static ino_t file(const char *path, const char *bytes, nlink_t links)
{
	int fd = open(path, O_RDONLY);
	ino_t ino = held(fd, bytes, links);

	MUST(!close(fd), "close observation");
	return ino;
}

static void missing(const char *path)
{
	struct stat st;

	MUST(lstat(path, &st) == -1 && errno == ENOENT, "missing binding");
}

int main(int argc, char **argv)
{
	static const char live[] = "published through FUSE\n";
	static const char gone[] = "original destination\n";
	static const char swap[] = "exchange bytes\n";
	ino_t src, dst, peer;
	int a, b, parent, survivor;

	MUST(argc == 3 && !chdir(argv[2]), "enter mount");
	if (!strcmp(argv[1], "verify")) {
		src = file("peer-link", live, 2);
		MUST(file("peer", live, 2) == src, "recovered source identity");
		peer = file("target", swap, 1);
		MUST(peer != src, "recovered exchanged inode");
		MUST(file("peer-link", live, 2) == src, "retained alias replaces original binding");
		missing("alias");
		missing("live");
		missing("absent");
		return 0;
	}
	MUST(!strcmp(argv[1], "rename"), "unknown mode");
	a = open("live", O_RDWR);
	b = open("target", O_RDWR);
	src = held(a, live, 2);
	dst = held(b, gone, 1);
	peer = file("peer", swap, 2);
	MUST(src != dst && peer != src && peer != dst, "distinct seeds");
	MUST(renameat2(AT_FDCWD, "live", AT_FDCWD, "target", RENAME_NOREPLACE) == -1 &&
	     errno == EEXIST, "no-replace rejects occupied target");
	MUST(renameat2(AT_FDCWD, "live", AT_FDCWD, "absent", RENAME_EXCHANGE) == -1 &&
	     errno == ENOENT, "exchange rejects missing target");
	MUST(!rename("live", "alias"), "same inode rename is unchanged");
	MUST(file("live", live, 2) == src && file("alias", live, 2) == src &&
	     file("target", gone, 1) == dst, "refused bindings unchanged");
	MUST(!renameat2(AT_FDCWD, "live", AT_FDCWD, "absent", RENAME_NOREPLACE), "move to vacant name");
	missing("live");
	MUST(file("absent", live, 2) == src, "moved source identity");
	MUST(!rename("absent", "target"), "replace occupied destination");
	missing("absent");
	MUST(file("target", live, 2) == src && held(a, live, 2) == src &&
	     held(b, gone, 0) == dst, "replacement identities and held detached bytes");
	MUST(pwrite(b, "x", 1, 0) == -1 && errno == EOPNOTSUPP, "detached edit not admitted");
	MUST(!renameat2(AT_FDCWD, "target", AT_FDCWD, "peer", RENAME_EXCHANGE), "exchange inodes");
	MUST(file("peer", live, 2) == src && file("alias", live, 2) == src &&
	     file("target", swap, 2) == peer && held(b, gone, 0) == dst,
	     "exchange preserves held and named identities");
	survivor = open("peer-link", O_RDWR);
	MUST(held(survivor, swap, 2) == peer, "held still-linked victim");
	MUST(!rename("alias", "peer-link"), "replace one of two links");
	missing("alias");
	MUST(held(survivor, swap, 1) == peer && file("target", swap, 1) == peer &&
	     file("peer-link", live, 2) == src, "replacement retains linked victim");
	MUST(pwrite(survivor, swap, 1, 0) == 1 && !fsync(survivor) && !close(survivor),
	     "still-linked victim remains writable");
	parent = open(".", O_RDONLY | O_DIRECTORY);
	MUST(parent >= 0 && !fsync(parent) && !fsync(a) && !fsync(b), "sync parent and held inodes");
	MUST(!close(parent) && !close(a) && !close(b), "close probes");
	return 0;
}

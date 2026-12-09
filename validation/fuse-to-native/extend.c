/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <unistd.h>

#define MUST(test, phase) do { if (!(test)) { \
	fprintf(stderr, "native extend failed: %s (errno %d)\n", phase, errno); \
	exit(1); } } while (0)

static char expected[4032] = "published through FUSE\n";

static ino_t sees_image(int fd)
{
	char got[sizeof(expected) + 1];
	struct stat st;

	MUST(fd >= 0 && !fstat(fd, &st) && st.st_nlink == 2 &&
	     st.st_size == sizeof(expected), "aliases have the full size");
	MUST(pread(fd, got, sizeof(got), 0) == sizeof(expected) &&
	     !memcmp(got, expected, sizeof(expected)), "exact bytes including zero gap");
	return st.st_ino;
}

int main(int argc, char **argv)
{
	int fd, alias, dir;
	struct iovec vec[] = {{.iov_base = "AB", .iov_len = 2}, {.iov_base = "CDE", .iov_len = 3}};
	struct rlimit saved, limited;

	MUST(argc == 3 && !chdir(argv[2]), "enter mount");
	fd = open("live", !strcmp(argv[1], "verify") ? O_RDONLY : O_RDWR);
	alias = open("alias", O_RDONLY);
	MUST(fd >= 0 && alias >= 0, "open aliases");
	if (!strcmp(argv[1], "extend")) {
		MUST(lseek(fd, 7, SEEK_SET) == 7, "set independent cursor");
		MUST(pwrite(fd, "GAP", 3, 83) == 3, "positioned write beyond EOF");
		MUST(lseek(fd, 0, SEEK_CUR) == 7, "positioned write did not move cursor");
		MUST(pwrite(fd, "tail", 4, 84) == 4, "write across EOF");
		MUST(lseek(fd, 20, SEEK_SET) == 20 && write(fd, "UV", 2) == 2 &&
		     lseek(fd, 0, SEEK_CUR) == 22, "ordinary write inside file");
		MUST(getrlimit(RLIMIT_FSIZE, &saved) == 0, "read task limit");
		limited = saved;
		limited.rlim_cur = 93;
		MUST(signal(SIGXFSZ, SIG_IGN) != SIG_ERR && !setrlimit(RLIMIT_FSIZE, &limited),
		     "install task file limit");
		MUST(pwritev(fd, vec, 2, 90) == 3, "task limit accepts a vector prefix");
		MUST(pwrite(fd, "!", 1, 93) == -1 && errno == EFBIG &&
		     !setrlimit(RLIMIT_FSIZE, &saved), "task limit refuses at boundary");
		MUST(lseek(fd, 4030, SEEK_SET) == 4030 && write(fd, "MAX", 3) == 2 &&
		     lseek(fd, 0, SEEK_CUR) == 4032, "format limit returns short count and advances cursor");
		MUST(write(fd, "!", 1) == -1 && errno == EFBIG, "format limit refuses at boundary");
	} else {
		MUST(!strcmp(argv[1], "verify"), "unknown mode");
	}
	memcpy(expected + 20, "UV", 2);
	memcpy(expected + 83, "Gtail", 5);
	memcpy(expected + 90, "ABC", 3);
	memcpy(expected + 4030, "MA", 2);
	MUST(sees_image(fd) == sees_image(alias), "unchanged shared inode");
	if (!strcmp(argv[1], "extend")) {
		dir = open(".", O_RDONLY | O_DIRECTORY);
		MUST(dir >= 0 && !fsync(fd) && !fsync(alias) && !fsync(dir) && !close(dir), "sync file and parent");
	}
	MUST(!close(fd) && !close(alias), "close aliases");
	return 0;
}

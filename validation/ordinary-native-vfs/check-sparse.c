// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define _POSIX_C_SOURCE 200809L
#include <errno.h>
#include <fcntl.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#define PREFIX 65537
#define TAIL (3 * 131072 + 17)

static const char last[] = "end!";
#define SIZE (TAIL + (off_t)(sizeof(last) - 1))

static void require(bool good, const char *why)
{
	if (!good) {
		fprintf(stderr, "sparse fixture: %s (%s)\n", why, strerror(errno));
		exit(1);
	}
}

static char first(off_t i)
{
	return (char)(i % 251);
}

static void seed(const char *path, const char *alias)
{
	char bytes[PREFIX];
	int fd = open(path, O_WRONLY | O_CREAT | O_EXCL, 0640);
	require(fd >= 0, "create file");
	for (off_t i = 0; i < PREFIX; ++i)
		bytes[i] = first(i);
	require(pwrite(fd, bytes, sizeof(bytes), 0) == sizeof(bytes),
		"write initial data");
	require(fsync(fd) == 0, "sync before sparse extension");
	require(pwrite(fd, last, sizeof(last) - 1, TAIL) == sizeof(last) - 1,
		"write data beyond the hole");
	require(fsync(fd) == 0, "sync sparse data");
	require(close(fd) == 0 && link(path, alias) == 0, "link the file");
}

static void compare(int fd, off_t start, size_t count)
{
	char got[65521];
	ssize_t n;
	off_t expected = SIZE - start;
	if (expected < 0)
		expected = 0;
	if (expected > (off_t)count)
		expected = (off_t)count;
	require(count <= sizeof(got), "valid read length");
	n = pread(fd, got, count, start);
	require(n == expected, "read length at hole boundary or EOF");
	for (ssize_t i = 0; i < n; ++i) {
		off_t at = start + i;
		char byte = 0;
		if (at < PREFIX)
			byte = first(at);
		else if (at >= TAIL)
			byte = last[at - TAIL];
		require(got[i] == byte, "read contained wrong data or nonzero hole");
	}
}

static void check(const char *path, const char *alias)
{
	int fd = open(path, O_RDONLY);
	int other = open(alias, O_RDONLY);
	struct stat a, b;
	require(fd >= 0 && other >= 0, "open both links");
	require(fstat(fd, &a) == 0 && fstat(other, &b) == 0,
		"read metadata on both links");
	require(a.st_dev == b.st_dev && a.st_ino == b.st_ino &&
		a.st_nlink == 2 && b.st_nlink == 2 &&
		a.st_size == SIZE && b.st_size == SIZE &&
		(a.st_mode & 07777) == 0640 && a.st_mode == b.st_mode,
		"both links must report the same inode, mode, size and link count");
	pid_t reader = fork();
	int status;
	require(reader >= 0, "start overlapping reader");
	if (reader == 0) {
		for (off_t at = 2; at < SIZE; at += 4093)
			compare(other, at, 8191);
		_exit(0);
	}
	for (off_t at = 0; at < SIZE; at += 65521)
		compare(fd, at, 65521);
	require(waitpid(reader, &status, 0) == reader && WIFEXITED(status) &&
		WEXITSTATUS(status) == 0, "overlapping reader verified the same inode");
	compare(other, 2, 6);
	compare(other, 131070, 12);
	compare(other, TAIL - 2, 18);
	compare(other, SIZE, 1);
	compare(other, SIZE + 512, 8);
	require(close(other) == 0 && close(fd) == 0, "close both links");
}

static void read_window(const char *path, off_t at, bool warm)
{
	int fd = open(path, O_RDONLY);

	require(fd >= 0, "open file for demand-shaped read");
	require(posix_fadvise(fd, 0, 0, POSIX_FADV_RANDOM) == 0,
		"choose demand-shaped readahead");
	compare(fd, at, 4096);
	if (warm) {
		char byte;
		/* Adjacent cache window was not part of the checked fill. */
		require(pread(fd, &byte, 1, 8 * 4096) == -1 && errno == EUCLEAN,
			"read outside the cached window must verify again");
	}
	require(close(fd) == 0, "close demand-read file");
}

static void drop_member_cache(const char *member)
{
	int fd = open(member, O_RDONLY);

	require(fd >= 0, "open member read-only");
	/* Discard raw block cache independently of the verified file cache. */
	require(posix_fadvise(fd, 0, 0, POSIX_FADV_DONTNEED) == 0,
		"drop read-only member cache");
	require(close(fd) == 0, "close raw member");
}

static void reject_damaged_extent(const char *path)
{
	char got[4096];
	int fd = open(path, O_RDONLY);
	int advice;

	require(fd >= 0, "open damaged file");
	advice = posix_fadvise(fd, 0, 0, POSIX_FADV_RANDOM);
	require(advice == 0, "choose demand-shaped readahead");
	/* Start inside an expansion window: both lower and higher offsets
	 * would be populated if the selected record verified successfully. */
	memset(got, 0x5a, sizeof(got));
	require(pread(fd, got, sizeof(got), 7 * 4096) == -1 && errno == EUCLEAN,
		"corrupt extent must fail a random read");
	for (size_t i = 0; i < sizeof(got); ++i)
		require(got[i] == 0x5a, "failed read copied bytes");
	require(pread(fd, got, sizeof(got), 4096) == -1 && errno == EUCLEAN,
		"failed expansion must not populate neighboring pages");
	compare(fd, 2 * 131072, 4096);
	compare(fd, TAIL - 2, 4096);
	require(close(fd) == 0, "close damaged file");
}

int main(int argc, char **argv)
{
	require(argc == 4, "usage: check-sparse seed|check|prime|cached|damaged PATH ALIAS");
	if (strcmp(argv[1], "seed") == 0)
		seed(argv[2], argv[3]);
	else if (strcmp(argv[1], "check") == 0)
		check(argv[2], argv[3]);
	else if (strcmp(argv[1], "prime") == 0)
		read_window(argv[2], 7 * 4096, false);
	else if (strcmp(argv[1], "cached") == 0) {
		drop_member_cache(argv[3]);
		read_window(argv[2], 4096, true);
	} else if (strcmp(argv[1], "damaged") == 0)
		reject_damaged_extent(argv[2]);
	else
		require(false, "unknown operation");
	return 0;
}

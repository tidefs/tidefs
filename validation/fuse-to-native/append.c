/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <signal.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/resource.h>
#include <sys/stat.h>
#include <sys/uio.h>
#include <unistd.h>

#define MUST(test, phase) do { if (!(test)) { \
	fprintf(stderr, "native append failed: %s (errno %d)\n", phase, errno); \
	exit(1); } } while (0)

static const char prefix[] = "published through FUSE\n";
enum { LIMIT = 4032, HALF = 750, SEED = sizeof(prefix) - 1, PAIR = 4 * HALF };
static pthread_barrier_t start;
struct record { int fd; char byte; };

static void *put(void *opaque)
{
	struct record *r = opaque;
	char a[HALF], b[HALF];
	struct iovec iov[] = {{a, sizeof(a)}, {b, sizeof(b)}};
	int rc;

	memset(a, r->byte, sizeof(a));
	memset(b, r->byte + ('a' - 'A'), sizeof(b));
	rc = pthread_barrier_wait(&start);
	MUST(rc == 0 || rc == PTHREAD_BARRIER_SERIAL_THREAD, "start together");
	MUST(writev(r->fd, iov, 2) == 2 * HALF, "whole concurrent append");
	return NULL;
}

static void fill(char *expected, char first)
{
	char other = first == 'A' ? 'B' : 'A';

	MUST(first == 'A' || first == 'B', "append order");
	memcpy(expected, prefix, SEED);
	memset(expected + SEED, first, HALF);
	memset(expected + SEED + HALF, first + ('a' - 'A'), HALF);
	memset(expected + SEED + 2 * HALF, other, HALF);
	memset(expected + SEED + 3 * HALF, other + ('a' - 'A'), HALF);
	memcpy(expected + SEED + PAIR, "PQRLSxy", 7);
	memset(expected + SEED + PAIR + 7, 'Z', LIMIT - SEED - PAIR - 7);
}

static void exact(char first)
{
	char expected[LIMIT], got[LIMIT + 1];
	struct stat a, b;
	int f = open("live", O_RDONLY), g = open("alias", O_RDONLY);

	MUST(f >= 0 && g >= 0 && !fstat(f, &a) && !fstat(g, &b), "open aliases");
	MUST(a.st_ino == b.st_ino && a.st_nlink == 2 && b.st_nlink == 2 &&
	     a.st_size == LIMIT && b.st_size == LIMIT, "exact inode shape");
	fill(expected, first);
	MUST(pread(f, got, sizeof(got), 0) == LIMIT && !memcmp(got, expected, LIMIT), "live bytes");
	MUST(pread(g, got, sizeof(got), 0) == LIMIT && !memcmp(got, expected, LIMIT), "alias bytes");
	MUST(!close(f) && !close(g), "close observation");
}

int main(int argc, char **argv)
{
	struct record a = {.byte = 'A'}, b = {.byte = 'B'};
	struct rlimit saved, small;
	pthread_t ta, tb;
	char tail[LIMIT], order;
	struct iovec per_call = {.iov_base = (void *)"QR", .iov_len = 2};
	struct iovec fault[2] = {{(void *)"xy", 2}};
	long page = sysconf(_SC_PAGESIZE);
	off_t pa, pb;
	int plain;

	MUST(argc >= 3 && !chdir(argv[2]), "enter mount");
	if (argc == 4 && !strcmp(argv[1], "verify")) {
		exact(argv[3][0]);
		return 0;
	}
	MUST(argc == 3 && !strcmp(argv[1], "append"), "unknown mode");
	a.fd = open("live", O_WRONLY | O_APPEND);
	b.fd = open("alias", O_WRONLY | O_APPEND);
	plain = open("alias", O_WRONLY);
	MUST(a.fd >= 0 && b.fd >= 0 && plain >= 0, "separate descriptions");
	MUST(lseek(a.fd, 1, SEEK_SET) == 1 && lseek(b.fd, 2, SEEK_SET) == 2, "move both seek positions");
	MUST(!pthread_barrier_init(&start, NULL, 2) &&
	     !pthread_create(&ta, NULL, put, &a) && !pthread_create(&tb, NULL, put, &b) &&
	     !pthread_join(ta, NULL) && !pthread_join(tb, NULL) &&
	     !pthread_barrier_destroy(&start), "race two vectored writes");
	pa = lseek(a.fd, 0, SEEK_CUR);
	pb = lseek(b.fd, 0, SEEK_CUR);
	MUST((pa == SEED + PAIR && pb == SEED + 2 * HALF) ||
	     (pb == SEED + PAIR && pa == SEED + 2 * HALF), "each reported its own append end");
	order = pa < pb ? 'A' : 'B';
	MUST(pwrite(a.fd, "P", 1, 0) == 1 && lseek(a.fd, 0, SEEK_CUR) == pa,
	     "positioned O_APPEND uses EOF without changing open offset");
	MUST(pwritev2(plain, &per_call, 1, 1, RWF_APPEND) == 2 && lseek(plain, 0, SEEK_CUR) == 0,
	     "per-call append uses EOF and retains positioned offset");
	MUST(!getrlimit(RLIMIT_FSIZE, &saved), "read file size limit");
	small = saved;
	small.rlim_cur = SEED + PAIR + 5;
	MUST(signal(SIGXFSZ, SIG_IGN) != SIG_ERR && !setrlimit(RLIMIT_FSIZE, &small), "set append limit");
	MUST(write(b.fd, "LSdiscard", 9) == 2, "short count at caller limit");
	MUST(write(b.fd, "!", 1) == -1 && errno == EFBIG, "full caller limit");
	MUST(!setrlimit(RLIMIT_FSIZE, &saved), "restore file size limit");
	MUST(page > 0, "get page size");
	fault[1].iov_base = mmap(NULL, page, PROT_NONE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
	fault[1].iov_len = 1;
	MUST(fault[1].iov_base != MAP_FAILED && writev(a.fd, fault, 2) == 2,
	     "short count after a user memory fault");
	MUST(!munmap(fault[1].iov_base, page), "release fault page");
	memset(tail, 'Z', sizeof(tail));
	MUST(write(b.fd, tail, sizeof(tail)) == LIMIT - SEED - PAIR - 7, "short count at media bound");
	MUST(lseek(b.fd, 0, SEEK_CUR) == LIMIT && write(b.fd, "!", 1) == -1 &&
	     errno == EFBIG && lseek(b.fd, 0, SEEK_CUR) == LIMIT, "full file leaves offset unchanged");
	MUST(!fsync(a.fd) && !fsync(b.fd) && !close(a.fd) && !close(b.fd) && !close(plain), "sync both aliases");
	exact(order);
	printf("M3:append-order=%c\n", order);
	return 0;
}

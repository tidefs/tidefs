/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/* Included in the pinned fsstress translation unit. Use one append per line;
 * parent and children share the open description, but not a stdio buffer. */
#include <errno.h>
#include <fcntl.h>
#include <signal.h>
#include <stdarg.h>
#include <stdio.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

static int fs_trace_fd = -1;
static void fs_note(const char *fmt, ...)
{
	char buf[192];
	va_list args;
	int n, saved = errno;
	if (fs_trace_fd < 0) return;
	va_start(args, fmt);
	n = vsnprintf(buf, sizeof(buf), fmt, args);
	va_end(args);
	if (n > 0 && (size_t)n < sizeof(buf)) {
		ssize_t wr;
		do { wr = write(fs_trace_fd, buf, n); } while (wr < 0 && errno == EINTR);
	}
	errno = saved;
}

/* Called only for a captured generic/013 run, with its own process group. */
static int fs_join(int launched, int wanted, volatile sig_atomic_t *stop)
{
	int seen = 0, failed = launched != wanted, terminated = 0;
	for (;;) {
		int status;
		if (*stop && !terminated) {
			failed = 1;
			terminated = 1;
			if (getpgrp() == getpid()) kill(-getpid(), SIGTERM);
		}
		pid_t child = waitpid(-1, &status, 0);
		if (child < 0) {
			if (errno == EINTR) continue;
			if (errno != ECHILD) { perror("waitpid"); failed = 1; }
			break;
		}
		if (WIFEXITED(status)) {
			seen++;
			fs_note("join %d exit %d\n", (int)child, WEXITSTATUS(status));
			if (WEXITSTATUS(status) != 0) failed = 1;
		} else if (WIFSIGNALED(status)) {
			seen++;
			fs_note("join %d signal %d\n", (int)child, WTERMSIG(status));
			failed = 1;
		}
	}
	return failed || seen != launched || *stop;
}

static void fs_roots(int n)
{
	for (int i = 0; i < n; i++) {
		char path[32];
		struct stat64 st;
		snprintf(path, sizeof(path), "p%x", i);
		if (lstat64(path, &st) == 0) {
			if (S_ISDIR(st.st_mode))
				fs_note("root %d %llu %llu\n", i, (unsigned long long)st.st_dev,
					(unsigned long long)st.st_ino);
			else fs_note("absent %d\n", i);
		} else if (errno == ENOENT) fs_note("absent %d\n", i);
		/* Unobserved metadata is not evidence that the path is absent. */
	}
}

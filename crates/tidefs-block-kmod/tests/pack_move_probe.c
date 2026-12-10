/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/* Private guest helper: hold a direct block FD and a single allocation probe
 * FD across the job. No raw device writes; scratch files must not exist. */
#define _GNU_SOURCE
#include <endian.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/fiemap.h>
#include <linux/fs.h>
#include <linux/fsverity.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <unistd.h>
#define CHECK(x)                                                               \
  do {                                                                         \
    if (!(x)) {                                                                \
      perror(#x);                                                              \
      return 1;                                                                \
    }                                                                          \
  } while (0)
static unsigned char data[16384] __attribute__((aligned(4096))),
    expected[16384];
static int verify(int fd) {
  return pread(fd, data, sizeof(data), 0) == sizeof(data) &&
         !memcmp(data, expected, sizeof(data));
}
/* The small scratch files have at most 32 extents. Do not treat unknown or
 * delayed mappings, or a truncated result, as evidence of physical reuse. */
static struct fiemap *extents(int fd) {
  struct fiemap *m = calloc(1, sizeof(*m) + 32 * sizeof(struct fiemap_extent));
  if (!m)
    return NULL;
  m->fm_length = UINT64_MAX;
  m->fm_extent_count = 32;
  m->fm_flags = FIEMAP_FLAG_SYNC;
  if (ioctl(fd, FS_IOC_FIEMAP, m) < 0 || !m->fm_mapped_extents ||
      !(m->fm_extents[m->fm_mapped_extents - 1].fe_flags & FIEMAP_EXTENT_LAST))
    goto bad;
  for (unsigned i = 0; i < m->fm_mapped_extents; i++)
    if (m->fm_extents[i].fe_flags & ~FIEMAP_EXTENT_LAST)
      goto bad;
  struct stat st;
  if (fstat(fd, &st) < 0)
    goto bad;
  for (unsigned i = 0; i < m->fm_mapped_extents; i++) {
    struct fiemap_extent *x = &m->fm_extents[i];
    const uint64_t avail = x->fe_logical < (uint64_t)st.st_size
                               ? (uint64_t)st.st_size - x->fe_logical
                               : 0;
    if (x->fe_length > avail)
      x->fe_length = avail;
  }
  return m;
bad:
  free(m);
  return NULL;
}
static uint64_t overlap(const struct fiemap *a, const struct fiemap *b) {
  uint64_t total = 0;
  for (unsigned i = 0; i < a->fm_mapped_extents; i++)
    for (unsigned j = 0; j < b->fm_mapped_extents; j++) {
      struct fiemap_extent x = a->fm_extents[i], y = b->fm_extents[j];
      uint64_t start =
          x.fe_physical > y.fe_physical ? x.fe_physical : y.fe_physical;
      uint64_t xe = x.fe_physical + x.fe_length,
               ye = y.fe_physical + y.fe_length;
      uint64_t end = xe < ye ? xe : ye;
      if (end > start)
        total += end - start;
    }
  return total;
}
static int marker(const char *p) {
  int fd = open(p, O_CREAT | O_EXCL | O_WRONLY, 0600);
  return fd < 0 ? -1 : close(fd);
}
static int read_until(int fd, const char *path) {
  for (int n = 0; n < 30000; n++) {
    if (!verify(fd))
      return -1;
    if (access(path, F_OK) == 0)
      return n + 1;
    usleep(1000);
  }
  return -1;
}
static int wait_first_move(int fd) {
  unsigned char status[72];
  for (int n = 0; n < 30000; n++) {
    uint64_t epoch, publishes;
    int32_t error;
    if (!verify(fd) || ioctl(fd, _IOR(0x7f, 0x20, status), status) < 0 ||
        memcmp(status, "TFSPMOV1", 8) || status[52] > 1)
      return -1;
    memcpy(&epoch, status + 24, sizeof(epoch));
    memcpy(&publishes, status + 40, sizeof(publishes));
    memcpy(&error, status + 48, sizeof(error));
    if (le64toh(epoch) == 4 && !status[52])
      return le64toh(publishes) == 1 && !error ? n + 1 : -1;
    usleep(100);
  }
  return -1;
}
int main(int argc, char **argv) {
  CHECK(getenv("TIDEFS_PRIVATE_KMOD_GUEST") &&
        !strcmp(getenv("TIDEFS_PRIVATE_KMOD_GUEST"), "1"));
  if (argc == 3 && !strcmp(argv[1], "seal")) {
    struct fsverity_enable_arg req = {.version = 1,
                                      .hash_algorithm =
                                          FS_VERITY_HASH_ALG_SHA256,
                                      .block_size = 4096};
    int f = open(argv[2], O_RDONLY | O_NOFOLLOW);
    CHECK(f >= 0);
    CHECK(ioctl(f, FS_IOC_ENABLE_VERITY, &req) == 0);
    return 0;
  }
  CHECK(argc == 4 && !strcmp(argv[1], "hold"));
  int volume = open("/dev/tidefs", O_RDONLY | O_DIRECT),
      want = open(argv[2], O_RDONLY);
  CHECK(volume >= 0 && want >= 0 &&
        read(want, expected, sizeof(expected)) == sizeof(expected));
  CHECK(chdir(argv[3]) == 0);
  struct statvfs st;
  CHECK(statvfs(".", &st) == 0 && st.f_frsize == 4096 && st.f_blocks <= 32768);
  int old = open("old", O_RDONLY | O_NOFOLLOW);
  CHECK(old >= 0);
  struct fiemap *before = extents(old);
  CHECK(before);
  CHECK(close(old) == 0 &&
        unlink("old") == 0); // The kernel pack owner is now the sole inode pin.
  int fill = open("fill", O_CREAT | O_EXCL | O_RDWR, 0600),
      probe = open("probe", O_CREAT | O_EXCL | O_RDWR, 0600);
  CHECK(fill >= 0 && probe >= 0);
  off_t pos = 0;
  for (off_t step = 1024 * 1024; step >= 4096; step /= 2) {
    while (fallocate(fill, 0, pos, step) == 0)
      pos += step;
    CHECK(errno == ENOSPC);
  }
  CHECK(syncfs(fill) == 0);
  CHECK(fallocate(probe, 0, 0, sizeof(data)) < 0 && errno == ENOSPC);
  CHECK(verify(volume));
  puts("KMOD-PRESSURE: 16384-byte allocation refused before handoff");
  fflush(stdout);
  CHECK(marker("/tmp/native-move-ready") == 0);
  int reads = wait_first_move(volume);
  CHECK(reads > 0);
  CHECK(fallocate(probe, 0, 0, sizeof(data)) == 0);
  off_t end = sizeof(data);
  while (end < 1024 * 1024 && fallocate(probe, 0, end, 4096) == 0)
    end += 4096;
  CHECK(end < 1024 * 1024 && errno == ENOSPC);
  memset(data, 0xa7, sizeof(data));
  for (off_t at = 0; at < end; at += 4096)
    CHECK(pwrite(probe, data, 4096, at) == 4096);
  CHECK(fsync(probe) == 0 && verify(volume));
  struct fiemap *after = extents(probe);
  CHECK(after);
  uint64_t used = overlap(before, after);
  if (used < 4096) {
    for (int i = 0; i < 2; i++) {
      struct fiemap *m = i ? after : before;
      for (unsigned j = 0; j < m->fm_mapped_extents; j++)
        fprintf(stderr, "%s physical=%llu length=%llu\n", i ? "probe" : "old",
                m->fm_extents[j].fe_physical, m->fm_extents[j].fe_length);
    }
  }
  CHECK(used >= 4096);
  printf("KMOD-PRESSURE: same two FDs; %llu bytes of the old pack extents "
         "overwritten and synced\n",
         (unsigned long long)used);
  fflush(stdout);
  CHECK(marker("/tmp/native-move-allocated") == 0);
  int churn = read_until(volume, "/tmp/native-move-done");
  CHECK(churn > 0);
  CHECK(pread(probe, data, sizeof(data), 0) == sizeof(data));
  for (size_t i = 0; i < sizeof(data); i++)
    CHECK(data[i] == 0xa7);
  printf("KMOD-CHURN: %d verified direct reads; probe contents survived "
         "rotation\n",
         reads + churn);
  return 0;
}

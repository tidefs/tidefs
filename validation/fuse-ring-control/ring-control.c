// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
#define FUSE_USE_VERSION 318
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <fuse_lowlevel.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define WIDTH (128 * 1024)
static unsigned char payload[WIDTH];
static atomic_uint reads[2], releases[2], reply_errors;
static bool ring_capable;

static void start(void *data, struct fuse_conn_info *conn)
{
    (void)data;
    ring_capable = (conn->capable_ext & FUSE_CAP_OVER_IO_URING) != 0;
}

static void attrs(fuse_ino_t ino, struct stat *st)
{
    memset(st, 0, sizeof(*st));
    st->st_ino = ino;
    st->st_mode = ino == FUSE_ROOT_ID ? S_IFDIR | 0555 : S_IFREG | 0444;
    st->st_nlink = ino == FUSE_ROOT_ID ? 2 : 1;
    st->st_size = ino == FUSE_ROOT_ID ? 0 : WIDTH;
}

static void lookup(fuse_req_t req, fuse_ino_t parent, const char *name)
{
    if (parent != FUSE_ROOT_ID || strcmp(name, "payload") != 0) {
        fuse_reply_err(req, ENOENT);
        return;
    }
    struct fuse_entry_param entry = {.ino = 2, .attr_timeout = 1, .entry_timeout = 1};
    attrs(entry.ino, &entry.attr);
    fuse_reply_entry(req, &entry);
}

static void getattr(fuse_req_t req, fuse_ino_t ino, struct fuse_file_info *fi)
{
    (void)fi;
    if (ino != FUSE_ROOT_ID && ino != 2) {
        fuse_reply_err(req, ENOENT);
        return;
    }
    struct stat st;
    attrs(ino, &st);
    fuse_reply_attr(req, &st, 1);
}

static void open_file(fuse_req_t req, fuse_ino_t ino, struct fuse_file_info *fi)
{
    if (ino != 2 || (fi->flags & O_ACCMODE) != O_RDONLY) {
        fuse_reply_err(req, ino == 2 ? EROFS : EISDIR);
        return;
    }
    fuse_reply_open(req, fi);
}

static void read_file(fuse_req_t req, fuse_ino_t ino, size_t size, off_t off,
                      struct fuse_file_info *fi)
{
    (void)fi;
    if (ino != 2 || off < 0) {
        fuse_reply_err(req, EINVAL);
        return;
    }
    if (off >= WIDTH) {
        fuse_reply_buf(req, NULL, 0);
        return;
    }
    size_t available = WIDTH - (size_t)off;
    size = size < available ? size : available;
    bool ring = fuse_req_is_uring(req);
    atomic_fetch_add_explicit(&reads[ring], 1, memory_order_relaxed);
    if (fuse_reply_buf(req, (const char *)payload + off, size) != 0)
        atomic_fetch_add_explicit(&reply_errors, 1, memory_order_relaxed);
}

static void release(fuse_req_t req, fuse_ino_t ino, struct fuse_file_info *fi)
{
    (void)ino;
    (void)fi;
    atomic_fetch_add_explicit(&releases[fuse_req_is_uring(req)], 1, memory_order_relaxed);
    if (fuse_reply_err(req, 0) != 0)
        atomic_fetch_add_explicit(&reply_errors, 1, memory_order_relaxed);
}

int main(int argc, char **argv)
{
    struct fuse_args args = FUSE_ARGS_INIT(argc, argv);
    struct fuse_cmdline_opts opts = {0};
    struct fuse_lowlevel_ops ops = {
        .init = start, .lookup = lookup, .getattr = getattr, .open = open_file,
        .read = read_file, .release = release,
    };
    struct fuse_session *session = NULL;
    int rc = 1;
    for (size_t i = 0; i < WIDTH; i++)
        payload[i] = (unsigned char)((i * 13 + i / 257) & 255);
    if (fuse_parse_cmdline(&args, &opts) != 0 || !opts.mountpoint)
        goto done;
    session = fuse_session_new(&args, &ops, sizeof(ops), NULL);
    if (!session)
        goto done;
    if (fuse_set_signal_handlers(session) != 0)
        goto done;
    if (fuse_session_mount(session, opts.mountpoint) == 0) {
        rc = fuse_session_loop(session);
        fuse_session_unmount(session);
    }
    fuse_remove_signal_handlers(session);
done:
    if (session)
        fuse_session_destroy(session);
    free(opts.mountpoint);
    fuse_opt_free_args(&args);
    printf("{\"capable\":%s,\"classic_reads\":%u,\"ring_reads\":%u,"
           "\"classic_releases\":%u,\"ring_releases\":%u,\"reply_errors\":%u}\n",
           ring_capable ? "true" : "false", atomic_load(&reads[0]), atomic_load(&reads[1]),
           atomic_load(&releases[0]), atomic_load(&releases[1]), atomic_load(&reply_errors));
    return rc == 0 ? 0 : 1;
}

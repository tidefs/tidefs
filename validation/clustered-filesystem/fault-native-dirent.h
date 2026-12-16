/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/* Only a disposable Linux VM fixture. Back the syscall destination with a
 * private FUSE file and hold its first READ until recall detaches TideFS. */
#include <linux/fuse.h>
#include <sys/mount.h>
#include <sys/uio.h>
#include <sys/wait.h>

#define FAULT_FILE "/run/fault-destination/page"

static void fault_byte(int fd, int send)
{
    char byte = 'x';
    const ssize_t n = send ? write(fd, &byte, 1) : read(fd, &byte, 1);
    if (n != 1)
        _exit(70);
}

static void fault_server(int fuse, int seen, int release)
{
    union {
        char bytes[65536];
        struct fuse_in_header in;
    } req;
    for (;;) {
        ssize_t n = read(fuse, req.bytes, sizeof(req));
        if (n == -1 && errno == EINTR)
            continue;
        if (n == -1 && errno == ENODEV)
            _exit(0);
        if (n < (ssize_t)sizeof(req.in))
            _exit(71);
        struct fuse_out_header out = {.unique = req.in.unique};
        struct fuse_init_out init = {.major = 7, .minor = 31, .max_write = 4096};
        struct fuse_attr_out attr = {.attr = {.ino = req.in.nodeid, .size = 4096,
            .mode = S_IFREG | 0600, .nlink = 1, .blksize = 4096}};
        struct fuse_entry_out entry = {.nodeid = 2, .generation = 1, .attr = attr.attr};
        struct fuse_open_out open = {.fh = 1};
        unsigned char page[4096];
        struct iovec vec[2] = {{&out, sizeof(out)}, {NULL, 0}};
        if (req.in.nodeid == 1) {
            attr.attr.mode = S_IFDIR | 0700;
            attr.attr.nlink = 2;
        }
        entry.attr.ino = 2;
        switch (req.in.opcode) {
        case FUSE_INIT: vec[1] = (struct iovec){&init, sizeof(init)}; break;
        case FUSE_LOOKUP: vec[1] = (struct iovec){&entry, sizeof(entry)}; break;
        case FUSE_GETATTR: vec[1] = (struct iovec){&attr, sizeof(attr)}; break;
        case FUSE_OPEN: vec[1] = (struct iovec){&open, sizeof(open)}; break;
        case FUSE_READ:
            fault_byte(seen, 1);
            fault_byte(release, 0);
            memset(page, 0xa5, sizeof(page));
            vec[1] = (struct iovec){page, sizeof(page)};
            break;
        case FUSE_FLUSH: case FUSE_RELEASE: break;
        case FUSE_FORGET: case FUSE_BATCH_FORGET: continue;
        case FUSE_DESTROY: _exit(0);
        default: out.error = -ENOSYS; break;
        }
        out.len = (uint32_t)(vec[0].iov_len + vec[1].iov_len);
        if (writev(fuse, vec, vec[1].iov_len ? 2 : 1) != (ssize_t)out.len)
            _exit(72);
    }
}

static int deferred_dirent_fault(int dir)
{
    const char *path = "/run/fault-destination";
    int fuse = open("/dev/fuse", O_RDWR | O_CLOEXEC);
    int ready[2], release[2], dircall[2];
    char options[128];
    if (fuse < 0 || pipe(ready) || pipe(release) || pipe(dircall) || mkdir(path, 0700))
        return -1;
    snprintf(options, sizeof(options), "fd=%d,rootmode=40000,user_id=0,group_id=0", fuse);
    if (mount("dirent-fault-fixture", path, "fuse", MS_NOSUID | MS_NODEV, options))
        return -1;
    pid_t server = fork();
    if (server < 0)
        return -1;
    if (server == 0) {
        close(ready[0]); close(release[1]);
        fault_server(fuse, ready[1], release[0]);
    }
    close(fuse); close(ready[1]); close(release[0]);
    int fd = open(FAULT_FILE, O_RDONLY | O_CLOEXEC);
    if (fd < 0)
        return -1;
    unsigned char *mem = mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_PRIVATE, fd, 0);
    if (mem == MAP_FAILED || close(fd))
        return -1;
    pid_t consumer = fork();
    if (consumer < 0)
        return -1;
    if (consumer == 0) {
        close(dircall[0]);
        ssize_t rc = syscall(SYS_getdents64, dir, mem, 24);
        if (stopped("getdents64 after destination fault", rc))
            _exit(73);
        for (size_t i = 0; i < 24; ++i)
            if (mem[i] != 0xa5)
                _exit(74);
        if (lseek(dir, 0, SEEK_CUR) != 0)
            _exit(75);
        fault_byte(dircall[1], 1);
        _exit(0);
    }
    close(dircall[1]);
    fault_byte(ready[0], 0);
    marker("FS-NATIVE-DIRENT-FAULT-HELD");
    if (require_command("DETACHED\n"))
        return -1;
    fault_byte(release[1], 1);
    fault_byte(dircall[0], 0);
    int state;
    if (waitpid(consumer, &state, 0) != consumer || state != 0 || munmap(mem, 4096)
        || umount2(path, MNT_DETACH) || waitpid(server, &state, 0) != server || state != 0)
        return -1;
    close(ready[0]); close(release[1]); close(dircall[0]);
    marker("FS-NATIVE-DIRENT-FAULT-REFUSED");
    return 0;
}

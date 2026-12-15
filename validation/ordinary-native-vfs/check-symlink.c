/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>
#define CHECK(x) do { if (!(x)) { fprintf(stderr, "line %d %s: %s\n", __LINE__, #x, strerror(errno)); exit(1); } } while (0)
static const char payload[] = "same dataset target\n";
static const char updated[] = "next dataset target\n";
_Static_assert(sizeof(payload) == sizeof(updated), "in-capacity overwrite");
static const char raw[] = "no-such-\xff";
static void link_entry(const char *path, const char *name)
{
    DIR *dir=opendir(path);
    CHECK(dir!=NULL);
    unsigned seen=0;
    struct dirent *entry;
    errno=0;
    while ((entry=readdir(dir)) != NULL) {
        if (strcmp(entry->d_name,name)==0) {
            CHECK(entry->d_type==DT_LNK);
            ++seen;
        }
    }
    CHECK(errno==0 && seen==1 && closedir(dir)==0);
}
static void check_link(const char *name, const char *target)
{
    struct stat s;
    char buf[64]; memset(buf, 0x55, sizeof(buf));
    size_t n = strlen(target);
    CHECK(lstat(name,&s)==0 && S_ISLNK(s.st_mode) && s.st_size==(off_t)n && s.st_nlink==1);
    CHECK((s.st_mode&07777)==0777 && s.st_uid==getuid() && s.st_gid==getgid());
    CHECK(s.st_blocks==0);
    CHECK(readlink(name,buf,sizeof(buf))==(ssize_t)n && memcmp(buf,target,n)==0 && (unsigned char)buf[n]==0x55);
    memset(buf, 0x55, sizeof(buf));
    CHECK(readlink(name,buf,3)==3 && memcmp(buf,target,3)==0 && (unsigned char)buf[3]==0x55);
}
static void check_update(void)
{
    int held=open("sub/relative",O_PATH|O_NOFOLLOW|O_CLOEXEC);
    struct stat prior, after;
    CHECK(held>=0 && fstat(held,&prior)==0 && S_ISLNK(prior.st_mode));
    /* Linux refuses the absent directory symlink operation before calling us. */
    CHECK(symlink("target","uncreated")==-1 && errno==EPERM);
    CHECK(link("dangling","uncreated")==-1 && errno==EOPNOTSUPP);
    CHECK(rename("dangling","uncreated")==-1 && errno==EOPNOTSUPP);
    CHECK(rename("target","dangling")==-1 && errno==EOPNOTSUPP);
    CHECK(lstat("uncreated",&after)==-1 && errno==ENOENT);

    int ready[2];
    CHECK(pipe(ready)==0);
    pid_t pid=fork();
    CHECK(pid>=0);
    if (!pid) {
        CHECK(close(ready[0])==0);
        check_link("sub/relative","../target");
        CHECK(write(ready[1],"1",1)==1 && close(ready[1])==0);
        for (unsigned i=0; i<1500; ++i)
            check_link("sub/relative","../target");
        _exit(0);
    }
    char byte, target[16];
    CHECK(close(ready[1])==0 && read(ready[0],&byte,1)==1 && byte=='1' && close(ready[0])==0);
    int fd=open("target",O_RDWR|O_SYNC|O_CLOEXEC);
    CHECK(fd>=0 && pwrite(fd,"temp",4,0)==4 && pwrite(fd,"next",4,0)==4 && fsync(fd)==0 && close(fd)==0);
    int status;
    CHECK(waitpid(pid,&status,0)==pid && WIFEXITED(status) && WEXITSTATUS(status)==0);
    CHECK(fstat(held,&after)==0 && after.st_ino==prior.st_ino && after.st_dev==prior.st_dev && after.st_nlink==prior.st_nlink);
    CHECK(readlinkat(held,"",target,sizeof(target))==9 && memcmp(target,"../target",9)==0 && close(held)==0);
}

static int check_fenced(void)
{
    int held=open("sub/relative",O_PATH|O_NOFOLLOW|O_CLOEXEC);
    char buf[64], untouched[64];
    CHECK(held>=0 && readlinkat(held,"",buf,sizeof(buf))==9 && memcmp(buf,"../target",9)==0);
    int fd=open("target",O_RDWR|O_DSYNC|O_CLOEXEC);
    CHECK(fd>=0 && pwrite(fd,"fail",4,0)==-1 && errno==EIO);
    CHECK(fsync(fd)==-1 && errno==EIO && close(fd)==0);
    memset(untouched,0x55,sizeof(untouched));
    memcpy(buf,untouched,sizeof(buf));
    CHECK(readlinkat(held,"",buf,sizeof(buf))==-1 && errno==EIO);
    CHECK(memcmp(buf,untouched,sizeof(buf))==0);
    CHECK(readlink("sub/relative",buf,sizeof(buf))==-1 && errno==EIO);
    CHECK(memcmp(buf,untouched,sizeof(buf))==0 && close(held)==0);
    return 0;
}

static int unlinked(void)
{
    struct stat s;
    CHECK(lstat("raw-target", &s) == -1 && errno == ENOENT);
    check_link("dangling", "missing-target");
    check_link("sub/relative", "../target");
    int fd = open("sub/relative", O_RDONLY | O_CLOEXEC);
    char buf[64];
    CHECK(fd >= 0 && read(fd, buf, sizeof(buf)) == sizeof(payload)-1);
    CHECK(!memcmp(buf, payload, sizeof(payload)-1) && close(fd) == 0);
    puts("SYMLINK: last raw target absent; neighbors unchanged");
    return 0;
}

static int unlink_last(int fault)
{
    struct stat s, prior;
    check_link("raw-target", raw);
    int fd = open("raw-target", O_PATH | O_NOFOLLOW | O_CLOEXEC);
    CHECK(fd >= 0 && fstat(fd, &prior) == 0 && S_ISLNK(prior.st_mode));
    if (fault) {
        char buf[64], untouched[64];
        memset(untouched, 0x55, sizeof(untouched));
        memcpy(buf, untouched, sizeof(buf));
        CHECK(unlink("raw-target") == -1 && errno == EIO);
        CHECK(readlinkat(fd, "", buf, sizeof(buf)) == -1 && errno == EIO);
        CHECK(memcmp(buf, untouched, sizeof(buf)) == 0 && close(fd) == 0);
        return 0;
    }
    CHECK(unlink("raw-target") == 0);
    CHECK(fstat(fd, &s) == 0 && s.st_ino == prior.st_ino && s.st_dev == prior.st_dev);
    CHECK(S_ISLNK(s.st_mode) && s.st_size == prior.st_size && s.st_nlink == 0 && s.st_blocks == 0);
    char buf[64]; memset(buf, 0x55, sizeof(buf));
    CHECK(readlinkat(fd, "", buf, sizeof(buf)) == sizeof(raw)-1);
    CHECK(!memcmp(buf, raw, sizeof(raw)-1) && buf[sizeof(raw)-1] == 0x55);
    int dfd = open(".", O_RDONLY | O_DIRECTORY | O_CLOEXEC);
    CHECK(dfd >= 0 && fsync(dfd) == 0 && close(dfd) == 0);
    puts("SYMLINK: exact detached raw target retained by nofollow handle");
    CHECK(unlinked() == 0 && fflush(stdout) == 0);
    int serial = open("/dev/ttyS1", O_WRONLY | O_CLOEXEC);
    static const char ack[] = "M3:ordinary-symlink-unlink-ack\n";
    CHECK(serial >= 0 && write(serial, ack, sizeof(ack)-1) == sizeof(ack)-1);
    // The host cuts the VM before the handle can drop its pin.
    for (;;) pause();
}

int main(int argc, char **argv)
{
    CHECK(argc==2 && chdir("/child")==0);
    if (strcmp(argv[1],"seed")==0) {
        CHECK(mkdir("sub",0750)==0);
        int fd=open("target",O_CREAT|O_WRONLY|O_EXCL|O_CLOEXEC,0640);
        CHECK(fd>=0 && write(fd,payload,sizeof(payload)-1)==(ssize_t)sizeof(payload)-1 && fsync(fd)==0 && close(fd)==0);
        CHECK(symlink("../target","sub/relative")==0 && symlink("missing-target","dangling")==0 && symlink(raw,"raw-target")==0);
        fd=open("sub",O_RDONLY|O_DIRECTORY|O_CLOEXEC); CHECK(fd>=0 && fsync(fd)==0 && close(fd)==0);
        fd=open(".",O_RDONLY|O_DIRECTORY|O_CLOEXEC); CHECK(fd>=0 && fsync(fd)==0 && close(fd)==0);
    }
    if (!strcmp(argv[1],"unlink") || !strcmp(argv[1],"unlinkfault"))
        return unlink_last(!strcmp(argv[1],"unlinkfault"));
    if (!strcmp(argv[1],"unlinknative") || !strcmp(argv[1],"unlinkfuse") || !strcmp(argv[1],"unlinkrepair"))
        return unlinked();
    if (!strcmp(argv[1],"fenced"))
        return check_fenced();
    if (!strcmp(argv[1],"update"))
        check_update();
    int successor = !strcmp(argv[1],"update") || !strcmp(argv[1],"nativeafter") || !strcmp(argv[1],"fuseafter");
    const char *want = successor ? updated : payload;
    check_link("sub/relative","../target"); check_link("dangling","missing-target"); check_link("raw-target",raw);
    struct stat a,b,c;
    CHECK(lstat("sub/relative",&a)==0 && lstat("dangling",&b)==0 && lstat("raw-target",&c)==0);
    printf("M3:symlink-inodes=%" PRIuMAX ":%" PRIuMAX ":%" PRIuMAX "\n",
           (uintmax_t)a.st_ino,(uintmax_t)b.st_ino,(uintmax_t)c.st_ino);
    int fd=open("sub/relative",O_RDONLY|O_CLOEXEC), nofollow=open("dangling",O_PATH|O_NOFOLLOW|O_CLOEXEC);
    struct stat s,t; char buf[64];
    CHECK(fd>=0 && nofollow>=0 && fstat(nofollow,&s)==0 && S_ISLNK(s.st_mode) && close(nofollow)==0);
    CHECK(fstat(fd,&s)==0 && stat("target",&t)==0 && s.st_ino==t.st_ino && s.st_dev==t.st_dev);
    CHECK(read(fd,buf,sizeof(buf))==(ssize_t)sizeof(payload)-1 && memcmp(buf,want,sizeof(payload)-1)==0 && close(fd)==0);
    CHECK(open("dangling",O_RDONLY|O_CLOEXEC)==-1 && errno==ENOENT);
    if (!strcmp(argv[1],"native") || !strcmp(argv[1],"nativeafter") || !strcmp(argv[1],"update")) {
        link_entry(".","dangling"); link_entry("sub","relative");
    }
    puts("SYMLINK: exact relative and dangling targets verified");
    return 0;
}

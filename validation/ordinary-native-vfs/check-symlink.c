/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>
#define CHECK(x) do { if (!(x)) { fprintf(stderr, "line %d %s: %s\n", __LINE__, #x, strerror(errno)); exit(1); } } while (0)
static const char payload[] = "same dataset target\n";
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
    check_link("sub/relative","../target"); check_link("dangling","missing-target"); check_link("raw-target",raw);
    int fd=open("sub/relative",O_RDONLY|O_CLOEXEC), nofollow=open("dangling",O_PATH|O_NOFOLLOW|O_CLOEXEC);
    struct stat s,t; char buf[64];
    CHECK(fd>=0 && nofollow>=0 && fstat(nofollow,&s)==0 && S_ISLNK(s.st_mode) && close(nofollow)==0);
    CHECK(fstat(fd,&s)==0 && stat("target",&t)==0 && s.st_ino==t.st_ino && s.st_dev==t.st_dev);
    CHECK(read(fd,buf,sizeof(buf))==(ssize_t)sizeof(payload)-1 && memcmp(buf,payload,sizeof(payload)-1)==0 && close(fd)==0);
    CHECK(open("dangling",O_RDONLY|O_CLOEXEC)==-1 && errno==ENOENT);
    if (!strcmp(argv[1],"native")) {
        link_entry(".","dangling"); link_entry("sub","relative");
    }
    puts("SYMLINK: exact relative and dangling targets verified");
    return 0;
}

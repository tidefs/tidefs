/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>
#define CK(v) do { if (!(v)) { fprintf(stderr, "dir-move:%d: %s (%s)\n", __LINE__, #v, strerror(errno)); exit(1); } } while (0)
static int opened(int base, const char *p,int flags) { int fd=openat(base,p,O_NOFOLLOW|flags,0600); CK(fd>=0); return fd; }
static uintmax_t ino(int fd,nlink_t n) { struct stat s; CK(fstat(fd,&s)==0 && s.st_nlink==n); return s.st_ino; }
static void exact(int parent,const char *name,const char *want)
{
    int fd=opened(parent,name,O_RDONLY);
    char buf[64]; CK(read(fd,buf,sizeof(buf))==(ssize_t)strlen(want) && !memcmp(buf,want,strlen(want)));
    CK(close(fd)==0);
}
static void prepare(const char *p,const char *v)
{
    int fd=opened(AT_FDCWD,p,O_CREAT|O_EXCL|O_RDWR);
    CK(write(fd,v,strlen(v))==(ssize_t)strlen(v) && fsync(fd)==0 && close(fd)==0);
}
static void vacuum(const char *p)
{
    struct stat s; CK(lstat(p,&s)==-1 && errno==ENOENT);
}
// Six 190-byte names exceed the ordinary 1024-byte inline bound.
static void fill(int parent, int seed)
{
    char name[192]; memset(name, 'x', sizeof(name)); name[190]=0;
    for (int i=0;i<6;i++) {
        name[0]='0'+i;
        if (seed) {
            int fd=opened(parent,name,O_CREAT|O_EXCL|O_RDWR); CK(close(fd)==0);
        } else exact(parent,name,"");
    }
}
static int dir(const char *p) { return opened(AT_FDCWD,p,O_RDONLY|O_DIRECTORY); }
static void syncdir(const char *p) { int fd=dir(p); CK(fsync(fd)==0 && close(fd)==0); }
static uintmax_t contents(int fd, uintmax_t parent, nlink_t parent_links)
{
    uintmax_t ident=ino(fd,3);
    int sub=opened(fd,"sub",O_RDONLY|O_DIRECTORY);
    int back=opened(fd,"..",O_RDONLY|O_DIRECTORY);
    int back_sub=opened(sub,"..",O_RDONLY|O_DIRECTORY);
    CK(ino(back,parent_links)==parent && ino(back_sub,3)==ident && ino(sub,2)!=ident);
    exact(sub,"data","inside"); exact(fd,"direct","kept");
    CK(close(sub)==0 && close(back)==0 && close(back_sub)==0);
    return ident;
}
int main(int argc, char **argv)
{
    CK(argc==5 && chdir(argv[2])==0);
    const char *mode=argv[1];
    CK((!strcmp(argv[3],"0") || !strcmp(argv[3],"1")) &&
       (!strcmp(argv[4],"inline") || !strcmp(argv[4],"indexed")));
    int across=*argv[3]=='1', indexed=!strcmp(argv[4],"indexed");
    const char *dst=across?"right/moved":"left/moved";
    if (!strcmp(mode,"dirmoveseed")) {
        CK(mkdir("left",0755)==0 && mkdir("right",0755)==0 && mkdir("left/tree",0755)==0);
        CK(mkdir("left/tree/sub",0755)==0);
        prepare("left/tree/sub/data","inside"); prepare("left/tree/direct","kept");
        prepare("left/guard","l"); prepare("right/guard","r");
        if (indexed) {
            int l=dir("left"), r=dir("right"), fd=dir("left/tree");
            fill(l,1); fill(r,1); fill(fd,1);
            CK(close(l)==0 && close(r)==0 && close(fd)==0);
        }
        syncdir("left/tree/sub"); syncdir("left/tree"); syncdir("left"); syncdir("right"); syncdir(".");
        return 0;
    }
    int old=!strcmp(mode,"dirmoveold");
    int new=!strcmp(mode,"dirmovenew") || !strcmp(mode,"dirmovefuse") || !strcmp(mode,"dirmoverepair");
    int fault=!strcmp(mode,"dirmovefault"), live=!strcmp(mode,"dirmovelive");
    CK(old || new || fault || live);
    nlink_t ln=new&&across?2:3, rn=new&&across?3:2;
    int l=dir("left"), r=dir("right"), fd=dir(new?dst:"left/tree"), guard=opened(r,"guard",O_RDONLY);
    uintmax_t lid=ino(l,ln), rid=ino(r,rn), other=ino(guard,1);
    CK(lid!=rid); exact(l,"guard","l"); exact(r,"guard","r");
    if (indexed) { fill(l,0); fill(r,0); fill(fd,0); }
    uintmax_t ident=contents(fd,new&&across?rid:lid,new&&across?rn:ln); CK(ident!=other && ident!=lid && ident!=rid);
    vacuum(new?"left/tree":dst);
    if (live || fault) {
        CK(rename("left/tree","left/tree/sub/cycle")==-1 && errno==EINVAL);
        vacuum("left/tree/sub/cycle");
        CK(renameat2(l,"tree",r,"guard",RENAME_NOREPLACE)==-1 && errno==EEXIST);
        if (fault) {
            CK(renameat2(l,"tree",across?r:l,"moved",RENAME_NOREPLACE)==-1 && errno==EIO);
            CK(openat(fd,"direct",O_RDONLY)==-1 && errno==EIO);
            struct stat st; CK(fstat(fd,&st)==-1 && errno==EIO && fstat(guard,&st)==-1 && errno==EIO);
            CK(fsync(l)==-1 && errno==EIO && fsync(r)==-1 && errno==EIO);
        } else {
            CK(rename("left/tree",dst)==0 && fsync(l)==0 && fsync(r)==0);
            vacuum("left/tree");
            int moved=dir(dst);
            CK(contents(fd,across?rid:lid,3)==ident && ino(moved,3)==ident);
            CK(ino(l,across?2:3)==lid && ino(r,across?3:2)==rid);
            exact(l,"guard","l"); exact(r,"guard","r");
            if (indexed) { fill(l,0); fill(r,0); fill(fd,0); }
            CK(close(moved)==0);
        }
    }
    int marker=opened(AT_FDCWD,"/dev/ttyS1",O_WRONLY|O_NOCTTY);
    CK(dprintf(marker,"M3:dir-move source=%" PRIuMAX " guard=%" PRIuMAX "\n",ident,other)>0);
    return 0;
}

/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
/* Private guest only: hold a read-only open before promotion, or the first
 * read-only open of the final name after rename. No product hooks or writes. */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <linux/limits.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/fanotify.h>
#include <unistd.h>
static void fail(const char *s) { perror(s); exit(1); }
static void mark(const char *p) {
    int fd = open(p,O_CREAT|O_EXCL|O_WRONLY,0600); if(fd<0 || close(fd))fail(p);
}
int main(int argc,char **argv){
    if(argc!=3)return 2;
    int stage=!strcmp(argv[2],"prepared"), count=0;
    if(!stage && strcmp(argv[2],"renamed"))return 2;
    int f=fanotify_init(FAN_CLASS_CONTENT|FAN_CLOEXEC,O_RDONLY|O_LARGEFILE);
    if(f<0 || fanotify_mark(f,FAN_MARK_ADD,FAN_OPEN_PERM|FAN_EVENT_ON_CHILD,AT_FDCWD,argv[1]))fail("fanotify");
    mark("/run/gate-ready");
    for(;;){struct fanotify_event_metadata e;ssize_t n=read(f,&e,sizeof e);
        if(n<0 && errno==EINTR)continue;
        if(n!=sizeof e || e.vers!=FANOTIFY_METADATA_VERSION || e.fd<0 || e.event_len!=sizeof e)fail("event");
        char proc[64],path[PATH_MAX+1];snprintf(proc,sizeof proc,"/proc/self/fd/%d",e.fd);ssize_t len=readlink(proc,path,PATH_MAX);if(len<0)fail("readlink");path[len]=0;
        char *base=strrchr(path,'/');if(base && !strcmp(base+1,stage?".tidefs-authority-stage":"tidefs-authority-1.tpack") && ++count==(stage?2:1)){mark("/run/gate-hit");for(;;)pause();}
        struct fanotify_response r={.fd=e.fd,.response=FAN_ALLOW};if(write(f,&r,sizeof r)!=sizeof r)fail("allow");close(e.fd);
    }
}

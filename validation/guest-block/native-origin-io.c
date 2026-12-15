/* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note */
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <inttypes.h>
#include <linux/dm-ioctl.h>
#include <linux/fs.h>
#include <linux/loop.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <sys/mman.h>
#include <sys/uio.h>
#include <sys/stat.h>
#include <sys/sysmacros.h>
#include <unistd.h>

#define BS 4096
static unsigned char page[BS*2] __attribute__((aligned(BS)));
static void check(bool valid,const char *label){if(!valid){perror(label);exit(1);}}
static void refused(long value,const char *label){
    if(value!=-1||errno!=EOPNOTSUPP){fprintf(stderr,"%s expected EOPNOTSUPP; got %ld (%d)\n",label,value,errno);exit(2);}
    printf("DIRECT-QA:refused %s\n",label);
}
static void mapper(int dev){
    unsigned char space[4096] __attribute__((aligned(8)));
    struct dm_ioctl *d=(void *)space;
    int control=open("/dev/mapper/control",O_RDWR|O_CLOEXEC);
    check(control>=0,"dm control");
    memset(space,0,sizeof(space)); d->version[0]=DM_VERSION_MAJOR; d->data_size=sizeof(space); d->data_start=sizeof(*d); strcpy(d->name,"tidefs-direct-probe");
    check(ioctl(control,DM_DEV_CREATE,d)==0,"dm create");
    memset(space,0,sizeof(space)); d->version[0]=DM_VERSION_MAJOR; d->data_size=sizeof(space); d->data_start=sizeof(*d); strcpy(d->name,"tidefs-direct-probe"); d->target_count=1;
    struct dm_target_spec *t=(void *)(space+sizeof(*d)); t->length=8; strcpy(t->target_type,"linear");
    struct stat s; check(fstat(dev,&s)==0,"dm underlying dev number");
    int len=snprintf((char *)(t+1),256,"%u:%u 0",major(s.st_rdev),minor(s.st_rdev)); check(len>0&&len<256,"dm target");
    t->next=(uint32_t)((sizeof(*t)+(unsigned)len+1+7)&~7u);
    errno=0; int rc=ioctl(control,DM_TABLE_LOAD,d); check(rc==-1,"dm internal open unexpectedly succeeded");
    // dm-linear translates the holder-open error to EINVAL after logging
    // its cause; preserve that serial evidence as well.
    check(errno==EINVAL||errno==EOPNOTSUPP,"dm internal holder errno"); printf("DIRECT-QA:refused dm-open errno=%d\n",errno);
    memset(space,0,sizeof(space)); d->version[0]=DM_VERSION_MAJOR; d->data_size=sizeof(space); d->data_start=sizeof(*d); strcpy(d->name,"tidefs-direct-probe");
    check(ioctl(control,DM_DEV_REMOVE,d)==0&&close(control)==0,"dm removal");
}
int main(void){
    const char *path="/dev/tidefs-cluster";
    int fd=open(path,O_RDWR|O_DIRECT|O_CLOEXEC); check(fd>=0,"direct open");
    uint64_t bytes=0; check(ioctl(fd,BLKGETSIZE64,&bytes)==0&&bytes==16384u*BS,"immutable size query");
    int alias_flags=O_RDONLY|O_CLOEXEC; struct stat st; check(fstat(fd,&st)==0,"device identity"); check(mknod("/dev/tfs-alias",S_IFBLK|0600,st.st_rdev)==0,"device alias");
    refused(open(path,alias_flags),"buffered-open"); refused(open("/dev/tfs-alias",alias_flags),"buffered-alias-open");
    int alias=open("/dev/tfs-alias",alias_flags|O_DIRECT); check(alias>=0,"direct alias"); check(pread(alias,page,BS,0)==BS&&page[0]==0&&close(alias)==0,"direct alias read");
    check(pread(fd,page,BS,0)==BS&&page[0]==0,"direct read");
    struct iovec vec[2]={{.iov_base=page,.iov_len=BS/2},{.iov_base=page+BS/2,.iov_len=BS/2}};
    check(preadv(fd,vec,2,0)==BS&&page[0]==0,"one direct block in two segments");
    void *unreadable=mmap(NULL,BS,PROT_NONE,MAP_PRIVATE|MAP_ANONYMOUS,-1,0);
    check(unreadable!=MAP_FAILED,"allocate inaccessible destination");
    memset(page,0x7f,BS); vec[1].iov_base=unreadable;
    check(preadv(fd,vec,2,0)==-1&&errno==EFAULT,"faulted direct read refuses whole block");
    for (unsigned i=0;i<BS;i++) check(page[i]==0x7f,"faulted direct read copied a prefix");
    check(pwritev(fd,vec,2,0)==-1&&errno==EFAULT,"faulted direct write refuses whole block");
    check(munmap(unreadable,BS)==0,"unmap inaccessible destination");
    check(pread(fd,page,BS,0)==BS&&page[0]==0,"faulted direct write preserved block");
    check(pread(fd,page,2*BS,0)==-1&&errno==EINVAL,"two blocks refused");
    check(pread(fd,page,BS,512)==-1&&errno==EINVAL,"unaligned refused");
    check(pread(fd,page,BS,(off_t)bytes)==-1&&errno==EINVAL,"frontier refused");
    int f2=dup(fd); check(f2>=0,"duplicate descriptor"); int flags=fcntl(fd,F_GETFL); check(flags>=0,"get flags");
    check(fcntl(f2,F_SETFL,flags&~O_DIRECT)==0,"clear shared O_DIRECT");
    refused(pread(fd,page,BS,0),"cleared-O_DIRECT-read"); refused(pwrite(fd,page,BS,0),"cleared-O_DIRECT-write"); refused(fdatasync(fd),"cleared-O_DIRECT-sync");
    check(fcntl(fd,F_SETFL,flags)==0&&close(f2)==0,"restore flags and close duplicate");
    check(mmap(NULL,BS,PROT_READ,MAP_PRIVATE,fd,0)==MAP_FAILED&&errno==EOPNOTSUPP,"mmap refused");
    int pipes[2];check(pipe(pipes)==0,"pipe"); refused(splice(fd,NULL,pipes[1],NULL,BS,0),"splice-read");
    check(write(pipes[1],page,BS)==BS,"fill pipe"); refused(splice(pipes[0],NULL,fd,NULL,BS,0),"splice-write");check(close(pipes[0])==0&&close(pipes[1])==0,"pipe close");
    refused(fallocate(fd,0,0,BS),"fallocate"); refused(ioctl(fd,BLKFLSBUF),"flush-cache-ioctl"); refused(ioctl(fd,BLKRRPART),"partition-ioctl");
    int loop=open("/dev/loop0",O_RDWR|O_CLOEXEC); check(loop>=0,"loop fd"); refused(ioctl(loop,LOOP_SET_FD,fd),"inherited-loop"); check(close(loop)==0,"loop close");
    mapper(fd);
    int sys=open("/sys/block/tidefs-cluster/queue/write_cache",O_WRONLY|O_CLOEXEC); check(sys>=0,"write_cache sysfs fd"); refused(write(sys,"write through",13),"write-cache-sysfs"); check(close(sys)==0,"sysfs close");
    // Reply-free negatives above may neither mutate the graph nor make
    // the direct writer unusable.
    memset(page,0xd4,BS); vec[1].iov_base=page+BS/2;
    check(pwritev(fd,vec,2,770*BS)==BS,"stable direct write in two segments");
    check(fdatasync(fd)==0,"ordered flush");
    memset(page,0,BS); check(pread(fd,page,BS,770*BS)==BS,"direct read after write");
    for (unsigned i=0;i<BS;i++) check(page[i]==0xd4,"new bytes");
    check(close(fd)==0,"direct close"); puts("NATIVE-ORIGIN exact"); return 0;
}

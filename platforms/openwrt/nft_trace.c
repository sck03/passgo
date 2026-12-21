#define _GNU_SOURCE
#include <dlfcn.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/netlink.h>
#include <pthread.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/socket.h>
#include <unistd.h>

/* Scoped to nft --check. Records trusted compiler requests, not observed policy. */
static int output=-1,failed=0;
static size_t total=0;
static pthread_mutex_t mutex=PTHREAD_MUTEX_INITIALIZER;
static ssize_t (*real_sendto)(int,const void*,size_t,int,const struct sockaddr*,socklen_t);
static ssize_t (*real_sendmsg)(int,const struct msghdr*,int);
static int write_all(const unsigned char *p,size_t length){
    while(length){ssize_t n=write(output,p,length);if(n<0&&errno==EINTR)continue;if(n<=0)return -1;p+=(size_t)n;length-=(size_t)n;}return 0;
}
__attribute__((constructor)) static void begin(void){
    real_sendto=dlsym(RTLD_NEXT,"sendto");real_sendmsg=dlsym(RTLD_NEXT,"sendmsg");
    const char *path=getenv("PASSGO_NFT_TRACE");
    if(!path)return;
    output=open(path,O_WRONLY|O_CREAT|O_EXCL|O_CLOEXEC|O_NOFOLLOW,0600);
    if(output<0){failed=1;return;}
    static const unsigned char magic[]={ 'P','G','N','T',0,1 };
    total=10; /* Magic and mandatory completion footer are part of the byte bound. */
    if(write_all(magic,sizeof(magic)))failed=1;
}
__attribute__((destructor)) static void finish(void){
    if(output>=0){unsigned char end[4]={0};if(!failed)(void)write_all(end,sizeof(end));close(output);}
}
static int capture(int fd,const unsigned char *p,size_t length){
    int protocol=0;socklen_t size=sizeof(protocol);
    if(getsockopt(fd,SOL_SOCKET,SO_PROTOCOL,&protocol,&size)||protocol!=NETLINK_NETFILTER)return 0;
    if(failed){errno=EIO;return -1;}if(output<0)return 0;
    pthread_mutex_lock(&mutex);
    int result=0;
    while(length){
        uint32_t len;if(length<16){result=-1;break;}memcpy(&len,p,4);
        if(len<16||len>length||len>65536||len+4u>2u*1024u*1024u-total){result=-1;break;}
        unsigned char header[4]={(unsigned char)(len>>24),(unsigned char)(len>>16),(unsigned char)(len>>8),(unsigned char)len};
        if(write_all(header,4)||write_all(p,len)){result=-1;break;}total+=len+4u;
        size_t aligned=(len+3u)&~3u;if(aligned>length){if(len!=length){result=-1;break;}aligned=length;}
        p+=aligned;length-=aligned;
    }
    if(result){failed=1;errno=EIO;}pthread_mutex_unlock(&mutex);return result;
}
ssize_t sendto(int fd,const void *data,size_t length,int flags,const struct sockaddr *peer,socklen_t size){
    if(!real_sendto){errno=ENOSYS;return -1;}
    if(capture(fd,data,length))return -1;
    return real_sendto(fd,data,length,flags,peer,size);
}
ssize_t sendmsg(int fd,const struct msghdr *message,int flags){
    if(!real_sendmsg){errno=ENOSYS;return -1;}
    int protocol=0;socklen_t size=sizeof(protocol);
    if(getsockopt(fd,SOL_SOCKET,SO_PROTOCOL,&protocol,&size)||protocol!=NETLINK_NETFILTER)return real_sendmsg(fd,message,flags);
    size_t length=0;
    if(message->msg_iovlen<=0||message->msg_iovlen>1024){errno=EMSGSIZE;return -1;}
    size_t count=(size_t)message->msg_iovlen;
    for(size_t i=0;i<count;++i){if(message->msg_iov[i].iov_len>2u*1024u*1024u-length){errno=EMSGSIZE;return -1;}length+=message->msg_iov[i].iov_len;}
    unsigned char *data=malloc(length?length:1);if(!data){errno=ENOMEM;return -1;}
    size_t offset=0;for(size_t i=0;i<count;++i){memcpy(data+offset,message->msg_iov[i].iov_base,message->msg_iov[i].iov_len);offset+=message->msg_iov[i].iov_len;}
    int result=capture(fd,data,length);free(data);if(result)return -1;
    return real_sendmsg(fd,message,flags);
}

#define _GNU_SOURCE
#define main network_program_main
#define recvmsg test_recvmsg
#define poll test_poll
#define sendto test_sendto
#define write test_write
#include "../platforms/openwrt/network.c"
#undef main
#undef recvmsg
#undef poll
#undef sendto
#undef write
#undef NDEBUG
#include <assert.h>
static int scenario=0,calls=0;
ssize_t test_sendto(int fd,const void *p,size_t n,int flags,const struct sockaddr *peer,socklen_t length){(void)fd;(void)p;(void)flags;(void)peer;(void)length;return (ssize_t)n;}
ssize_t test_write(int fd,const void *p,size_t n){(void)fd;(void)p;return (ssize_t)n;}
ssize_t test_recvmsg(int fd,struct msghdr *msg,int flags){
    (void)fd;(void)flags;
    if(calls++ && scenario!=5){errno=EAGAIN;return -1;}
    if(scenario==1){errno=ENOBUFS;return -1;}
    struct sockaddr_nl peer={.nl_family=AF_NETLINK,.nl_pid=scenario==4||scenario==13?1u:0u};memcpy(msg->msg_name,&peer,sizeof(peer));msg->msg_namelen=sizeof(peer);
    if(scenario>=10){
        if(scenario==11){errno=ENOBUFS;return -1;}
        unsigned char data[20]={0};struct nlmsghdr header={scenario==16?21u:20u,scenario>=17&&scenario<=19?NLMSG_ERROR:scenario==20?RTM_NEWROUTE:NLMSG_DONE,scenario==14?NLM_F_DUMP_INTR:0,scenario==15?8u:7u,scenario==21?124u:123u};memcpy(data,&header,16);
        int32_t error=scenario==17?INT32_MIN:scenario==18?1:scenario==19?-ENOENT:0;memcpy(data+16,&error,4);memcpy(msg->msg_iov[0].iov_base,data,20);msg->msg_flags=scenario==12?MSG_TRUNC:0;return 20;
    }
    unsigned char data[16]={0};uint32_t length=scenario==3?17:16;memcpy(data,&length,4);memcpy(msg->msg_iov[0].iov_base,data,16);
    msg->msg_flags=scenario==2?MSG_TRUNC:0;return 16;
}
int test_poll(struct pollfd *fds,nfds_t count,int timeout){(void)timeout;for(nfds_t i=0;i<count;++i)fds[i].revents=i==0?fds[i].events:0;return 1;}
int main(void){
    for(int i=0;i<6;++i){scenario=i;calls=0;epoch=0;pending_events=0;drain_events(4);assert(epoch==(i==5?257u:1u));assert(pending_events==(i==5?3:i?2:1));}
    route_query.fd=4;route_query.port=123;unsigned char link[16]={0};
    for(int i=10;i<=21;++i){scenario=i;calls=0;epoch=0;pending_events=0;int result=run_query(PG_LINK,7,link,sizeof(link),monotonic_ms()+3000);if(i==10)assert(!result);else{assert(result);assert(errno==(i==11?ENOBUFS:i==12||i==13?EMSGSIZE:i==14?EAGAIN:i==19?ENOENT:EPROTO));}}
    int protocol;uint16_t request,reply;bool single;unsigned char family;
    for(unsigned q=1;q<=12;++q){assert(!query_type(q,&protocol,&request,&reply,&single,&family));if(protocol==NETLINK_ROUTE)assert(request==RTM_GETLINK||request==RTM_GETROUTE||request==RTM_GETRULE);else assert((request&255)==NFT_MSG_GETGEN||(request&255)==NFT_MSG_GETTABLE||(request&255)==NFT_MSG_GETCHAIN||(request&255)==NFT_MSG_GETRULE||(request&255)==NFT_MSG_GETSET||(request&255)==NFT_MSG_GETSETELEM||(request&255)==NFT_MSG_GETOBJ);}
    assert(query_type(0,&protocol,&request,&reply,&single,&family));assert(query_type(13,&protocol,&request,&reply,&single,&family));
    unsigned char header[24]={0};pg_put16(header+6,12);pg_put32(header+8,UINT32_MAX);pg_put64(header+16,UINT64_MAX);assert(pg_u16(header+6)==12);assert(pg_u32(header+8)==UINT32_MAX);assert(pg_u64(header+16)==UINT64_MAX);
    puts("C Netlink event loss, truncation, forged sender, length and read-only query tests passed");return 0;
}

#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <linux/netfilter/nf_tables.h>
#include <linux/netfilter/nfnetlink.h>
#include <linux/netlink.h>
#include <linux/rtnetlink.h>
#include <poll.h>
#include <stdbool.h>
#include <stdio.h>
#include <string.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>
#include "network_protocol.h"

/* Read-only kernel transport. Rust owns every interpretation and policy check. */
#ifndef PASSGO_BUILD_LABEL
#define PASSGO_BUILD_LABEL "development"
#endif
struct pg_socket {int fd;uint32_t port;};
static struct pg_socket route_query={-1,0},nft_query={-1,0};
static int route_events=-1,nft_events=-1;
static uint64_t epoch=0;
static unsigned char pending_events=0;
static unsigned char message[PG_MESSAGE_LIMIT];
static int64_t monotonic_ms(void){struct timespec t;if(clock_gettime(CLOCK_MONOTONIC,&t)||t.tv_sec<0||t.tv_sec>INT64_MAX/1000)_exit(70);return (int64_t)t.tv_sec*1000+t.tv_nsec/1000000;}
static uint16_t native16(const unsigned char*p){uint16_t v;memcpy(&v,p,2);return v;}
static uint32_t native32(const unsigned char*p){uint32_t v;memcpy(&v,p,4);return v;}
static void change(bool lost){if(epoch==UINT64_MAX)_exit(70);++epoch;pending_events|=(unsigned char)(lost?2:1);}
static void drain_events(int fd){
    unsigned char data[PG_MESSAGE_LIMIT];
    for(unsigned packets=0;packets<256;++packets){
        struct sockaddr_nl peer={0};struct iovec io={data,sizeof(data)};
        struct msghdr msg={0};msg.msg_name=&peer;msg.msg_namelen=sizeof(peer);msg.msg_iov=&io;msg.msg_iovlen=1;
        ssize_t n=recvmsg(fd,&msg,MSG_DONTWAIT|MSG_TRUNC);
        if(n<0&&(errno==EAGAIN||errno==EWOULDBLOCK))return;
        if(n<0&&errno==EINTR)continue;
        if(n<0){change(true);return;}
        if(!n||n>(ssize_t)sizeof(data)||(msg.msg_flags&(MSG_TRUNC|MSG_CTRUNC))||msg.msg_namelen!=sizeof(peer)||peer.nl_pid||peer.nl_family!=AF_NETLINK){change(true);continue;}
        bool valid=true;size_t offset=0;
        while(offset<(size_t)n){
            if((size_t)n-offset<16){valid=false;break;}
            uint32_t len=native32(data+offset);
            if(len<16||len>(size_t)n-offset){valid=false;break;}
            size_t aligned=(len+3u)&~3u;
            if(aligned>(size_t)n-offset){if(len!=(size_t)n-offset){valid=false;break;}offset=(size_t)n;}else offset+=aligned;
        }
        change(!valid);
    }
    change(true); /* A storm cannot make us trust a partial event history. */
}
static int wait_fd(int fd,short events,int64_t deadline){
    for(;;){
        int64_t left=deadline-monotonic_ms();if(left<=0||left>3000){errno=ETIMEDOUT;return -1;}
        struct pollfd fds[3]={{fd,events,0},{route_events,POLLIN,0},{nft_events,POLLIN,0}};
        int result=poll(fds,3,(int)left);
        if(result<0&&errno==EINTR)continue;
        if(result<0)return -1;
        if(fds[1].revents&(POLLIN|POLLERR|POLLHUP))drain_events(route_events);
        if(fds[2].revents&(POLLIN|POLLERR|POLLHUP))drain_events(nft_events);
        if((fds[1].revents|fds[2].revents)&POLLNVAL){errno=EBADF;return -1;}
        if(fds[0].revents&events)return 0;
        if(fds[0].revents&(POLLERR|POLLHUP|POLLNVAL)){errno=EPIPE;return -1;}
    }
}
static int exact_io(int fd,unsigned char *data,size_t length,bool output,int64_t deadline){
    size_t done=0;
    while(done<length){
        if(wait_fd(fd,output?POLLOUT:POLLIN,deadline))return -1;
        ssize_t n=output?write(fd,data+done,length-done):read(fd,data+done,length-done);
        if(n<0&&(errno==EINTR||errno==EAGAIN))continue;
        if(n<=0){errno=EPIPE;return -1;}done+=(size_t)n;
    }
    return 0;
}
static int frame(unsigned kind,unsigned query,uint32_t sequence,const unsigned char *data,uint32_t length,int64_t deadline){
    if(length>PG_MESSAGE_LIMIT){errno=EMSGSIZE;return -1;}
    unsigned char header[PG_FRAME_SIZE]={0};memcpy(header,"PGNF",4);header[4]=1;header[5]=(unsigned char)kind;
    pg_put16(header+6,(uint16_t)query);pg_put32(header+8,sequence);pg_put32(header+12,length);pg_put64(header+16,epoch);
    if(exact_io(STDOUT_FILENO,header,sizeof(header),true,deadline))return -1;
    return length?exact_io(STDOUT_FILENO,(unsigned char*)data,length,true,deadline):0;
}
static struct pg_socket open_query(int protocol){
    struct pg_socket out={-1,0};out.fd=socket(AF_NETLINK,SOCK_RAW|SOCK_CLOEXEC|SOCK_NONBLOCK,protocol);
    if(out.fd<0)return out;
    struct sockaddr_nl local={.nl_family=AF_NETLINK};socklen_t size=sizeof(local);
    if(bind(out.fd,(struct sockaddr*)&local,sizeof(local))||getsockname(out.fd,(struct sockaddr*)&local,&size)||size!=sizeof(local)){close(out.fd);out.fd=-1;return out;}
    out.port=local.nl_pid;return out;
}
static int open_events(int protocol,const int *groups,size_t count){
    struct pg_socket socket=open_query(protocol);if(socket.fd<0)return -1;
    for(size_t i=0;i<count;++i)if(setsockopt(socket.fd,SOL_NETLINK,NETLINK_ADD_MEMBERSHIP,&groups[i],sizeof(groups[i]))){close(socket.fd);return -1;}
    return socket.fd;
}
static int query_type(unsigned q,int *protocol,uint16_t *request,uint16_t *reply,bool *single,unsigned char *family){
    *single=false;
    switch(q){
        case PG_LINK:*protocol=NETLINK_ROUTE;*request=RTM_GETLINK;*reply=RTM_NEWLINK;*family=AF_UNSPEC;break;
        case PG_ROUTE4:case PG_ROUTE6:*protocol=NETLINK_ROUTE;*request=RTM_GETROUTE;*reply=RTM_NEWROUTE;*family=(unsigned char)(q==PG_ROUTE4?AF_INET:AF_INET6);break;
        case PG_RULE4:case PG_RULE6:*protocol=NETLINK_ROUTE;*request=RTM_GETRULE;*reply=RTM_NEWRULE;*family=(unsigned char)(q==PG_RULE4?AF_INET:AF_INET6);break;
        default:
            *protocol=NETLINK_NETFILTER;*family=1;
            switch(q){
                case PG_NFT_GEN:*request=NFT_MSG_GETGEN;*reply=NFT_MSG_NEWGEN;*single=true;break;
                case PG_NFT_TABLE:*request=NFT_MSG_GETTABLE;*reply=NFT_MSG_NEWTABLE;break;
                case PG_NFT_CHAIN:*request=NFT_MSG_GETCHAIN;*reply=NFT_MSG_NEWCHAIN;break;
                case PG_NFT_RULE:*request=NFT_MSG_GETRULE;*reply=NFT_MSG_NEWRULE;break;
                case PG_NFT_SET:*request=NFT_MSG_GETSET;*reply=NFT_MSG_NEWSET;break;
                case PG_NFT_ELEMENT:*request=NFT_MSG_GETSETELEM;*reply=NFT_MSG_NEWSETELEM;break;
                case PG_NFT_OBJECT:*request=NFT_MSG_GETOBJ;*reply=NFT_MSG_NEWOBJ;break;
                default:errno=EINVAL;return -1;
            }
            *request|=(uint16_t)(NFNL_SUBSYS_NFTABLES<<8);*reply|=(uint16_t)(NFNL_SUBSYS_NFTABLES<<8);
    }
    return 0;
}
static int run_query(unsigned q,uint32_t seq,const unsigned char *payload,uint32_t length,int64_t deadline){
    int protocol;uint16_t request,reply;bool single;unsigned char family;
    if(query_type(q,&protocol,&request,&reply,&single,&family))return -1;
    uint32_t minimum=q==PG_LINK?16u:q<=PG_RULE6?12u:4u;
    if(length<minimum||length>PG_REQUEST_LIMIT||payload[0]!=family||(protocol==NETLINK_NETFILTER&&(payload[1]||payload[2]||payload[3]))){errno=EINVAL;return -1;}
    struct pg_socket *socket=protocol==NETLINK_ROUTE?&route_query:&nft_query;
    unsigned char data[PG_REQUEST_LIMIT+16];struct nlmsghdr header={length+16,request,(uint16_t)(NLM_F_REQUEST|(single?0:NLM_F_DUMP)),seq,socket->port};
    memcpy(data,&header,16);memcpy(data+16,payload,length);
    struct sockaddr_nl kernel={.nl_family=AF_NETLINK};
    for(;;){
        ssize_t n=sendto(socket->fd,data,length+16,0,(struct sockaddr*)&kernel,sizeof(kernel));
        if(n==(ssize_t)(length+16))break;
        if(n<0&&errno==EINTR)continue;
        if(n<0&&errno==EAGAIN&&!wait_fd(socket->fd,POLLOUT,deadline))continue;
        return -1;
    }
    size_t total=0;
    for(;;){
        if(wait_fd(socket->fd,POLLIN,deadline))return -1;
        struct sockaddr_nl peer={0};struct iovec io={message,sizeof(message)};struct msghdr msg={0};msg.msg_name=&peer;msg.msg_namelen=sizeof(peer);msg.msg_iov=&io;msg.msg_iovlen=1;
        ssize_t n=recvmsg(socket->fd,&msg,MSG_TRUNC);
        if(n<0&&(errno==EINTR||errno==EAGAIN))continue;
        if(n<0){if(errno==ENOBUFS)change(true);return -1;}
        if(!n||n>(ssize_t)PG_MESSAGE_LIMIT||(msg.msg_flags&(MSG_TRUNC|MSG_CTRUNC))||msg.msg_namelen!=sizeof(peer)||peer.nl_pid||peer.nl_family!=AF_NETLINK||(size_t)n>PG_QUERY_LIMIT-total){change(true);errno=EMSGSIZE;return -1;}
        total+=(size_t)n;size_t offset=0;
        while(offset<(size_t)n){
            if((size_t)n-offset<16){errno=EPROTO;return -1;}
            const unsigned char *p=message+offset;uint32_t len=native32(p),id=native32(p+12);uint16_t kind=native16(p+4),flags=native16(p+6);
            if(len<16||len>(size_t)n-offset||native32(p+8)!=seq||(id&&id!=socket->port)){errno=EPROTO;return -1;}
            if(flags&NLM_F_DUMP_INTR){change(true);errno=EAGAIN;return -1;}
            if(kind==NLMSG_ERROR||kind==NLMSG_DONE){
                if(kind==NLMSG_ERROR&&len<20){errno=EPROTO;return -1;}
                if(len>=20){int32_t error=(int32_t)native32(p+16);if(error>0||error<-4095){errno=EPROTO;return -1;}if(error){errno=-error;return -1;}}
                if(kind==NLMSG_DONE){drain_events(route_events);drain_events(nft_events);return frame(PG_DONE,q,seq,NULL,0,deadline);}
            }else{
                if(kind!=reply){errno=EPROTO;return -1;}
                if(frame(PG_DATA,q,seq,p+16,len-16,deadline))return -1;
                if(single){drain_events(route_events);drain_events(nft_events);return frame(PG_DONE,q,seq,NULL,0,deadline);}
            }
            size_t aligned=(len+3u)&~3u;
            if(aligned>(size_t)n-offset){if(len!=(size_t)n-offset){errno=EPROTO;return -1;}offset=(size_t)n;}else offset+=aligned;
        }
    }
}
int main(int argc,char **argv){
    if(argc==2&&!strcmp(argv[1],"--version")){puts("passgo-network " PASSGO_BUILD_LABEL);return 0;}
    if(argc!=2||strcmp(argv[1],"--serve"))return 64;
    route_query=open_query(NETLINK_ROUTE);nft_query=open_query(NETLINK_NETFILTER);
    int route_groups[]={RTNLGRP_LINK,RTNLGRP_IPV4_IFADDR,RTNLGRP_IPV6_IFADDR,RTNLGRP_IPV4_ROUTE,RTNLGRP_IPV6_ROUTE,RTNLGRP_IPV4_RULE,RTNLGRP_IPV6_RULE};
    int nft_groups[]={NFNLGRP_NFTABLES};
    route_events=open_events(NETLINK_ROUTE,route_groups,sizeof(route_groups)/sizeof(route_groups[0]));nft_events=open_events(NETLINK_NETFILTER,nft_groups,1);
    if(route_query.fd<0||nft_query.fd<0||route_events<0||nft_events<0)return 70;
    if(fcntl(STDIN_FILENO,F_SETFL,fcntl(STDIN_FILENO,F_GETFL)|O_NONBLOCK)||fcntl(STDOUT_FILENO,F_SETFL,fcntl(STDOUT_FILENO,F_GETFL)|O_NONBLOCK))return 70;
    if(frame(PG_READY,0,0,NULL,0,monotonic_ms()+3000))return 70;
    uint32_t previous=0;
    for(;;){
        if(pending_events){unsigned char flags=pending_events;pending_events=0;if(frame(PG_EVENT,0,0,&flags,1,monotonic_ms()+3000))return 70;}
        struct pollfd fds[3]={{STDIN_FILENO,POLLIN,0},{route_events,POLLIN,0},{nft_events,POLLIN,0}};
        int result=poll(fds,3,-1);if(result<0&&errno==EINTR)continue;if(result<0)return 70;
        if(fds[1].revents&(POLLIN|POLLERR|POLLHUP))drain_events(route_events);
        if(fds[2].revents&(POLLIN|POLLERR|POLLHUP))drain_events(nft_events);
        if((fds[1].revents|fds[2].revents)&POLLNVAL)return 70;
        if((fds[0].revents&(POLLHUP|POLLERR|POLLNVAL))&&!(fds[0].revents&POLLIN))return 0;
        if(!(fds[0].revents&POLLIN))continue;
        unsigned char header[PG_FRAME_SIZE],payload[PG_REQUEST_LIMIT];int64_t deadline=monotonic_ms()+3000;
        if(exact_io(STDIN_FILENO,header,sizeof(header),false,deadline))return 70;
        unsigned q=pg_u16(header+6);uint32_t seq=pg_u32(header+8),length=pg_u32(header+12);
        if(memcmp(header,"PGNF",4)||header[4]!=1||header[5]!=PG_REQUEST||length>PG_REQUEST_LIMIT||pg_u64(header+16)||!seq||seq!=previous+1||previous==UINT32_MAX)return 70;
        previous=seq;if(length&&exact_io(STDIN_FILENO,payload,length,false,deadline))return 70;
        if(run_query(q,seq,payload,length,deadline)){
            unsigned char error[4];pg_put32(error,(uint32_t)errno);
            if(frame(PG_ERROR,q,seq,error,sizeof(error),monotonic_ms()+3000))return 70;
            /* Discarding a partial dump requires a fresh socket, not stale replies. */
            close(route_query.fd);close(nft_query.fd);route_query=open_query(NETLINK_ROUTE);nft_query=open_query(NETLINK_NETFILTER);
            if(route_query.fd<0||nft_query.fd<0)return 70;
        }
    }
}

#ifndef PASSGO_NETWORK_PROTOCOL_H
#define PASSGO_NETWORK_PROTOCOL_H
#include <stdint.h>
#define PG_FRAME_SIZE 24u
#define PG_MESSAGE_LIMIT 65536u
#define PG_REQUEST_LIMIT 4096u
#define PG_QUERY_LIMIT (1024u * 1024u)
enum pg_frame_kind { PG_READY=0, PG_REQUEST=1, PG_DATA=2, PG_DONE=3, PG_EVENT=4, PG_ERROR=5 };
enum pg_query { PG_LINK=1, PG_ROUTE4, PG_ROUTE6, PG_RULE4, PG_RULE6, PG_NFT_GEN, PG_NFT_TABLE, PG_NFT_CHAIN, PG_NFT_RULE, PG_NFT_SET, PG_NFT_ELEMENT, PG_NFT_OBJECT };
static uint16_t pg_u16(const unsigned char *p) { return (uint16_t)((uint16_t)p[0]<<8|p[1]); }
static uint32_t pg_u32(const unsigned char *p) { return (uint32_t)p[0]<<24|(uint32_t)p[1]<<16|(uint32_t)p[2]<<8|p[3]; }
static uint64_t pg_u64(const unsigned char *p) { return (uint64_t)pg_u32(p)<<32|pg_u32(p+4); }
static void pg_put16(unsigned char *p,uint16_t v){p[0]=(unsigned char)(v>>8);p[1]=(unsigned char)v;}
static void pg_put32(unsigned char *p,uint32_t v){p[0]=(unsigned char)(v>>24);p[1]=(unsigned char)(v>>16);p[2]=(unsigned char)(v>>8);p[3]=(unsigned char)v;}
static void pg_put64(unsigned char *p,uint64_t v){pg_put32(p,(uint32_t)(v>>32));pg_put32(p+4,(uint32_t)v);}
#endif

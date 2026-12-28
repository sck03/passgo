#![allow(clippy::unwrap_used)]
#[path = "../../core/tests/support/mod.rs"]
mod support;
use etherparse::PacketBuilder;
use passgo_net::packet_port;
use passgo_protocol::Protocol;
use passgo_transport::Carrier;
use std::time::Duration;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
};
use tokio_util::sync::CancellationToken;

fn packet(port: u16, sequence: u32, acknowledgement: u32, data: &[u8], fin: bool) -> Vec<u8> {
    let builder = PacketBuilder::ipv4([10, 0, 0, 2], [127, 0, 0, 1], 64)
        .tcp(42000, port, sequence, 65535)
        .ack(acknowledgement);
    let mut bytes = Vec::new();
    if fin {
        builder.fin().write(&mut bytes, data).unwrap();
    } else {
        builder.write(&mut bytes, data).unwrap();
    }
    bytes
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remote_half_close_does_not_block_tun_upload_before_local_fin() {
    tokio::time::timeout(Duration::from_secs(45),async {
        let fixture=support::Fixture::new(false).await;
        for carrier in [Carrier::H2,Carrier::H3] {
            for protocol in Protocol::ALL {
                let client=fixture.client(protocol,carrier);
                let target=TcpListener::bind("127.0.0.1:0").await.unwrap();
                let target_port=target.local_addr().unwrap().port();
                let upload=vec![42;32768];let expected=upload.clone();
                let (received,wait)=tokio::sync::oneshot::channel();
                let peer=tokio::spawn(async move {
                    let (mut socket,_)=target.accept().await.unwrap();
                    let mut first=[0;5];socket.read_exact(&mut first).await.unwrap();assert_eq!(&first,b"first");
                    socket.write_all(b"ready").await.unwrap();socket.shutdown().await.unwrap();
                    let mut actual=vec![0;expected.len()];socket.read_exact(&mut actual).await.unwrap();assert_eq!(actual,expected);
                    received.send(()).unwrap();
                    assert_eq!(socket.read(&mut first).await.unwrap(),0);
                });
                let (mut port,runner)=packet_port(client.clone(), 1500).unwrap();let cancel=CancellationToken::new();
                let task=tokio::spawn(runner.run(false,cancel.clone()));
                let mut syn=Vec::new();PacketBuilder::ipv4([10,0,0,2],[127,0,0,1],64).tcp(42000,target_port,100,65535).syn().write(&mut syn,&[]).unwrap();
                port.input.send(syn).await.unwrap();
                let synack=loop {let p=port.output.recv().await.unwrap();if p[33]&0x12==0x12 {break p}};
                let mut remote=u32::from_be_bytes(synack[24..28].try_into().unwrap()).wrapping_add(1);
                let mut local=106u32;
                port.input.send(packet(target_port,101,remote,b"first",false)).await.unwrap();
                let mut response=Vec::new();
                loop {
                    let p=port.output.recv().await.unwrap();let sequence=u32::from_be_bytes(p[24..28].try_into().unwrap());
                    let start=20+(p[32]>>4) as usize*4;let fin=p[33]&1!=0;
                    if sequence==remote {response.extend_from_slice(&p[start..]);remote=remote.wrapping_add((p.len()-start) as u32+u32::from(fin));}
                    port.input.send(packet(target_port,local,remote,&[],false)).await.unwrap();
                    if fin {break}
                }
                assert_eq!(response,b"ready");
                for chunk in upload.chunks(1000) {
                    port.input.send(packet(target_port,local,remote,chunk,false)).await.unwrap();local=local.wrapping_add(chunk.len() as u32);
                }
                tokio::time::timeout(Duration::from_secs(3),wait).await.expect("upload must progress while local write half is open").unwrap();
                port.input.send(packet(target_port,local,remote,&[],true)).await.unwrap();
                // Keep draining the actual packet output until the target sees EOF.
                tokio::pin!(peer);
                loop {tokio::select! {done=&mut peer=>{done.unwrap();break},p=port.output.recv()=>{assert!(p.is_some());}}}
                cancel.cancel();task.await.unwrap().unwrap();client.cancellation().cancel();
            }
        }
        fixture.server.shutdown().await;
    }).await.unwrap();
}

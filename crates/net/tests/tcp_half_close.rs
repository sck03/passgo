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
    packet_with_window(port, sequence, acknowledgement, data, fin, 65535)
}

fn packet_with_window(
    port: u16,
    sequence: u32,
    acknowledgement: u32,
    data: &[u8],
    fin: bool,
    window: u16,
) -> Vec<u8> {
    let builder = PacketBuilder::ipv4([10, 0, 0, 2], [127, 0, 0, 1], 64)
        .tcp(42000, port, sequence, window)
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
async fn zero_receive_window_and_remote_fin_preserve_reverse_tun_progress() {
    tokio::time::timeout(Duration::from_secs(45), async {
        let fixture = support::Fixture::new(false).await;
        for carrier in [Carrier::H2, Carrier::H3] {
            for protocol in Protocol::ALL {
                let mut config = fixture.config(protocol, carrier);
                config.resources.window_bytes = 8192;
                let token = fixture.token.clone();
                let client = passgo_core::client::Client::with_credentials(
                    config,
                    std::sync::Arc::new(move |_| Some(token.clone())),
                )
                .unwrap();
                let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let target_port = target.local_addr().unwrap().port();
                // The explicit test ring is 8192 bytes and its handoff is 2048.
                // This tail leaves bytes in the handoff when shutdown starts.
                let download = vec![91; 9216];
                let expected = download.clone();
                let upload = vec![42; 32768];
                let expected_upload = upload.clone();
                let (uploaded, wait) = tokio::sync::oneshot::channel();
                let peer = tokio::spawn(async move {
                    let (mut socket, _) = target.accept().await.unwrap();
                    socket.write_all(&download).await.unwrap();
                    socket.shutdown().await.unwrap();
                    let mut actual = vec![0; expected_upload.len()];
                    socket.read_exact(&mut actual).await.unwrap();
                    assert_eq!(actual, expected_upload);
                    uploaded.send(()).unwrap();
                    assert_eq!(
                        socket.read_u8().await.unwrap_err().kind(),
                        std::io::ErrorKind::UnexpectedEof
                    );
                });
                let (mut port, runner) = packet_port(client.clone(), 1500).unwrap();
                let cancel = CancellationToken::new();
                let task = tokio::spawn(runner.run(false, cancel.clone()));
                let mut syn = Vec::new();
                PacketBuilder::ipv4([10, 0, 0, 2], [127, 0, 0, 1], 64)
                    .tcp(42000, target_port, 100, 0)
                    .syn()
                    .write(&mut syn, &[])
                    .unwrap();
                port.input.send(syn).await.unwrap();
                let mut remote = loop {
                    let p = port.output.recv().await.unwrap();
                    if p[33] & 0x12 == 0x12 {
                        break u32::from_be_bytes(p[24..28].try_into().unwrap()).wrapping_add(1);
                    }
                };
                let mut local = 101;
                port.input
                    .send(packet_with_window(
                        target_port,
                        local,
                        remote,
                        &[],
                        false,
                        0,
                    ))
                    .await
                    .unwrap();
                tokio::time::timeout(Duration::from_secs(3), async {
                    loop {
                        if client
                            .snapshot()
                            .flows
                            .iter()
                            .any(|f| f.application_download_bytes >= expected.len() as u64)
                        {
                            break;
                        }
                        tokio::task::yield_now().await;
                    }
                })
                .await
                .expect("tail must reach the virtual socket while the peer window is zero");
                // Let the following remote FIN reach the driver while shutdown
                // is backpressured; the peer still refuses all download bytes.
                tokio::time::sleep(Duration::from_millis(50)).await;
                tokio::time::timeout(Duration::from_secs(5), async {
                    for chunk in upload.chunks(1000) {
                        port.input
                            .send(packet_with_window(
                                target_port,
                                local,
                                remote,
                                chunk,
                                false,
                                0,
                            ))
                            .await
                            .unwrap();
                        local = local.wrapping_add(chunk.len() as u32);
                        loop {
                            let p = port.output.recv().await.unwrap();
                            assert_eq!(p[33] & 4, 0);
                            if u32::from_be_bytes(p[28..32].try_into().unwrap()) == local {
                                break;
                            }
                        }
                    }
                })
                .await
                .expect("upload acknowledgements must advance under download backpressure");
                let progress = async {
                    tokio::pin!(wait);
                    loop {
                        tokio::select! {
                            done = &mut wait => { done.unwrap(); break; },
                            packet = port.output.recv() => { assert!(packet.is_some()); },
                        }
                    }
                };
                tokio::time::timeout(Duration::from_secs(3), progress)
                    .await
                    .expect("reverse upload must progress before the download window reopens");
                port.input
                    .send(packet(target_port, local, remote, &[], true))
                    .await
                    .unwrap();
                local = local.wrapping_add(1);
                let mut received = Vec::new();
                loop {
                    let p = port.output.recv().await.unwrap();
                    assert_eq!(p[33] & 4, 0);
                    let start = 20 + (p[32] >> 4) as usize * 4;
                    let fin = p[33] & 1 != 0;
                    if u32::from_be_bytes(p[24..28].try_into().unwrap()) == remote {
                        received.extend_from_slice(&p[start..]);
                        remote = remote.wrapping_add((p.len() - start) as u32 + u32::from(fin));
                    }
                    port.input
                        .send(packet(target_port, local, remote, &[], false))
                        .await
                        .unwrap();
                    if fin {
                        break;
                    }
                }
                assert_eq!(received, expected);
                peer.await.unwrap();
                cancel.cancel();
                task.await.unwrap().unwrap();
                client.cancellation().cancel();
            }
        }
        fixture.server.shutdown().await;
    })
    .await
    .unwrap();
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

use super::*;
use std::{collections::HashMap, net::SocketAddr};
type Flow = (SocketAddr, SocketAddr);
pub async fn forward(
    socket: netstack_smoltcp::UdpSocket,
    client: Arc<Client>,
    hijack_dns: bool,
) -> io::Result<()> {
    let (mut input, mut output) = socket.split();
    let (replies, mut packets) = mpsc::channel::<(Vec<u8>, SocketAddr, SocketAddr)>(64);
    let mut flows: HashMap<Flow, mpsc::Sender<Bytes>> = HashMap::new();
    let mut tasks = tokio::task::JoinSet::new();
    let dns_slots = Arc::new(Semaphore::new(16));
    loop {
        tokio::select! {
            Some(_)=tasks.join_next(),if !tasks.is_empty()=>{},
            Some(packet)=packets.recv()=>{output.send(packet).await?;},
            packet=input.next()=>{
                let Some((data,source,target))=packet else{return Ok(())};
                if hijack_dns&&target.port()==53{
                    let Ok(permit)=dns_slots.clone().try_acquire_owned()else{continue};let c=client.clone();let tx=replies.clone();
                    tasks.spawn(async move{let _permit=permit;if let Ok(answer)=dns::resolve_query(c,data.into(),false).await{let _=tx.try_send((answer.to_vec(),target,source));}});continue;
                }
                flows.retain(|_,sender|!sender.is_closed());let key=(source,target);
                if !flows.contains_key(&key) {
                    if flows.len()>=32{continue;}
                    let(tx,mut rx)=mpsc::channel::<Bytes>(8);flows.insert(key,tx);let c=client.clone();let reply=replies.clone();
                    let options=FlowOptions::udp(false).packet_size(data.len());
                    tasks.spawn(async move{
                        let Ok(target_addr)=Target::new(target.ip().to_string(),target.port())else{return};
                        let Ok(mut tunnel)=c.open_udp(target_addr,options).await else{return};
                        loop {tokio::select!{
                            packet=rx.recv()=>{let Some(packet)=packet else{break};if tunnel.send(packet).await.is_err(){break;}},
                            answer=tunnel.recv()=>{let Ok(answer)=answer else{break};let _=reply.try_send((answer.to_vec(),target,source));},
                            _=tokio::time::sleep(Duration::from_secs(120))=>break,
                        }}
                        tunnel.close().await;
                    });
                }
                if let Some(tx)=flows.get(&key){let _=tx.try_send(data.into());}
            }
        }
    }
}

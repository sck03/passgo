//! Local packet batching only; routing and delivery semantics remain in core.
use super::*;
const PACKETS: usize = 16;
const MAX_PACKET: usize = 9000;

fn ranges(raw: &[u8], mtu: usize) -> Option<Vec<std::ops::Range<usize>>> {
    let mut packets = Vec::with_capacity(PACKETS);
    let mut offset = 0;
    while offset < raw.len() {
        let header = raw.get(offset..offset + 2)?;
        let size = u16::from_be_bytes([header[0], header[1]]) as usize;
        offset += 2;
        if size == 0 || size > mtu || packets.len() == PACKETS {
            return None;
        }
        let end = offset.checked_add(size)?;
        raw.get(offset..end)?;
        packets.push(offset..end);
        offset = end;
    }
    Some(packets)
}

/// Length-prefixed local packets, at most 16 and 64 KiB. Validate the complete
/// batch before admission. Queue pressure drops packets with core counters;
/// returning the consumed length never permits replay of an accepted prefix.
/// # Safety
/// data must be readable for len bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pg_input_batch(id: u64, data: *const u8, len: usize) -> isize {
    guarded(|| {
        let Some(e) = engine(id) else {
            return ERROR;
        };
        if e.cancel.is_cancelled() {
            return ERROR;
        }
        let Some(raw) = (unsafe { bytes(data, len, MAX_MESSAGE) }) else {
            return ERROR;
        };
        let Some(packets) = ranges(raw, e.mtu) else {
            return ERROR;
        };
        for packet in packets {
            e.client
                .enqueue_ingress(&e.input, packet.len(), raw[packet].to_vec());
        }
        len as isize
    })
}

async fn receive(receiver: &mut passgo_net::PacketOutput, out: &mut [u8]) -> isize {
    let Some(packet) = receiver.recv().await else {
        return ERROR;
    };
    encode(packet, || receiver.try_recv().ok(), out)
}

fn encode(mut packet: Vec<u8>, mut next: impl FnMut() -> Option<Vec<u8>>, out: &mut [u8]) -> isize {
    let mut offset = 0;
    for index in 0..PACKETS {
        if packet.is_empty() || packet.len() > MAX_PACKET {
            return ERROR;
        }
        let end = offset + 2 + packet.len();
        if end > out.len() {
            return TOO_SMALL;
        }
        out[offset..offset + 2].copy_from_slice(&(packet.len() as u16).to_be_bytes());
        out[offset + 2..end].copy_from_slice(&packet);
        offset = end;
        // Leave the next queued packet untouched unless its maximum size fits.
        if index + 1 == PACKETS || out.len() - offset < MAX_PACKET + 2 {
            break;
        }
        match next() {
            Some(next) => packet = next,
            None => break,
        }
    }
    offset as isize
}

/// Returns framed bytes, 0 after 250 ms idle, or an error. No new packet tasks.
/// # Safety
/// out must be writable for capacity bytes; input and output must not overlap.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn pg_output_batch(id: u64, out: *mut u8, capacity: usize) -> isize {
    guarded(|| {
        let Some(e) = engine(id) else {
            return ERROR;
        };
        if out.is_null() || !(MAX_PACKET + 2..=MAX_MESSAGE).contains(&capacity) {
            return TOO_SMALL;
        }
        let output = unsafe { std::slice::from_raw_parts_mut(out, capacity) };
        e.runtime.block_on(async {
            tokio::select! { biased;
                _ = e.cancel.cancelled() => ERROR,
                result = async { receive(&mut *e.output.lock().await, output).await } => result,
                _ = tokio::time::sleep(Duration::from_millis(250)) => 0,
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn batches_preserve_packet_boundaries_and_never_consume_a_seventeenth_packet() {
        let (tx, mut rx) = mpsc::channel(32);
        for i in 0..17 {
            tx.try_send(vec![i; 128]).expect("packet");
        }
        let mut out = vec![0; MAX_MESSAGE];
        let first = rx.recv().await.expect("first packet");
        let size = encode(first, || rx.try_recv().ok(), &mut out) as usize;
        let packets = ranges(&out[..size], MAX_PACKET).expect("batch");
        assert_eq!(packets.len(), 16);
        for (i, range) in packets.into_iter().enumerate() {
            assert_eq!(out[range], vec![i as u8; 128]);
        }
        assert_eq!(rx.try_recv().expect("remaining packet"), vec![16; 128]);
        assert!(ranges(&[0, 2, 1], 1280).is_none());
        assert!(ranges(&[0, 0], 1280).is_none());
        assert!(ranges(&[0, 2, 1, 2], 1).is_none());
    }
    #[tokio::test]
    async fn output_space_keeps_the_next_packet_queued() {
        let (tx, mut rx) = mpsc::channel(2);
        tx.try_send(vec![1; MAX_PACKET]).expect("first");
        tx.try_send(vec![2; MAX_PACKET]).expect("second");
        let mut out = vec![0; MAX_PACKET + 2];
        let first = rx.recv().await.expect("first packet");
        assert_eq!(
            encode(first, || rx.try_recv().ok(), &mut out),
            out.len() as isize
        );
        assert_eq!(rx.len(), 1);
    }
}

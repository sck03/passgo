//! Local CPU comparison of non-resumable send accounting; no sockets or runtime.
use passgo_protocol::{WINDOW, anchor::ReplayBuffer};
use std::{hint::black_box, time::Instant};
fn main() {
    let data = [7; 16384];
    for round in 0..6 {
        for retained in if round % 2 == 0 {
            [true, false]
        } else {
            [false, true]
        } {
            let mut sender = ReplayBuffer::new(WINDOW);
            let started = Instant::now();
            for _ in 0..100000 {
                if retained {
                    sender.append(black_box(&data)).expect("bounded append");
                    sender
                        .acknowledge(sender.next, false)
                        .expect("discard after send");
                } else {
                    sender
                        .append_unretained(black_box(data.len()))
                        .expect("credit-controlled cursor");
                }
                black_box(&sender);
            }
            println!(
                "{{\"round\":{round},\"retained\":{retained},\"input_bytes\":{},\"elapsed_ns\":{},\"scope\":\"local send accounting only; not end-to-end or WAN\"}}",
                sender.next,
                started.elapsed().as_nanos()
            );
        }
    }
}

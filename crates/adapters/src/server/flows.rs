use super::LeaseCommand;
use crate::{
    Error, Result,
    budget::Budget,
    session::{
        self, Link, Negotiated,
        tcp::TcpState,
        udp::{Packets, UdpIo, UdpState},
    },
};
use bytes::Bytes;
use passgo_protocol::{
    Error as Reject, Mode, Protocol,
    anchor::{Ownership, Phase},
    wire::{Frame, Value as V},
};
use passgo_runtime::io::{Datagram, EgressPolicy, TcpSocket};
use std::{sync::Arc, time::Duration};
use tokio::{sync::mpsc, time::Instant};
pub enum Socket {
    Tcp(TcpSocket),
    Udp(Datagram),
}
pub struct ForwardFailure {
    pub error: Error,
    pub reset: Option<(Instant, Box<Link>)>,
}

fn reject(
    link: &mut Option<Link>,
    error: Error,
    reset: &mut Option<(Instant, Box<Link>)>,
) -> Result<()> {
    *reset = link.take().map(|link| (Instant::now(), Box::new(link)));
    Err(error)
}

pub async fn run(
    socket: Socket,
    link: Link,
    commands: mpsc::Receiver<LeaseCommand>,
    policy: Arc<dyn EgressPolicy>,
    permit: &crate::resources::Permit,
    idle: Duration,
) -> std::result::Result<(), ForwardFailure> {
    let mut reset = None;
    let result = match socket {
        Socket::Tcp(socket) => tcp(socket, link, commands, policy, permit, &mut reset).await,
        Socket::Udp(socket) => udp(socket, link, commands, policy, permit, idle, &mut reset).await,
    };
    result.map_err(|error| ForwardFailure { error, reset })
}
fn lost(e: &Error) -> bool {
    matches!(e, Error::Transport(error) if error.is_connection_lost())
}
fn detach(
    owner: &mut Ownership,
    permit: &crate::resources::Permit,
    link: &mut Option<Link>,
) -> Instant {
    owner.detach();
    permit.detached();
    *link = None;
    Instant::now() + Duration::from_secs(15)
}
async fn status(
    stream: passgo_transport::Stream,
    owner: &Ownership,
    budget: &Budget,
    n: &Negotiated,
) {
    let state = if owner.phase == Phase::Attached {
        "attached"
    } else {
        "detached"
    };
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        session::send_control(
            &stream,
            budget,
            n.budget_owner.clone(),
            &Frame::new(
                Protocol::Anchor,
                "STATE",
                vec![
                    V::U(passgo_protocol::WIRE_VERSION),
                    V::U(owner.epoch),
                    V::from(state),
                ],
            ),
        )
        .await?;
        stream.finish().await?;
        Result::<()>::Ok(())
    })
    .await;
}
// The arguments form an atomic lease transition; none are independently mutable by another actor.
#[allow(clippy::too_many_arguments)]
async fn attach(
    stream: passgo_transport::Stream,
    frame: Frame,
    n: &mut Negotiated,
    budget: Arc<Budget>,
    owner: &mut Ownership,
    tx: Option<&passgo_protocol::anchor::ReplayBuffer>,
    rx_cursor: u64,
    rx_fin: Option<u64>,
) -> Result<(Link, u64, Option<u64>)> {
    let validation = (|| -> Result<_> {
        if frame.uint(0)? != passgo_protocol::WIRE_VERSION {
            return Err(Reject::Version.into());
        }
        let expected = frame.uint(2)?;
        let attempt: [u8; 16] = frame
            .data(3)?
            .as_ref()
            .try_into()
            .map_err(|_| Reject::Protocol)?;
        let cursor = frame.uint(4)?;
        let fin = frame.get(5)?.opt_u()?;
        if let Some(tx) = tx {
            tx.validate_resume(cursor, fin)?;
        } else if cursor != 0 || fin.is_some() {
            return Err(Reject::Offset.into());
        }
        let modes = frame
            .get(6)?
            .a()?
            .iter()
            .map(|v| Mode::parse(v.t()?))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        if modes
            .iter()
            .enumerate()
            .any(|(i, m)| !n.allowed.contains(m) || modes[..i].contains(m))
        {
            return Err(Reject::ModeUnavailable.into());
        }
        let mode = modes
            .iter()
            .copied()
            .find(|m| *m != Mode::NativeDgram || stream.native_limit() > 256)
            .ok_or(Reject::ModeUnavailable)?;
        let epoch = owner.attach(expected, attempt)?;
        Ok((cursor, fin, mode, epoch, modes))
    })();
    let (cursor, fin, mode, epoch, modes) = match validation {
        Ok(v) => v,
        Err(e) => {
            let _ = tokio::time::timeout(Duration::from_secs(5), async {
                session::send_control(
                    &stream,
                    &budget,
                    n.budget_owner.clone(),
                    &Frame::failure(Protocol::Anchor, session::reason(&e)),
                )
                .await?;
                stream.finish().await?;
                Result::<()>::Ok(())
            })
            .await;
            return Err(e);
        }
    };
    // Persist narrowed modes even if ATTACHED is lost after ownership transfers.
    n.mode = mode;
    n.epoch = epoch;
    n.allowed = modes;
    if mode == Mode::NativeDgram {
        n.max_packet = n
            .max_packet
            .min(session::native_payload(stream.native_limit()));
    }
    let link = Link {
        stream,
        n: n.clone(),
        budget,
        network_generation: 0,
        budget_wait_micros: Default::default(),
    };
    link.budget.activate_datagrams(&link.stream);
    tokio::time::timeout(
        Duration::from_secs(5),
        link.send(&Frame::new(
            Protocol::Anchor,
            "ATTACHED",
            vec![
                V::U(passgo_protocol::WIRE_VERSION),
                V::U(epoch),
                V::U(rx_cursor),
                rx_fin.map_or(V::Null, V::U),
                V::from(mode.text()),
            ],
        )),
    )
    .await
    .map_err(|_| passgo_transport::Error::Timeout)??;
    Ok((link, cursor, fin))
}
async fn tcp(
    socket: TcpSocket,
    first: Link,
    mut commands: mpsc::Receiver<LeaseCommand>,
    policy: Arc<dyn EgressPolicy>,
    permit: &crate::resources::Permit,
    reset: &mut Option<(Instant, Box<Link>)>,
) -> Result<()> {
    let peer = socket.peer.ip();
    let mut state = TcpState::target(socket, &first)?;
    let mut n = first.n.clone();
    let budget = first.budget.clone();
    let mut owner = Ownership::default();
    let mut link = Some(first);
    let mut deadline = Instant::now() + Duration::from_secs(15);
    let mut changes = policy.subscribe();
    // The target may send a greeting immediately. Do not let its ordered
    // bytes/FIN straddle two independently scheduled HTTP requests. A client
    // starting business on the primary (e.g. URLTest) selects it permanently.
    let mut bind_by = n
        .split_download()
        .then(|| Instant::now() + Duration::from_secs(30));
    loop {
        if let Some(active) = &mut link {
            if state.finished() {
                // A reset can lose our final FIN_ACK even after both local
                // directions finish. Only the peer's HTTP EOF confirms it is done.
                let result = state.finish_confirmed(active).await;
                match result {
                    Ok(true) => return Ok(()),
                    Ok(false) if n.p != Protocol::Anchor => return Ok(()),
                    Ok(false) => {}
                    Err(e) if n.p == Protocol::Anchor && lost(&e) => {}
                    Err(e) => return Err(e),
                }
                deadline = detach(&mut owner, permit, &mut link);
                continue;
            }
            enum Next {
                Command(Option<LeaseCommand>),
                Input(Result<crate::session::tcp::Input>),
                Policy,
            }
            let next = tokio::select! {biased;
                _ = changes.changed() => Next::Policy,
                command = commands.recv(), if matches!(n.p,Protocol::Anchor | Protocol::Weave) => Next::Command(command),
                input = async {
                    if let Some(by) = bind_by {
                        let event = tokio::time::timeout_at(by, active.stream.recv())
                            .await.map_err(|_| Reject::Timeout)??;
                        Ok(crate::session::tcp::Input::Wire(event))
                    } else {
                        state.next(active).await
                    }
                } => Next::Input(input),
            };
            match next {
                Next::Command(Some(LeaseCommand::Bind { stream, frame })) => {
                    policy.check(peer)?;
                    super::weave::bind(active, stream, frame, bind_by.is_some()).await?;
                    if active.stream.is_paired() {
                        bind_by = None;
                    }
                }
                Next::Policy => {
                    if let Err(e) = policy.check(peer) {
                        return reject(&mut link, e, reset);
                    }
                }
                Next::Command(Some(LeaseCommand::Status { stream })) => {
                    status(stream, &owner, &budget, &n).await
                }
                Next::Command(Some(LeaseCommand::Attach { stream, frame })) => {
                    if let Err(error) = policy.check(peer) {
                        return reject(&mut link, error, reset);
                    }
                    match attach(
                        stream,
                        frame,
                        &mut n,
                        budget.clone(),
                        &mut owner,
                        Some(&state.tx),
                        state.rx.written,
                        state.rx.fin,
                    )
                    .await
                    {
                        Ok((new, cursor, fin)) => {
                            link = Some(new);
                            permit.active();
                            if let Some(new) = &link
                                && let Err(e) = state.resume(cursor, fin, new).await
                            {
                                if lost(&e) {
                                    deadline = detach(&mut owner, permit, &mut link)
                                } else {
                                    return Err(e);
                                }
                            }
                        }
                        Err(e) => {
                            if lost(&e) {
                                deadline = detach(&mut owner, permit, &mut link)
                            }
                        }
                    }
                }
                Next::Command(None) => return Err(Error::Cancelled),
                Next::Input(input) => {
                    bind_by = None;
                    let result = match policy.check(peer) {
                        Ok(()) => match input {
                            Ok(input) => state.process(input, active).await,
                            Err(e) => Err(e),
                        },
                        Err(e) => Err(e),
                    };
                    if let Err(e) = result {
                        if n.p == Protocol::Anchor && lost(&e) {
                            deadline = detach(&mut owner, permit, &mut link)
                        } else {
                            // Keep the carrier alive until the terminal reason
                            // reaches the peer. A target error cannot be resumed.
                            return reject(&mut link, e, reset);
                        }
                    }
                }
            }
        } else {
            let command = tokio::select! {
                biased;
                _ = tokio::time::sleep_until(deadline) => return Err(Reject::Expired.into()),
                _ = changes.changed() => { policy.check(peer)?; continue; },
                command = commands.recv() => command.ok_or(Error::Cancelled)?,
            };
            match command {
                LeaseCommand::Bind { .. } => return Err(Reject::Protocol.into()),
                LeaseCommand::Status { stream } => {
                    tokio::time::timeout_at(deadline, status(stream, &owner, &budget, &n))
                        .await
                        .map_err(|_| Reject::Expired)?;
                }
                LeaseCommand::Attach { stream, frame } => {
                    policy.check(peer)?;
                    if let Ok((new, cursor, fin)) = tokio::time::timeout_at(
                        deadline,
                        attach(
                            stream,
                            frame,
                            &mut n,
                            budget.clone(),
                            &mut owner,
                            Some(&state.tx),
                            state.rx.written,
                            state.rx.fin,
                        ),
                    )
                    .await
                    .map_err(|_| Reject::Expired)?
                    {
                        match state.resume(cursor, fin, &new).await {
                            Ok(()) => {
                                link = Some(new);
                                permit.active();
                            }
                            Err(e) if lost(&e) => {
                                // An unsuccessful retry keeps the original lease deadline.
                                detach(&mut owner, permit, &mut link);
                            }
                            Err(e) => return Err(e),
                        }
                    }
                }
            }
        }
    }
}
async fn udp(
    socket: Datagram,
    first: Link,
    mut commands: mpsc::Receiver<LeaseCommand>,
    policy: Arc<dyn EgressPolicy>,
    permit: &crate::resources::Permit,
    idle: Duration,
    reset: &mut Option<(Instant, Box<Link>)>,
) -> Result<()> {
    let peer = socket.peer_addr()?.ip();
    let mut state = UdpState::new(&first);
    let mut n = first.n.clone();
    let budget = first.budget.clone();
    let mut owner = Ownership::default();
    let mut link = Some(first);
    let mut deadline = Instant::now() + Duration::from_secs(15);
    let mut changes = policy.subscribe();
    // Only Anchor can change carriers on attachment. Keep a sentinel byte
    // so platforms that silently truncate cannot forward a partial datagram.
    let capacity = if n.p == Protocol::Anchor {
        session::STREAM_PACKET
    } else {
        n.max_packet
    };
    let mut buffer = vec![0u8; capacity + 1];
    let mut activity = Instant::now();
    let mut can_bind = n.split_download();
    loop {
        if let Some(active) = &mut link {
            enum Next {
                Command(Option<LeaseCommand>),
                Io(UdpIo<std::io::Result<usize>>),
                Tick,
                Policy,
            }
            let next = tokio::select! { biased;
                _ = tokio::time::sleep_until(activity + idle) => return crate::session::close::finish(active).await,
                _ = changes.changed() => Next::Policy,
                command = commands.recv(), if matches!(n.p, Protocol::Anchor | Protocol::Weave) => Next::Command(command),
                _ = tokio::time::sleep_until(state.deadline()), if state.pending() => Next::Tick,
                io = state.next_io(&mut active.stream, async {
                    if can_bind {
                        return std::future::pending().await;
                    }
                    socket.recv(&mut buffer).await
                }) => Next::Io(io),
            };
            let result: Result<Packets> = match next {
                Next::Command(Some(LeaseCommand::Bind { stream, frame })) => {
                    policy.check(peer)?;
                    super::weave::bind(active, stream, frame, can_bind).await?;
                    can_bind &= !active.stream.is_paired();
                    continue;
                }
                Next::Policy => policy.check(peer).map(|_| Packets::EMPTY),
                Next::Command(Some(LeaseCommand::Status { stream })) => {
                    status(stream, &owner, &budget, &n).await;
                    continue;
                }
                Next::Command(Some(LeaseCommand::Attach { stream, frame })) => {
                    if let Err(error) = policy.check(peer) {
                        return reject(&mut link, error, reset);
                    }
                    match attach(
                        stream,
                        frame,
                        &mut n,
                        budget.clone(),
                        &mut owner,
                        None,
                        0,
                        None,
                    )
                    .await
                    {
                        Ok((new, _, _)) => {
                            link = Some(new);
                            permit.active();
                            state.reset_epoch();
                        }
                        Err(e) if lost(&e) => {
                            deadline = detach(&mut owner, permit, &mut link);
                        }
                        Err(_) => {}
                    }
                    continue;
                }
                Next::Command(None) => return Err(Error::Cancelled),
                Next::Io(UdpIo::Wire(event)) => {
                    // Once the primary path carries a request, its reply
                    // cannot be redirected by a later BIND.
                    can_bind = false;
                    activity = Instant::now();
                    match event {
                        Ok(event) => state.receive(event, active).await,
                        Err(e) => Err(e.into()),
                    }
                }
                Next::Io(UdpIo::Local(Err(error)))
                    if crate::datagram::message_too_large(&error) =>
                {
                    continue;
                }
                Next::Io(UdpIo::Local(Err(error))) => Err(error.into()),
                Next::Io(UdpIo::Local(Ok(size))) => {
                    activity = Instant::now();
                    if size > active.n.max_packet {
                        continue;
                    }
                    state
                        .send(Bytes::copy_from_slice(&buffer[..size]), active)
                        .await
                        .map(|_| Packets::EMPTY)
                }
                Next::Tick => state.tick(active).await,
            };
            match result {
                Ok(packets) => {
                    for b in packets {
                        let sent: Result<()> = async {
                            policy.check(peer)?;
                            if socket.send(&b).await? != b.len() {
                                return Err(Reject::TooLarge.into());
                            }
                            Ok(())
                        }
                        .await;
                        if let Err(error) = sent {
                            return reject(&mut link, error, reset);
                        }
                    }
                    if state.closed {
                        return crate::session::close::respond(active).await;
                    }
                }
                Err(e) => {
                    if n.p == Protocol::Anchor && lost(&e) {
                        deadline = detach(&mut owner, permit, &mut link)
                    } else {
                        return reject(&mut link, e, reset);
                    }
                }
            }
        } else {
            tokio::select! {
                biased;
                _ = tokio::time::sleep_until(deadline) => return Err(Reject::Expired.into()),
                _ = changes.changed() => policy.check(peer)?,
                command = commands.recv() => match command.ok_or(Error::Cancelled)? {
                    LeaseCommand::Bind {..} => return Err(Reject::Protocol.into()),
                    LeaseCommand::Status { stream } => {
                        tokio::time::timeout_at(deadline, status(stream, &owner, &budget, &n))
                            .await.map_err(|_| Reject::Expired)?;
                    },
                    LeaseCommand::Attach { stream, frame } => {
                        policy.check(peer)?;
                        if let Ok((new, _, _)) = tokio::time::timeout_at(deadline,
                            attach(stream, frame, &mut n, budget.clone(), &mut owner, None, 0, None))
                            .await.map_err(|_| Reject::Expired)?
                        {
                            link = Some(new); permit.active();
                            state.reset_epoch();
                            activity = Instant::now();
                        }
                    },
                },
                _ = socket.recv(&mut buffer) => {},
            }
        }
    }
}

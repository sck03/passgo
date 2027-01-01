use super::*;

impl Context {
    pub(in crate::client) async fn recover_before(
        &self,
        previous: &Negotiated,
        cursor: u64,
        fin: Option<u64>,
        deadline: tokio::time::Instant,
    ) -> Result<(Link, u64, Option<u64>)> {
        tokio::time::timeout_at(deadline, async {
            loop {
                match self.client.reconnect(self, previous, cursor, fin).await {
                    Err(e) if super::flows::lost(&e) => {
                        tokio::time::sleep(Duration::from_millis(100)).await
                    }
                    result => return result,
                }
            }
        })
        .await
        .map_err(|_| Reject::Expired)?
    }
}

impl Client {
    pub(super) async fn reconnect(
        self: &Arc<Self>,
        context: &Context,
        n: &Negotiated,
        cursor: u64,
        fin: Option<u64>,
    ) -> Result<(Link, u64, Option<u64>)> {
        self.pool
            .lock()
            .await
            .retain(|key, _| key.node.as_ref() != context.node.name);
        let mut state = context.state.clone();
        let network = self.state();
        state.network_generation = network.network_generation;
        state.network_cancel = network.network_cancel;
        let Prepared {
            conn,
            caps,
            token,
            stream: mut query,
            ..
        } = self
            .prepare(
                &state,
                &context.options,
                Some(&context.node.name),
                Some(Protocol::Anchor),
                false,
                None,
            )
            .await?;
        if caps.instance != context.instance {
            return Err(Reject::Expired.into());
        }
        let lease = bytes::Bytes::copy_from_slice(&n.lease.ok_or(Reject::Expired)?);
        session::send_control(
            &query,
            &self.budget,
            crate::budget::local_owner(),
            &Frame::new(
                Protocol::Anchor,
                "STATUS",
                vec![V::U(passgo_protocol::WIRE_VERSION), V::B(lease.clone())],
            ),
        )
        .await?;
        let event = tokio::time::timeout(Duration::from_secs(5), query.recv())
            .await
            .map_err(|_| passgo_transport::Error::Timeout)??;
        if event.native || event.frame.protocol != Protocol::Anchor {
            return Err(Reject::Protocol.into());
        }
        let response = event.frame;
        if response.op == "ERROR" {
            return Err(Reject::parse(response.text(0)?).into());
        }
        if response.op != "STATE"
            || response.uint(0)? != passgo_protocol::WIRE_VERSION
            || !matches!(response.text(2)?, "attached" | "detached")
        {
            return Err(Reject::Protocol.into());
        }
        let expected = response.uint(1)?;
        drop(query);
        let plan = RequestPlan {
            state: &state,
            node: &context.node,
            token: &token,
            protocol: Protocol::Anchor,
            options: &context.options,
            log: None,
        };
        let (_, _, mut stream) = plan.open(self, conn, caps, Some(&context.instance)).await?;
        let attempt = bytes::Bytes::copy_from_slice(&rand::random::<[u8; 16]>());
        self.budget.activate_datagrams(&stream);
        session::send_control(
            &stream,
            &self.budget,
            crate::budget::local_owner(),
            &Frame::new(
                Protocol::Anchor,
                "ATTACH",
                vec![
                    V::U(passgo_protocol::WIRE_VERSION),
                    V::B(lease),
                    V::U(expected),
                    V::B(attempt),
                    V::U(cursor),
                    fin.map_or(V::Null, V::U),
                    V::A(n.allowed.iter().map(|m| V::from(m.text())).collect()),
                ],
            ),
        )
        .await?;
        let event = tokio::time::timeout(Duration::from_secs(5), stream.recv_control())
            .await
            .map_err(|_| passgo_transport::Error::Timeout)??;
        let f = event.frame;
        if f.protocol != Protocol::Anchor {
            return Err(Reject::Protocol.into());
        }
        if f.op == "ERROR" {
            return Err(Reject::parse(f.text(0)?).into());
        }
        if event.native
            || f.op != "ATTACHED"
            || f.uint(0)? != passgo_protocol::WIRE_VERSION
            || f.uint(1)? != passgo_protocol::checked_add(expected, 1)?
        {
            return Err(Reject::Protocol.into());
        }
        let mut next = n.clone();
        next.epoch = f.uint(1)?;
        next.mode = passgo_protocol::Mode::parse(f.text(4)?)?;
        if !n.allowed.contains(&next.mode) {
            return Err(Reject::ModeUnavailable.into());
        }
        if next.mode == passgo_protocol::Mode::NativeDgram {
            if stream.native_limit() <= 256 {
                return Err(Reject::ModeUnavailable.into());
            }
            next.max_packet = next
                .max_packet
                .min(session::native_payload(stream.native_limit()));
        }
        Ok((
            Link {
                stream,
                n: next,
                budget: self.budget.clone(),
                network_generation: state.network_generation,
                budget_wait_micros: Default::default(),
            },
            f.uint(2)?,
            f.get(3)?.opt_u()?,
        ))
    }
}

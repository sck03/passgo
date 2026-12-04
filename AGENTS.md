# PassGo development rules

Read CORE-ARCHITECTURE.md, PROTOCOL-DESIGN.md, CLIENT-DESIGN.md and DUAL-STACK.md before changing contracts. Consult docs/IMPLEMENTATION.md for measured implementation status; a design requirement is not a passed test.

- Keep protocol codecs/state independent of Tokio, sockets, UI and OS APIs. Transport owns TLS/HTTP; core owns authorization, budgets, selection and live sockets; frontends use the versioned local control API.
- One runtime, one shared exit budget, one device identity across Anchor/Quota/Folio. Do not create three independent proxy backends.
- Authenticate before DNS/allocation/dial. Check the final numeric IP before every egress. CN and unknown public addresses fail closed. DENIED and ambiguous OPEN are terminal; never retry them via another protocol/node or direct DNS.
- TCP acknowledgement means actual socket write progress. Half-close, short writes, cancellation and truncated frames must be tested. Never replay ambiguous UDP deliveries.
- Bound allocations before reading payloads. Bound tasks, channels, windows, pages, leases and pools. Do not hold global locks over DNS or I/O.
- Do not advertise an unimplemented capability. H2 stream-dgram is not native UDP. Folio repair requires negotiated HTTP/3 datagrams. No insecure TLS verification, 0-RTT, idle traffic generation or invented benchmark claims.
- Windows uses Win32 native controls and an independent daemon. UI must not implement routing or change optimistic state before core confirmation. Closing the UI does not terminate the daemon.
- Keep real hosts, passwords, tokens, topology, packet captures and raw remote logs out of tracked files. Use environment variables and ignored .local/. Host network changes require explicit user scope and reversible ownership; see scripts/AGENTS.md for the single-VPS route test. Do not change existing remote services.
- Use FastCtx inspect_local_file/glob/grep for local inspection; batch related reads. Use replace for mechanical replacements, apply_patch for semantic edits.
- Validate with cargo fmt --all -- --check, cargo clippy --workspace --all-targets -- -D warnings, and cargo test --workspace. Add focused failure tests for wire/state/security changes; use real loopback peers for transport changes.
- Update docs and acceptance evidence with behavior changes. Separate local tests, remote tests and unverified release gates.

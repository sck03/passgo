# Vendored upstream dependencies

Keep patches narrow: h3 private protocol identifiers, h3-datagram request IDs, and netstack resource bounds/SYN deduplication. Preserve upstream licenses and source. Do not run global formatting or bulk refactors over vendor. Record every change in PATCHES.md. Remove patches when a compatible upstream release includes the fix; rerun transport and packet-ingress regression tests first.

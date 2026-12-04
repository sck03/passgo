# Core boundaries

Protocol state must return explicit effects/errors; only core owns target sockets. Transport authenticates HTTP requests through a core-supplied verifier and exposes request-scoped reliable/datagram channels. Use byte bounds as well as item bounds. Revocation and shutdown must cancel live tasks and leases. Production logging is aggregate/reason-coded; do not derive Debug for credentials or dump remote frames.

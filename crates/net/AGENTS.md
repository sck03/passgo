# Packet and OS boundary

Core routing and DNS policy must remain in passgo-core. Keep packet queues and TCP/UDP flow tables bounded. Validate checksums, lengths and supported IP headers before allocation. TUN adapter creation is explicit; do not silently install drivers, change default routes or change system DNS. Platform VPN extensions can use PacketPort. Test with injected packets before using a privileged host adapter. Do not advertise unsupported fragments, IP extension headers, multicast or ICMP forwarding.
